//! The render ECS records one GPU system per dispatch, draw, copy or acceleration build.
//! Systems declare image subresources and buffer access. The compiled plan owns all
//! ordering, queue assignment and transitions before submission to the RHI.

mod batches;
mod capture;
mod lower;
mod plan;
mod validation;

use crate::blackboard::RenderImageResource;
use ash::vk;
pub use capture::{QueueBatch, RenderGraphCapture};
use engine_core::system_graph::GraphSnapshot;
use engine_rhi_vulkan::{
    BarrierPlan, BufferBarrierDesc, CompiledPassSubmit, DynamicRenderingPassDesc, ImageBarrierDesc,
    MAX_SPLIT_BARRIER_EVENTS, MemoryBarrierDesc, RhiFramePacket, RhiQueueKind, RhiSubmitBatch,
    StagingCopyCmd,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgImageId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgBufferId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdgQueue {
    Graphics,
    AsyncCompute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdgUsage {
    DepthAttachmentWrite,
    DepthAttachmentReadOnly,
    ShaderSampledRead,
    ComputeStorageWrite,
    ComputeStorageReadWrite,
    /// Providers can clear or copy the output before compute evaluation.
    ExternalWrite,
    TransferSrc,
}

impl RdgUsage {
    /// Queue-aware Synchronization2 state: strips graphics-only stages (`FRAGMENT_SHADER`, etc.)
    /// when executing on a dedicated `AsyncCompute` queue (`VUID-vkCmdPipelineBarrier2-dstStageMask-03850`)!
    pub fn vk_state_for_queue(
        self,
        queue: RhiQueueKind,
    ) -> (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2) {
        let is_async = queue == RhiQueueKind::AsyncCompute;
        match self {
            Self::DepthAttachmentWrite => (
                vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS,
                vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ,
            ),
            Self::DepthAttachmentReadOnly => (
                vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL,
                if is_async {
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                } else {
                    vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::COMPUTE_SHADER
                },
                vk::AccessFlags2::SHADER_SAMPLED_READ,
            ),
            Self::ShaderSampledRead => (
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                if is_async {
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                } else {
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER
                },
                vk::AccessFlags2::SHADER_SAMPLED_READ,
            ),
            Self::ComputeStorageWrite => (
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::ComputeStorageReadWrite => (
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::ExternalWrite => (
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::ALL_TRANSFER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
            ),
            Self::TransferSrc => (
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_READ,
            ),
        }
    }

    pub fn is_write(self) -> bool {
        matches!(
            self,
            Self::DepthAttachmentWrite
                | Self::ComputeStorageWrite
                | Self::ComputeStorageReadWrite
                | Self::ExternalWrite
        )
    }
}

/// First-class GPU buffer access states tracked automatically by the RDG compiler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdgBufferUsage {
    AccelerationInput,
    ComputeStorageRead,
    ComputeStorageWrite,
    ComputeStorageReadWrite,
    /// UE 5.7 `BeginUAVOverlap`: commutative atomic / disjoint-slice compute writes that
    /// synchronize with non-overlap writers/readers before & after, while allowing consecutive
    /// `ComputeAtomicOverlap` dispatches to overlap concurrently on GPU SMs with ZERO WAW flush!
    ComputeAtomicOverlap,
    GraphicsStorageRead,
    GraphicsStorageReadWrite,
    AllShaderStorageRead,
    IndirectArgsRead,
    IndirectAndComputeRead,
    IndirectAndComputeReadWrite,
    IndirectAndGraphicsRead,
    TransferSrc,
    TransferDst,
}

impl RdgBufferUsage {
    pub fn vk_state_for_queue(
        self,
        queue: RhiQueueKind,
    ) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
        let is_async = queue == RhiQueueKind::AsyncCompute;
        let gfx_stages = vk::PipelineStageFlags2::VERTEX_SHADER
            | vk::PipelineStageFlags2::MESH_SHADER_EXT
            | vk::PipelineStageFlags2::FRAGMENT_SHADER;
        match self {
            Self::AccelerationInput => (
                vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR,
                vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR,
            ),
            Self::ComputeStorageRead => (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ,
            ),
            Self::ComputeStorageWrite => (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::ComputeStorageReadWrite | Self::ComputeAtomicOverlap => (
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::GraphicsStorageRead => (
                if is_async {
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                } else {
                    gfx_stages
                },
                vk::AccessFlags2::SHADER_STORAGE_READ,
            ),
            Self::GraphicsStorageReadWrite => (
                if is_async {
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                } else {
                    vk::PipelineStageFlags2::FRAGMENT_SHADER
                },
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::AllShaderStorageRead => (
                if is_async {
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                } else {
                    vk::PipelineStageFlags2::COMPUTE_SHADER | gfx_stages
                },
                vk::AccessFlags2::SHADER_STORAGE_READ,
            ),
            Self::IndirectArgsRead => (
                vk::PipelineStageFlags2::DRAW_INDIRECT,
                vk::AccessFlags2::INDIRECT_COMMAND_READ,
            ),
            Self::IndirectAndComputeRead => (
                vk::PipelineStageFlags2::DRAW_INDIRECT | vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::INDIRECT_COMMAND_READ | vk::AccessFlags2::SHADER_STORAGE_READ,
            ),
            Self::IndirectAndComputeReadWrite => (
                vk::PipelineStageFlags2::DRAW_INDIRECT | vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::INDIRECT_COMMAND_READ
                    | vk::AccessFlags2::SHADER_STORAGE_READ
                    | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::IndirectAndGraphicsRead => (
                if is_async {
                    vk::PipelineStageFlags2::DRAW_INDIRECT | vk::PipelineStageFlags2::COMPUTE_SHADER
                } else {
                    vk::PipelineStageFlags2::DRAW_INDIRECT | gfx_stages
                },
                vk::AccessFlags2::INDIRECT_COMMAND_READ | vk::AccessFlags2::SHADER_STORAGE_READ,
            ),
            Self::TransferSrc => (
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_READ,
            ),
            Self::TransferDst => (
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_WRITE,
            ),
        }
    }

    pub fn is_write(self) -> bool {
        matches!(
            self,
            Self::ComputeStorageWrite
                | Self::ComputeStorageReadWrite
                | Self::ComputeAtomicOverlap
                | Self::IndirectAndComputeReadWrite
                | Self::GraphicsStorageReadWrite
                | Self::TransferDst
        )
    }
}

/// Subresource-aware image access descriptor (whole image or single mip level).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdgImageAccess {
    pub id: RdgImageId,
    pub usage: RdgUsage,
    pub base_mip: u32,
    /// `0` means all mip levels of the image.
    pub mip_count: u32,
}

impl RdgImageAccess {
    #[inline]
    pub fn all(id: RdgImageId, usage: RdgUsage) -> Self {
        Self {
            id,
            usage,
            base_mip: 0,
            mip_count: 0,
        }
    }

    #[inline]
    pub fn mip(id: RdgImageId, mip_level: u32, usage: RdgUsage) -> Self {
        Self {
            id,
            usage,
            base_mip: mip_level,
            mip_count: 1,
        }
    }

    #[inline]
    fn resolved_mip_range(self, total_mips: u32) -> (u32, u32) {
        let mips = total_mips.max(1);
        if self.mip_count == 0 {
            (0, mips)
        } else {
            // schedule() validates the declared range before addressing any slot.
            (self.base_mip, self.base_mip + self.mip_count)
        }
    }
}

impl From<(RdgImageId, RdgUsage)> for RdgImageAccess {
    #[inline]
    fn from((id, usage): (RdgImageId, RdgUsage)) -> Self {
        Self::all(id, usage)
    }
}

/// Physical transient memory heap byte region for `VK_IMAGE_CREATE_ALIAS_BIT` validation & handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdgAliasRegion {
    pub heap_id: u32,
    pub byte_start: u64,
    pub byte_end: u64,
}

impl RdgAliasRegion {
    #[inline]
    pub fn overlaps(self, other: Self) -> bool {
        self.heap_id == other.heap_id
            && self.byte_start < other.byte_end
            && other.byte_start < self.byte_end
    }
}

/// Work dimensions are independent of acceleration-structure access. The graph
/// derives indirect reads and queue waits from this same command operand.
#[derive(Clone, Copy, Debug)]
pub enum DispatchSize {
    Groups([u32; 3]),
    Indirect {
        args_buffer: RdgBufferId,
        args_offset: vk::DeviceSize,
    },
}

impl DispatchSize {
    /// Work queue with VkDispatchIndirectCommand at byte zero.
    pub const fn indirect(args_buffer: RdgBufferId) -> Self {
        Self::Indirect {
            args_buffer,
            args_offset: 0,
        }
    }

    pub fn command(
        self,
        pipeline: vk::Pipeline,
        push: &impl bytemuck::Pod,
        reads_tlas: bool,
    ) -> GpuCommand {
        GpuCommand::Dispatch {
            pipeline,
            push_constants: bytemuck::bytes_of(push).to_vec(),
            size: self,
            reads_tlas,
        }
    }
}

impl GpuCommand {
    pub fn compute(pipeline: vk::Pipeline, push: &impl bytemuck::Pod, groups: [u32; 3]) -> Self {
        DispatchSize::Groups(groups).command(pipeline, push, false)
    }
}

pub enum GpuCommand {
    /// Opaque vendor work, always on a graphics primary. Inputs and outputs
    /// participate in normal scheduling, layout transitions, and validation.
    External(engine_rhi_vulkan::commands::ExternalDispatch),
    Acceleration(engine_rhi_vulkan::mega::AccelerationBuild),
    GraphicsSecondary {
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<vk::CommandBuffer>,
    },
    Dispatch {
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        size: DispatchSize,
        /// Inline queries depend on the TLAS build and stay on graphics.
        reads_tlas: bool,
    },
    CopyImageToBuffer {
        src_image: RdgImageId,
        dst_buffer: RdgBufferId,
    },
    FillBuffer {
        buffer: RdgBufferId,
        value: u32,
    },
    CopyBuffer {
        src: RdgBufferId,
        dst: RdgBufferId,
        size: vk::DeviceSize,
    },
}

struct GpuSystem {
    group: &'static str,
    name: &'static str,
    image_accesses: Vec<RdgImageAccess>,
    buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
    kind: GpuCommand,
    queue: RdgQueue,
    pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubresourceTrack {
    layout: vk::ImageLayout,
    stage: vk::PipelineStageFlags2,
    access: vk::AccessFlags2,
    visible_stages: vk::PipelineStageFlags2,
    visible_accesses: vk::AccessFlags2,
    ever_written: bool,
    last_was_write: bool,
    last_pass_in_batch: Option<usize>,
    last_batch_idx: Option<usize>,
    last_queue: RhiQueueKind,
}

struct ImageStateTrack {
    res: RenderImageResource,
    mips: Vec<SubresourceTrack>,
    alias: Option<RdgAliasRegion>,
}

#[derive(Clone, Copy, Debug)]
struct BufferStateTrack {
    handle: vk::Buffer,
    stage: vk::PipelineStageFlags2,
    access: vk::AccessFlags2,
    visible_stages: vk::PipelineStageFlags2,
    visible_accesses: vk::AccessFlags2,
    ever_written: bool,
    last_was_write: bool,
    last_was_atomic_overlap: bool,
    last_pass_in_batch: Option<usize>,
    last_batch_idx: Option<usize>,
    last_queue: RhiQueueKind,
}

#[derive(Clone, Debug, Default)]
pub struct RdgCompileReport {
    pub graph: Option<Arc<RenderGraphCapture>>,
    pub total_declared_passes: usize,
    pub executed_passes: usize,
    pub culled_dead_passes: usize,
    pub generated_barriers: usize,
    pub generated_image_barriers: usize,
    pub generated_buffer_barriers: usize,
    pub generated_aliasing_barriers: usize,
    pub merged_read_barriers_saved: usize,
    pub split_barrier_events: usize,
    pub merged_render_passes: usize,
    pub async_compute_passes: usize,
    pub submit_batches: usize,
    pub transient_heap_saved_bytes: u64,
}

pub struct GpuSystemGraph {
    resources: Option<Box<engine_rhi_vulkan::ResourceFrame>>,
    group: &'static str,
    capture: Option<capture::Capture>,
    images: Vec<ImageStateTrack>,
    buffers: Vec<BufferStateTrack>,
    buffer_lookup: HashMap<vk::Buffer, RdgBufferId>,
    passes: Vec<GpuSystem>,
    external_outputs: HashSet<RdgImageId>,
    external_final_usages: Vec<(RdgImageId, RdgUsage)>,
    external_buffer_outputs: HashSet<RdgBufferId>,
    enable_async_compute: bool,
    enable_split_barriers: bool,
    transient_saved_bytes: u64,
}

impl Default for GpuSystemGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSystemGraph {
    pub fn new() -> Self {
        Self {
            resources: None,
            group: "Unassigned",
            capture: None,
            images: Vec::new(),
            buffers: Vec::new(),
            buffer_lookup: HashMap::new(),
            passes: Vec::new(),
            external_outputs: HashSet::new(),
            external_final_usages: Vec::new(),
            external_buffer_outputs: HashSet::new(),
            enable_async_compute: false,
            enable_split_barriers: true,
            transient_saved_bytes: 0,
        }
    }

    /// Record the owner of the following commands without allocating per-system strings.
    pub fn set_group(&mut self, name: &'static str) {
        self.group = name;
    }

    pub fn capture(&mut self, graph: GraphSnapshot) {
        self.capture = Some(capture::Capture::new(graph));
    }

    pub fn set_async_compute_enabled(&mut self, enabled: bool) {
        self.enable_async_compute = enabled;
    }

    pub fn set_split_barriers_enabled(&mut self, enabled: bool) {
        self.enable_split_barriers = enabled;
    }

    pub fn set_transient_saved_bytes(&mut self, saved_bytes: u64) {
        self.transient_saved_bytes = saved_bytes;
    }

    pub fn register_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: vk::ImageLayout,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register a transient image backed by a shared `TransientMemoryHeap` (`VK_IMAGE_CREATE_ALIAS_BIT`).
    /// The RDG compiler validates zero byte-range lifetime overlap and inserts exact aliasing barriers!
    pub fn register_aliased_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: vk::ImageLayout,
        alias: RdgAliasRegion,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, Some(alias))
    }

    fn register_image_with_alias(
        &mut self,
        res: RenderImageResource,
        initial_layout: vk::ImageLayout,
        alias: Option<RdgAliasRegion>,
    ) -> RdgImageId {
        if let Some(frame) = &mut self.resources {
            frame.import_image(
                res.image,
                res.view,
                alias.map(|a| (a.heap_id, a.byte_start..a.byte_end)),
            );
            frame.image_slot(res.image, 0, res.sampled_slot);
            frame.image_slot(res.image, 1, res.storage_slot);
        }
        let id = RdgImageId(self.images.len() as u32);
        let mips = res.mip_levels.max(1) as usize;
        let init_sub = SubresourceTrack {
            layout: initial_layout,
            stage: vk::PipelineStageFlags2::TOP_OF_PIPE,
            access: vk::AccessFlags2::NONE,
            visible_stages: vk::PipelineStageFlags2::NONE,
            visible_accesses: vk::AccessFlags2::NONE,
            ever_written: false,
            last_was_write: false,
            last_pass_in_batch: None,
            last_batch_idx: None,
            last_queue: RhiQueueKind::Graphics,
        };
        self.images.push(ImageStateTrack {
            res,
            mips: vec![init_sub; mips],
            alias,
        });
        id
    }

    /// Register (or look up existing) `vk::Buffer` as a first-class RDG resource for automatic
    /// Synchronization2 buffer barriers, Dead-Pass Culling, and Async Compute dependency tracking!
    pub fn track_buffer(&mut self, handle: vk::Buffer) -> RdgBufferId {
        if let Some(&id) = self.buffer_lookup.get(&handle) {
            return id;
        }
        if let Some(frame) = &mut self.resources {
            frame.import_buffer(handle);
        }
        let id = RdgBufferId(self.buffers.len() as u32);
        self.buffers.push(BufferStateTrack {
            handle,
            stage: vk::PipelineStageFlags2::TOP_OF_PIPE,
            access: vk::AccessFlags2::NONE,
            visible_stages: vk::PipelineStageFlags2::NONE,
            visible_accesses: vk::AccessFlags2::NONE,
            ever_written: false,
            last_was_write: false,
            last_was_atomic_overlap: false,
            last_pass_in_batch: None,
            last_batch_idx: None,
            last_queue: RhiQueueKind::Graphics,
        });
        self.buffer_lookup.insert(handle, id);
        id
    }

    /// Import a persistent buffer whose last use was compute on Graphics.
    /// The next frame can start before the previous GPU dispatch has retired.
    pub(crate) fn import_graphics_compute(
        &mut self,
        handle: vk::Buffer,
        indirect: bool,
    ) -> RdgBufferId {
        let id = self.track_buffer(handle);
        let b = &mut self.buffers[id.0 as usize];
        b.stage = vk::PipelineStageFlags2::COMPUTE_SHADER;
        b.access = vk::AccessFlags2::SHADER_STORAGE_WRITE;
        if indirect {
            // A prior frame may still be reading these arguments at DRAW_INDIRECT.
            b.stage |= vk::PipelineStageFlags2::DRAW_INDIRECT;
            b.access |= vk::AccessFlags2::INDIRECT_COMMAND_READ;
        }
        b.ever_written = true;
        b.last_was_write = true;
        id
    }

    pub fn image_info(&self, id: RdgImageId) -> RenderImageResource {
        self.images[id.0 as usize].res
    }

    /// A declared logical output can disappear when its last writer is disabled
    /// or replaced. Never present an imported image left over from another frame.
    pub(crate) fn writes_image(&self, id: RdgImageId) -> bool {
        self.passes.iter().rev().any(|system| {
            system
                .image_accesses
                .iter()
                .any(|a| a.id == id && a.usage.is_write())
        })
    }

    pub fn mark_external_output(&mut self, id: RdgImageId) {
        self.external_outputs.insert(id);
    }

    /// Mark an external image output AND declare its required final layout/usage at frame end
    /// (replaces dummy 0-group compute transition hacks!).
    pub fn mark_external_output_with_usage(&mut self, id: RdgImageId, final_usage: RdgUsage) {
        self.external_outputs.insert(id);
        self.external_final_usages.push((id, final_usage));
    }

    /// Mark a GPU buffer as a graph output (e.g. persistent cross-frame VSM/Exposure or host readback mirror)
    /// so Dead-Pass Culling preserves its producer chain automatically!
    pub fn mark_external_buffer_output(&mut self, id: RdgBufferId) {
        self.external_buffer_outputs.insert(id);
    }

    /// Graphics-queue systems with whole-image accesses.
    pub fn add_image_system(
        &mut self,
        name: &'static str,
        accesses: Vec<(RdgImageId, RdgUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        self.add_system(
            name,
            RdgQueue::Graphics,
            accesses.into_iter().map(RdgImageAccess::from).collect(),
            Vec::new(),
            kind,
            pinned,
        );
    }

    /// Transfer systems infer all accesses from the typed operands.
    pub fn fill_buffer(&mut self, name: &'static str, buffer: RdgBufferId, value: u32) {
        self.add_image_system(
            name,
            vec![],
            GpuCommand::FillBuffer { buffer, value },
            false,
        );
    }
    pub fn copy_buffer(
        &mut self,
        name: &'static str,
        src: RdgBufferId,
        dst: RdgBufferId,
        size: u64,
    ) {
        self.add_image_system(
            name,
            vec![],
            GpuCommand::CopyBuffer { src, dst, size },
            false,
        );
    }
    pub fn copy_image_to_buffer(
        &mut self,
        name: &'static str,
        src_image: RdgImageId,
        dst_buffer: RdgBufferId,
    ) {
        self.add_image_system(
            name,
            vec![],
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            },
            false,
        );
    }

    /// Declare one schedulable GPU operation with
    /// - Target hardware queue (`Graphics` or `AsyncCompute`)
    /// - Per-mip subresource image accesses (`RdgImageAccess`)
    /// - First-class GPU buffer accesses (`(RdgBufferId, RdgBufferUsage)`)
    pub fn add_system(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        mut image_accesses: Vec<RdgImageAccess>,
        mut buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        use RdgBufferUsage::*;
        // Commands and the dependency compiler use the same operand IDs.
        match kind {
            GpuCommand::FillBuffer { buffer, .. } => buffer_accesses.push((buffer, TransferDst)),
            GpuCommand::CopyBuffer { src, dst, .. } => {
                buffer_accesses.extend([(src, TransferSrc), (dst, TransferDst)]);
            }
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            } => {
                image_accesses.push(RdgImageAccess::all(src_image, RdgUsage::TransferSrc));
                buffer_accesses.push((dst_buffer, TransferDst));
            }
            GpuCommand::Dispatch {
                size: DispatchSize::Indirect { args_buffer, .. },
                ..
            } => {
                if let Some((_, usage)) = buffer_accesses
                    .iter_mut()
                    .find(|(id, _)| *id == args_buffer)
                {
                    *usage = match *usage {
                        ComputeStorageRead | AllShaderStorageRead => IndirectAndComputeRead,
                        ComputeStorageWrite | ComputeStorageReadWrite | ComputeAtomicOverlap => {
                            IndirectAndComputeReadWrite
                        }
                        other => other,
                    };
                } else {
                    buffer_accesses.push((args_buffer, IndirectArgsRead));
                }
            }
            _ => {}
        }
        self.passes.push(GpuSystem {
            group: self.group,
            name,
            image_accesses,
            buffer_accesses,
            kind,
            queue,
            pinned,
        });
    }

    /// Cull unused systems, place independent workloads on the compute queue
    /// and lower the remaining systems into synchronized RHI batches.
    pub fn compile(
        mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
    ) -> anyhow::Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.schedule()?;
        self.manifest(&plan).inspect_err(|err| {
            if let Some(frame) = &self.resources {
                frame.record_rejection(err);
            }
        })?;
        let graph = self
            .capture
            .take()
            .map(|systems| Arc::new(plan.describe(frame_index, systems, &self.images)));
        Ok(self.lower(frame_index, transfer_copies, plan, graph))
    }
}

#[cfg(test)]
mod tests;
