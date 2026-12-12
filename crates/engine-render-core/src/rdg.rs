//! UE 5.7-Grade Declarative Vulkan 1.3 Render Dependency Graph (RDG) Builder & Compiler (`rdg.rs`):
//!
//! Core capabilities:
//! 1. **First-Class Image + Buffer Dependency Tracking (`RdgImageId` & `RdgBufferId`)**:
//!    - Eliminates manual `BufferBarrier` passes across all `render-*` modules.
//!    - Backward reachability **Dead-Pass Culling** propagates across BOTH images and buffers.
//! 2. **Per-Mip Subresource State Tracking (`RdgSubresourceRange`)**:
//!    - Tracks every mip independently (e.g., single 6-Mip Bloom pyramid reading Mip `N-1` while writing Mip `N`),
//!      automatically coalescing uniform-state ranges into a single `REMAINING_MIP_LEVELS` barrier!
//! 3. **Read→Read Barrier Elision (`MergeReadStates`) & External Output Final Transitions**:
//!    - Consecutive same-layout readers emit ZERO redundant barriers and accumulate `src_stage` for future WAR.
//!    - `mark_external_output_with_usage` synthesizes exact epilogue layout transitions without dummy 0-group passes.
//! 4. **Physical VRAM Transient Aliasing Validator + `AddAliasingTransition` (`VK_IMAGE_CREATE_ALIAS_BIT`)**:
//!    - Computes exact `[first_pass, last_pass]` lifetimes (extended across Async Compute Fork/Join windows!),
//!      verifies zero byte-range overlap inside every shared `TransientMemoryHeap`, and emits Vulkan 1.3
//!      `VkMemoryBarrier2` aliasing handoffs automatically!
//! 5. **Automatic Async Compute Fork/Join Multi-Queue Scheduler (`RdgQueue::AsyncCompute`)**:
//!    - Computes exact `(fork_gfx, join_gfx)` windows from true data dependencies (even hoisting independent
//!      compute waves declared in later stages to overlap with earlier Shadow/Geometry raster passes on
//!      `device.compute_queue`), emitting cross-queue Epilogue layout transitions & Timeline Semaphore sync!
//! 6. **Vulkan 1.3 GPU-Only Split Barriers (`vkCmdSetEvent2` / `vkCmdWaitEvents2`) & RenderPass Merging**:
//!    - Promotes same-batch distant RAW barriers (`C >= P + 2`) to GPU-only split events so independent passes
//!      overlap with cache flushes.
//!    - Merges compatible consecutive `GraphicsSecondary` passes sharing identical attachments & `LOAD` ops.

use crate::blackboard::RenderImageResource;
use ash::vk;
use engine_rhi_vulkan::{
    BarrierPlan, BufferBarrierDesc, CompiledPassSubmit, DynamicRenderingPassDesc, ImageBarrierDesc,
    MAX_SPLIT_BARRIER_EVENTS, MemoryBarrierDesc, RhiFramePacket, RhiQueueKind, RhiSubmitBatch,
    StagingCopyCmd,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgImageId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgBufferId(pub u32);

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
            Self::DepthAttachmentWrite | Self::ComputeStorageWrite | Self::ComputeStorageReadWrite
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
            let b = self.base_mip.min(mips - 1);
            let e = (b + self.mip_count).min(mips);
            (b, e)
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

pub enum RdgPassKind {
    Acceleration(engine_rhi_vulkan::mega::AccelerationBuild),
    GraphicsSecondary {
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<vk::CommandBuffer>,
    },
    Compute {
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        groups: [u32; 3],
    },
    ComputeIndirect {
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        args_buffer: vk::Buffer,
        args_offset: vk::DeviceSize,
    },
    CopyImageToBuffer {
        src_image: RdgImageId,
        dst_buffer: vk::Buffer,
    },
    FillBuffer {
        buffer: vk::Buffer,
        value: u32,
    },
    CopyBuffer {
        src: vk::Buffer,
        dst: vk::Buffer,
        size: vk::DeviceSize,
    },
}

struct RdgPassNode {
    name: &'static str,
    image_accesses: Vec<RdgImageAccess>,
    buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
    kind: RdgPassKind,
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

pub struct RdgBuilder {
    images: Vec<ImageStateTrack>,
    buffers: Vec<BufferStateTrack>,
    buffer_lookup: HashMap<vk::Buffer, RdgBufferId>,
    passes: Vec<RdgPassNode>,
    external_outputs: HashSet<RdgImageId>,
    external_final_usages: Vec<(RdgImageId, RdgUsage)>,
    external_buffer_outputs: HashSet<RdgBufferId>,
    enable_async_compute: bool,
    enable_split_barriers: bool,
    transient_saved_bytes: u64,
}

impl Default for RdgBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl RdgBuilder {
    pub fn new() -> Self {
        Self {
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
    pub(crate) fn import_graphics_compute(&mut self, handle: vk::Buffer) -> RdgBufferId {
        let id = self.track_buffer(handle);
        let b = &mut self.buffers[id.0 as usize];
        b.stage = vk::PipelineStageFlags2::COMPUTE_SHADER;
        b.access = vk::AccessFlags2::SHADER_STORAGE_WRITE;
        b.ever_written = true;
        b.last_was_write = true;
        id
    }

    pub fn image_info(&self, id: RdgImageId) -> RenderImageResource {
        self.images[id.0 as usize].res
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

    /// Ergonomic Graphics-queue pass registration with image accesses (backwards-compatible).
    pub fn add_pass(
        &mut self,
        name: &'static str,
        accesses: Vec<(RdgImageId, RdgUsage)>,
        kind: RdgPassKind,
        pinned: bool,
    ) {
        self.add_pass_full(
            name,
            RdgQueue::Graphics,
            accesses.into_iter().map(RdgImageAccess::from).collect(),
            Vec::new(),
            kind,
            pinned,
        );
    }

    /// Full UE 5.7-grade pass registration supporting:
    /// - Target hardware queue (`Graphics` or `AsyncCompute`)
    /// - Per-mip subresource image accesses (`RdgImageAccess`)
    /// - First-class GPU buffer accesses (`(RdgBufferId, RdgBufferUsage)`)
    pub fn add_pass_full(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
        kind: RdgPassKind,
        pinned: bool,
    ) {
        self.passes.push(RdgPassNode {
            name,
            image_accesses,
            buffer_accesses,
            kind,
            queue,
            pinned,
        });
    }

    /// Compile the declared RDG:
    /// 1. Dual Image+Buffer Backward Dead-Pass Culling from `external_outputs` / `external_buffer_outputs` / `pinned`.
    /// 2. True-dependency Async Compute Fork/Join Wave Scheduling (`Graphics` || `AsyncCompute`).
    /// 3. Transient Heap Alias Lifetime Validation (extended across Async Compute Fork/Join windows!).
    /// 4. Per-Mip Subresource + Buffer Synchronization2 Barrier Synthesis with Read→Read Elision & Aliasing Barriers.
    /// 5. Vulkan 1.3 GPU-Only Split Barrier Promotion (`vkCmdSetEvent2` / `vkCmdWaitEvents2`).
    /// 6. Automatic RenderPass Merging (`MergeRenderPasses`) + External Final Layout Epilogue.
    pub fn compile(
        mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
    ) -> (RhiFramePacket, RdgCompileReport) {
        let total = self.passes.len();

        // -----------------------------------------------------------------------------------------
        // 1. Dual Image + Buffer Backward Reachability Dead-Pass Culling
        // -----------------------------------------------------------------------------------------
        let mut live_images: HashSet<RdgImageId> = self.external_outputs.clone();
        let mut live_buffers: HashSet<RdgBufferId> = self.external_buffer_outputs.clone();
        let mut live_pass = vec![false; total];
        for i in (0..total).rev() {
            let p = &self.passes[i];
            let produces_live = p.pinned
                || p.image_accesses
                    .iter()
                    .any(|a| a.usage.is_write() && live_images.contains(&a.id))
                || p.buffer_accesses
                    .iter()
                    .any(|&(id, u)| u.is_write() && live_buffers.contains(&id));
            if produces_live {
                live_pass[i] = true;
                for a in &p.image_accesses {
                    live_images.insert(a.id);
                }
                for &(id, _) in &p.buffer_accesses {
                    live_buffers.insert(id);
                }
            }
        }

        let mut surviving: Vec<RdgPassNode> = Vec::with_capacity(total);
        for (idx, pass) in self.passes.into_iter().enumerate() {
            if live_pass[idx] {
                surviving.push(pass);
            }
        }
        let executed = surviving.len();

        // -----------------------------------------------------------------------------------------
        // 2. True Data-Dependency Analysis + Async Compute Fork/Join Scheduling
        // -----------------------------------------------------------------------------------------
        // Build exact producer/consumer edges across all surviving passes (images per-mip + buffers).
        let n = surviving.len();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
        {
            let mut last_img_writer: HashMap<(RdgImageId, u32), usize> = HashMap::new();
            let mut last_img_readers: HashMap<(RdgImageId, u32), Vec<usize>> = HashMap::new();
            let mut last_buf_writer: HashMap<RdgBufferId, usize> = HashMap::new();
            let mut last_buf_readers: HashMap<RdgBufferId, Vec<usize>> = HashMap::new();

            let mut add_edge = |u: usize, v: usize| {
                if u < v && !preds[v].contains(&u) {
                    preds[v].push(u);
                    succs[u].push(v);
                }
            };

            for (pi, pass) in surviving.iter().enumerate() {
                for a in &pass.image_accesses {
                    let mips = self.images[a.id.0 as usize].res.mip_levels.max(1);
                    let (mb, me) = a.resolved_mip_range(mips);
                    for m in mb..me {
                        let key = (a.id, m);
                        if a.usage.is_write() {
                            if let Some(&w) = last_img_writer.get(&key) {
                                add_edge(w, pi);
                            }
                            if let Some(rs) = last_img_readers.get(&key) {
                                for &r in rs {
                                    add_edge(r, pi);
                                }
                            }
                            last_img_writer.insert(key, pi);
                            last_img_readers.remove(&key);
                        } else {
                            if let Some(&w) = last_img_writer.get(&key) {
                                add_edge(w, pi);
                            }
                            last_img_readers.entry(key).or_default().push(pi);
                        }
                    }
                }
                for &(bid, usage) in &pass.buffer_accesses {
                    if usage.is_write() {
                        if let Some(&w) = last_buf_writer.get(&bid) {
                            add_edge(w, pi);
                        }
                        if let Some(rs) = last_buf_readers.get(&bid) {
                            for &r in rs {
                                add_edge(r, pi);
                            }
                        }
                        last_buf_writer.insert(bid, pi);
                        last_buf_readers.remove(&bid);
                    } else {
                        if let Some(&w) = last_buf_writer.get(&bid) {
                            add_edge(w, pi);
                        }
                        last_buf_readers.entry(bid).or_default().push(pi);
                    }
                }
            }
        }

        // Partition surviving passes into Graphics order and candidate AsyncCompute waves!
        let mut is_async_pass: Vec<bool> = surviving
            .iter()
            .map(|p| {
                self.enable_async_compute
                    && p.queue == RdgQueue::AsyncCompute
                    && matches!(
                        p.kind,
                        RdgPassKind::Compute { .. } | RdgPassKind::ComputeIndirect { .. }
                    )
            })
            .collect();

        // Map each Graphics pass to its compact graphics-timeline ordinal `0..gfx_count`
        let mut gfx_indices: Vec<usize> = Vec::with_capacity(n);
        let mut pass_to_gfx_ord: Vec<Option<usize>> = vec![None; n];
        for i in 0..n {
            if !is_async_pass[i] {
                pass_to_gfx_ord[i] = Some(gfx_indices.len());
                gfx_indices.push(i);
            }
        }

        // Compute transitive Graphics fork (`max` ancestor Graphics ordinal) and Graphics join (`min`
        // descendant Graphics ordinal) for every AsyncCompute pass!
        let mut async_fork_ord: Vec<Option<usize>> = vec![None; n];
        let mut async_join_ord: Vec<Option<usize>> = vec![None; n];
        for i in 0..n {
            if !is_async_pass[i] {
                continue;
            }
            let mut max_g: Option<usize> = None;
            for &p in &preds[i] {
                let g_opt = if is_async_pass[p] {
                    async_fork_ord[p]
                } else {
                    pass_to_gfx_ord[p]
                };
                if let Some(g) = g_opt {
                    max_g = Some(max_g.map_or(g, |cur| cur.max(g)));
                }
            }
            async_fork_ord[i] = max_g;
        }
        for i in (0..n).rev() {
            if !is_async_pass[i] {
                continue;
            }
            let mut min_g: Option<usize> = None;
            for &s in &succs[i] {
                let g_opt = if is_async_pass[s] {
                    async_join_ord[s]
                } else {
                    pass_to_gfx_ord[s]
                };
                if let Some(g) = g_opt {
                    min_g = Some(min_g.map_or(g, |cur| cur.min(g)));
                }
            }
            async_join_ord[i] = min_g;
        }

        // Only keep an AsyncCompute pass on the Compute queue if it has a valid overlap window
        // `fork + 1 < join` (at least 1 Graphics pass runs in parallel with it!). Otherwise demote to Graphics.
        let mut demoted_any = false;
        for i in 0..n {
            if is_async_pass[i] {
                let valid_overlap = match (async_fork_ord[i], async_join_ord[i]) {
                    (Some(f), Some(j)) => f + 1 < j,
                    (None, Some(j)) => j >= 2, // Can fork after Graphics pass 0 and join at j >= 2
                    _ => false,
                };
                if !valid_overlap {
                    is_async_pass[i] = false;
                    demoted_any = true;
                }
            }
        }
        if demoted_any {
            // Recompute compact Graphics ordinals cleanly if any async pass fell back to Graphics
            gfx_indices.clear();
            pass_to_gfx_ord.fill(None);
            for i in 0..n {
                if !is_async_pass[i] {
                    pass_to_gfx_ord[i] = Some(gfx_indices.len());
                    gfx_indices.push(i);
                }
            }
            async_fork_ord.fill(None);
            async_join_ord.fill(None);
            for i in 0..n {
                if !is_async_pass[i] {
                    continue;
                }
                let mut max_g: Option<usize> = None;
                for &p in &preds[i] {
                    let g_opt = if is_async_pass[p] {
                        async_fork_ord[p]
                    } else {
                        pass_to_gfx_ord[p]
                    };
                    if let Some(g) = g_opt {
                        max_g = Some(max_g.map_or(g, |cur| cur.max(g)));
                    }
                }
                async_fork_ord[i] = max_g;
            }
            for i in (0..n).rev() {
                if !is_async_pass[i] {
                    continue;
                }
                let mut min_g: Option<usize> = None;
                for &s in &succs[i] {
                    let g_opt = if is_async_pass[s] {
                        async_join_ord[s]
                    } else {
                        pass_to_gfx_ord[s]
                    };
                    if let Some(g) = g_opt {
                        min_g = Some(min_g.map_or(g, |cur| cur.min(g)));
                    }
                }
                async_join_ord[i] = min_g;
            }
        }

        // Coalesce AsyncCompute passes into non-overlapping Fork/Join Waves `(fork_gfx, join_gfx, passes[])`!
        struct AsyncWave {
            fork_gfx: usize,
            join_gfx: usize,
            passes: Vec<usize>,
        }
        let mut async_waves: Vec<AsyncWave> = Vec::new();
        let mut async_count = 0usize;
        for i in 0..n {
            if !is_async_pass[i] {
                continue;
            }
            let f = async_fork_ord[i].unwrap_or(0);
            let j = async_join_ord[i].unwrap_or(gfx_indices.len().saturating_sub(1));
            if f + 1 >= j {
                is_async_pass[i] = false;
                continue;
            }
            async_count += 1;
            if let Some(last) = async_waves.last_mut() {
                // Merge into current wave if their overlap intervals intersect!
                if f < last.join_gfx && j > last.fork_gfx {
                    last.fork_gfx = last.fork_gfx.max(f);
                    last.join_gfx = last.join_gfx.min(j);
                    last.passes.push(i);
                    continue;
                }
            }
            async_waves.push(AsyncWave {
                fork_gfx: f,
                join_gfx: j,
                passes: vec![i],
            });
        }
        // Discard any wave whose merged window collapsed (`fork + 1 >= join`) -> fallback cleanly to Graphics
        let mut collapsed = false;
        async_waves.retain(|w| {
            if w.fork_gfx + 1 < w.join_gfx {
                true
            } else {
                for &pi in &w.passes {
                    is_async_pass[pi] = false;
                }
                collapsed = true;
                false
            }
        });
        if collapsed {
            async_count = async_waves.iter().map(|w| w.passes.len()).sum();
            gfx_indices.clear();
            pass_to_gfx_ord.fill(None);
            for i in 0..n {
                if !is_async_pass[i] {
                    pass_to_gfx_ord[i] = Some(gfx_indices.len());
                    gfx_indices.push(i);
                }
            }
        }

        // -----------------------------------------------------------------------------------------
        // 3. Transient Heap Aliasing Lifetime Validation (extended across AsyncCompute Fork/Join!)
        // -----------------------------------------------------------------------------------------
        // Compute each image's effective Graphics-ordinal lifetime `[first_g, last_g]`!
        let mut pass_wave: Vec<Option<usize>> = vec![None; n];
        for (wi, w) in async_waves.iter().enumerate() {
            for &pi in &w.passes {
                pass_wave[pi] = Some(wi);
            }
        }
        let mut img_lifetime: Vec<Option<(usize, usize)>> = vec![None; self.images.len()];
        for (pi, pass) in surviving.iter().enumerate() {
            let (lo, hi) = if let Some(wi) = pass_wave[pi] {
                // Exact UE 5.7 `RenderGraphBuilder.cpp:1618`: AsyncCompute resource lifetimes
                // expand to cover the entire `[fork_gfx, join_gfx]` concurrent window!
                (async_waves[wi].fork_gfx, async_waves[wi].join_gfx)
            } else if let Some(g) = pass_to_gfx_ord[pi] {
                (g, g)
            } else {
                continue;
            };
            for a in &pass.image_accesses {
                let slot = &mut img_lifetime[a.id.0 as usize];
                *slot = Some(match *slot {
                    None => (lo, hi),
                    Some((c_lo, c_hi)) => (c_lo.min(lo), c_hi.max(hi)),
                });
            }
        }
        // Assert ZERO overlapping lifetimes for any two live images sharing overlapping bytes in a TransientHeap!
        for i in 0..self.images.len() {
            let (Some(reg_i), Some((a0, a1))) = (self.images[i].alias, img_lifetime[i]) else {
                continue;
            };
            for (j, &lifetime) in img_lifetime.iter().enumerate().skip(i + 1) {
                let (Some(reg_j), Some((b0, b1))) = (self.images[j].alias, lifetime) else {
                    continue;
                };
                if reg_i.overlaps(reg_j) {
                    debug_assert!(
                        a1 < b0 || b1 < a0,
                        "RDG Transient Aliasing Violation: image {} [{a0}..={a1}] overlaps image {} [{b0}..={b1}] on heap {} bytes {}..{} vs {}..{}",
                        i,
                        j,
                        reg_i.heap_id,
                        reg_i.byte_start,
                        reg_i.byte_end,
                        reg_j.byte_start,
                        reg_j.byte_end,
                    );
                }
            }
        }

        // -----------------------------------------------------------------------------------------
        // 4. Construct Ordered Multi-Queue Batch Schedule (Graphics || AsyncCompute)
        // -----------------------------------------------------------------------------------------
        struct BatchPlan {
            queue: RhiQueueKind,
            pass_indices: Vec<usize>,
            wait_batches: Vec<(usize, vk::PipelineStageFlags2)>,
            needs_signal: bool,
            /// Images to transition to `SHADER_READ_ONLY_OPTIMAL` at batch epilogue before signaling!
            epilogue_read_images: Vec<RdgImageId>,
            /// Buffers written in this batch & read by the opposite queue (flushed before signaling!).
            epilogue_read_buffers: Vec<RdgBufferId>,
        }
        let mut batch_plans: Vec<BatchPlan> = Vec::new();
        if async_waves.is_empty() {
            batch_plans.push(BatchPlan {
                queue: RhiQueueKind::Graphics,
                pass_indices: gfx_indices.clone(),
                wait_batches: vec![],
                needs_signal: false,
                epilogue_read_images: vec![],
                epilogue_read_buffers: vec![],
            });
        } else {
            let mut gfx_cursor = 0usize;
            for wave in &async_waves {
                // Graphics batch up to `fork_gfx` (inclusive)
                let fork_end = (wave.fork_gfx + 1).min(gfx_indices.len());
                let fork_batch_idx = batch_plans.len();

                // Collect images & buffers read by this AsyncCompute wave (transition/flush BEFORE Fork
                // so Graphics & AsyncCompute can concurrently read with ZERO layout/cache race!)
                let mut fork_read_imgs: Vec<RdgImageId> = Vec::new();
                let mut fork_read_bufs: Vec<RdgBufferId> = Vec::new();
                let mut wave_written_imgs: HashSet<RdgImageId> = HashSet::new();
                let mut wave_written_bufs: HashSet<RdgBufferId> = HashSet::new();
                for &pi in &wave.passes {
                    for a in &surviving[pi].image_accesses {
                        if a.usage.is_write() {
                            wave_written_imgs.insert(a.id);
                        } else if !wave_written_imgs.contains(&a.id)
                            && !fork_read_imgs.contains(&a.id)
                        {
                            fork_read_imgs.push(a.id);
                        }
                    }
                    for &(bid, u) in &surviving[pi].buffer_accesses {
                        if u.is_write() {
                            wave_written_bufs.insert(bid);
                        } else if !wave_written_bufs.contains(&bid)
                            && !fork_read_bufs.contains(&bid)
                        {
                            fork_read_bufs.push(bid);
                        }
                    }
                }
                // Collect images & buffers written by this AsyncCompute wave that later Graphics passes read,
                // along with the exact union of Vulkan consumer stages for the Post-Join timeline wait!
                let mut join_read_imgs: Vec<RdgImageId> = Vec::new();
                let mut join_read_bufs: Vec<RdgBufferId> = Vec::new();
                let mut join_wait_stage = vk::PipelineStageFlags2::NONE;
                for &gi in &gfx_indices[wave.join_gfx.min(gfx_indices.len())..] {
                    for a in &surviving[gi].image_accesses {
                        if !a.usage.is_write() && wave_written_imgs.contains(&a.id) {
                            let (_, st, _) = a.usage.vk_state_for_queue(RhiQueueKind::Graphics);
                            join_wait_stage |= st;
                            if !join_read_imgs.contains(&a.id) {
                                join_read_imgs.push(a.id);
                            }
                        }
                    }
                    for &(bid, u) in &surviving[gi].buffer_accesses {
                        if !u.is_write() && wave_written_bufs.contains(&bid) {
                            let (st, _) = u.vk_state_for_queue(RhiQueueKind::Graphics);
                            join_wait_stage |= st;
                            if !join_read_bufs.contains(&bid) {
                                join_read_bufs.push(bid);
                            }
                        }
                    }
                }
                if join_wait_stage == vk::PipelineStageFlags2::NONE {
                    join_wait_stage = vk::PipelineStageFlags2::COMPUTE_SHADER;
                }

                batch_plans.push(BatchPlan {
                    queue: RhiQueueKind::Graphics,
                    pass_indices: gfx_indices[gfx_cursor..fork_end].to_vec(),
                    wait_batches: vec![],
                    needs_signal: true,
                    epilogue_read_images: fork_read_imgs,
                    epilogue_read_buffers: fork_read_bufs,
                });
                gfx_cursor = fork_end;

                // AsyncCompute batch (waits on Graphics Fork batch, signals Compute timeline!)
                let async_batch_idx = batch_plans.len();
                batch_plans.push(BatchPlan {
                    queue: RhiQueueKind::AsyncCompute,
                    pass_indices: wave.passes.clone(),
                    wait_batches: vec![(fork_batch_idx, vk::PipelineStageFlags2::COMPUTE_SHADER)],
                    needs_signal: true,
                    epilogue_read_images: join_read_imgs,
                    epilogue_read_buffers: join_read_bufs,
                });

                // Overlapped Graphics batch `(fork_gfx + 1) .. join_gfx` (runs CONCURRENTLY with AsyncCompute!)
                let join_start = wave.join_gfx.min(gfx_indices.len());
                if gfx_cursor < join_start {
                    batch_plans.push(BatchPlan {
                        queue: RhiQueueKind::Graphics,
                        pass_indices: gfx_indices[gfx_cursor..join_start].to_vec(),
                        wait_batches: vec![],
                        needs_signal: false,
                        epilogue_read_images: vec![],
                        epilogue_read_buffers: vec![],
                    });
                    gfx_cursor = join_start;
                }

                // Post-Join Graphics batch (will accumulate passes up to next wave or frame end!)
                batch_plans.push(BatchPlan {
                    queue: RhiQueueKind::Graphics,
                    pass_indices: Vec::new(),
                    wait_batches: vec![(async_batch_idx, join_wait_stage)],
                    needs_signal: false,
                    epilogue_read_images: vec![],
                    epilogue_read_buffers: vec![],
                });
            }
            if gfx_cursor < gfx_indices.len()
                && let Some(last_gfx) = batch_plans
                    .iter_mut()
                    .rev()
                    .find(|b| b.queue == RhiQueueKind::Graphics)
            {
                last_gfx
                    .pass_indices
                    .extend_from_slice(&gfx_indices[gfx_cursor..]);
            }
        }

        // -----------------------------------------------------------------------------------------
        // 5. Barrier Synthesis (Per-Mip + Buffers + Read->Read Elision + Aliasing + Split Events!)
        // -----------------------------------------------------------------------------------------
        let mut surviving_opt: Vec<Option<RdgPassNode>> = surviving.into_iter().map(Some).collect();
        let mut generated_image_barriers = 0usize;
        let mut generated_buffer_barriers = 0usize;
        let mut generated_aliasing_barriers = 0usize;
        let mut merged_read_barriers_saved = 0usize;
        let mut split_barrier_events = 0usize;
        let mut merged_render_passes = 0usize;

        // Track active alias-heap writers/readers so transitioning to a new aliased image emits
        // an exact Vulkan 1.3 `MemoryBarrierDesc` handoff (`AddAliasingTransition`)!
        struct AliasOccupant {
            img_id: RdgImageId,
            region: RdgAliasRegion,
            stage: vk::PipelineStageFlags2,
            access: vk::AccessFlags2,
            queue: RhiQueueKind,
        }
        let mut alias_occupants: Vec<AliasOccupant> = Vec::new();

        let last_gfx_batch_idx = batch_plans
            .iter()
            .rposition(|b| b.queue == RhiQueueKind::Graphics)
            .unwrap_or(0);

        let mut compiled_batches: Vec<RhiSubmitBatch> = Vec::with_capacity(batch_plans.len());

        for (b_idx, bplan) in batch_plans.iter().enumerate() {
            let queue = bplan.queue;
            let num_local = bplan.pass_indices.len();
            let mut local_compiled: Vec<CompiledPassSubmit> = Vec::with_capacity(num_local);
            let mut epilogue_split_sets: Vec<Vec<(u32, BarrierPlan)>> = vec![Vec::new(); num_local];
            let mut prologue_split_waits: Vec<Vec<(u32, BarrierPlan)>> =
                vec![Vec::new(); num_local];
            // Coalesce all Split Barrier resources sharing the same `(prod_pos, local_pos)` into 1 `VkEvent`!
            let mut split_pair_event: HashMap<(usize, usize), u32> = HashMap::new();
            let mut next_event_idx: u32 = 0;

            for (local_pos, &pi) in bplan.pass_indices.iter().enumerate() {
                let pass = surviving_opt[pi]
                    .take()
                    .expect("each surviving pass scheduled once");
                let mut barriers = BarrierPlan::default();

                // 5A. Per-Subresource Image Barriers + Read->Read Elision + Transient Aliasing Handoff
                for a in &pass.image_accesses {
                    let img_idx = a.id.0 as usize;
                    let total_mips = self.images[img_idx].res.mip_levels.max(1);
                    let (mb, me) = a.resolved_mip_range(total_mips);
                    let (dst_layout, dst_stage, dst_access) = a.usage.vk_state_for_queue(queue);

                    // Transient Heap Aliasing Handoff check (`VK_IMAGE_CREATE_ALIAS_BIT`):
                    if let Some(reg) = self.images[img_idx].alias {
                        let mut prev_stage = vk::PipelineStageFlags2::NONE;
                        let mut prev_access = vk::AccessFlags2::NONE;
                        let mut need_alias_mem = false;
                        for occ in &alias_occupants {
                            if occ.img_id != a.id && occ.region.overlaps(reg) {
                                if occ.queue == queue {
                                    prev_stage |= occ.stage;
                                    prev_access |= occ.access;
                                }
                                need_alias_mem = true;
                            }
                        }
                        if need_alias_mem {
                            barriers.memory_barriers.push(MemoryBarrierDesc {
                                src_stage: if prev_stage == vk::PipelineStageFlags2::NONE {
                                    vk::PipelineStageFlags2::TOP_OF_PIPE
                                } else {
                                    prev_stage
                                },
                                src_access: prev_access,
                                dst_stage,
                                dst_access,
                            });
                            generated_aliasing_barriers += 1;
                            // Reset subresource layouts to UNDEFINED since physical memory was overwritten
                            for sub in &mut self.images[img_idx].mips {
                                sub.layout = vk::ImageLayout::UNDEFINED;
                                sub.stage = vk::PipelineStageFlags2::TOP_OF_PIPE;
                                sub.access = vk::AccessFlags2::NONE;
                                sub.visible_stages = vk::PipelineStageFlags2::NONE;
                                sub.visible_accesses = vk::AccessFlags2::NONE;
                                sub.ever_written = false;
                                sub.last_was_write = false;
                                sub.last_pass_in_batch = None;
                            }
                            alias_occupants.retain(|occ| !occ.region.overlaps(reg));
                        }
                        if let Some(existing) = alias_occupants
                            .iter_mut()
                            .find(|occ| occ.img_id == a.id && occ.queue == queue)
                        {
                            existing.stage |= dst_stage;
                            existing.access |= dst_access;
                        } else {
                            alias_occupants.push(AliasOccupant {
                                img_id: a.id,
                                region: reg,
                                stage: dst_stage,
                                access: dst_access,
                                queue,
                            });
                        }
                    }

                    // Check if whole-image range has uniform state -> emit single coalesced barrier!
                    let full_range = mb == 0 && me == total_mips;
                    let uniform_state = full_range
                        && self.images[img_idx].mips[1..]
                            .iter()
                            .all(|s| *s == self.images[img_idx].mips[0]);

                    let mut emit_img_transition =
                        |sub: &mut SubresourceTrack,
                         base_mip: u32,
                         mip_count: u32,
                         img_handle: vk::Image,
                         aspect: vk::ImageAspectFlags,
                         barriers: &mut BarrierPlan,
                         epilogue_sets: &mut [Vec<(u32, BarrierPlan)>],
                         prologue_waits: &mut [Vec<(u32, BarrierPlan)>],
                         next_ev: &mut u32,
                         img_bar_cnt: &mut usize,
                         rr_saved: &mut usize,
                         split_cnt: &mut usize| {
                            // Same-queue consecutive batches (e.g. Graphics Batch 0 -> Graphics Batch 2 across a Fork)
                            // have NO semaphore between them, so barriers must still reference `sub.stage/access`!
                            // Opposite-queue transitions have a Timeline Semaphore guaranteeing memory visibility.
                            let same_batch = sub.last_batch_idx == Some(b_idx);
                            let same_queue = sub.last_queue == queue;
                            let already_visible = !sub.ever_written
                                || !same_queue
                                || (sub.visible_stages.contains(dst_stage)
                                    && sub.visible_accesses.contains(dst_access));
                            if sub.layout == dst_layout
                                && !sub.last_was_write
                                && !a.usage.is_write()
                                && already_visible
                            {
                                // Pure Read->Read in identical layout with already-visible cache scope: ZERO barrier!
                                *rr_saved += 1;
                                if same_queue && sub.last_batch_idx.is_some() {
                                    sub.stage |= dst_stage;
                                    sub.access |= dst_access;
                                } else {
                                    sub.stage = dst_stage;
                                    sub.access = dst_access;
                                }
                                sub.visible_stages |= dst_stage;
                                sub.visible_accesses |= dst_access;
                                sub.last_pass_in_batch = Some(local_pos);
                                sub.last_batch_idx = Some(b_idx);
                                sub.last_queue = queue;
                                return;
                            }

                            let (src_stage, src_access) =
                                if !same_queue && sub.last_batch_idx.is_some() {
                                    // Cross-queue: Timeline Semaphore already made writes visible!
                                    (vk::PipelineStageFlags2::TOP_OF_PIPE, vk::AccessFlags2::NONE)
                                } else if sub.last_was_write {
                                    (sub.stage, sub.access)
                                } else {
                                    // WAR or initial UNDEFINED transition: execution dependency only
                                    (sub.stage, vk::AccessFlags2::NONE)
                                };

                            let desc = ImageBarrierDesc {
                                image: img_handle,
                                aspect,
                                base_mip,
                                mip_count,
                                base_layer: 0,
                                layer_count: vk::REMAINING_ARRAY_LAYERS,
                                src_stage,
                                src_access,
                                dst_stage,
                                dst_access,
                                old_layout: sub.layout,
                                new_layout: dst_layout,
                            };

                            // Promote distant same-batch RAW barriers (`local_pos >= prod + 2`) to coalesced Split Events!
                            let can_split = self.enable_split_barriers
                                && same_batch
                                && sub.last_was_write
                                && sub.layout != vk::ImageLayout::UNDEFINED
                                && src_stage != vk::PipelineStageFlags2::TOP_OF_PIPE
                                && matches!(sub.last_pass_in_batch, Some(p) if local_pos >= p + 2)
                                && (split_pair_event
                                    .contains_key(&(sub.last_pass_in_batch.unwrap(), local_pos))
                                    || (*next_ev as usize) < MAX_SPLIT_BARRIER_EVENTS);

                            if can_split {
                                let prod_pos = sub.last_pass_in_batch.unwrap();
                                if let Some(&ev) = split_pair_event.get(&(prod_pos, local_pos)) {
                                    if let Some((_, plan)) =
                                        epilogue_sets[prod_pos].iter_mut().find(|(e, _)| *e == ev)
                                    {
                                        plan.image_barriers.push(desc);
                                    }
                                    if let Some((_, plan)) =
                                        prologue_waits[local_pos].iter_mut().find(|(e, _)| *e == ev)
                                    {
                                        plan.image_barriers.push(desc);
                                    }
                                } else {
                                    let ev = *next_ev;
                                    *next_ev += 1;
                                    split_pair_event.insert((prod_pos, local_pos), ev);
                                    let mut sp = BarrierPlan::default();
                                    sp.image_barriers.push(desc);
                                    epilogue_sets[prod_pos].push((ev, sp.clone()));
                                    prologue_waits[local_pos].push((ev, sp));
                                    *split_cnt += 1;
                                }
                                *img_bar_cnt += 1;
                            } else {
                                barriers.image_barriers.push(desc);
                                *img_bar_cnt += 1;
                            }

                            sub.layout = dst_layout;
                            if a.usage.is_write() {
                                sub.stage = dst_stage;
                                sub.access = dst_access;
                                sub.ever_written = true;
                                sub.visible_stages = vk::PipelineStageFlags2::NONE;
                                sub.visible_accesses = vk::AccessFlags2::NONE;
                            } else {
                                if !sub.last_was_write && same_queue && sub.last_batch_idx.is_some()
                                {
                                    sub.stage |= dst_stage;
                                    sub.access |= dst_access;
                                } else {
                                    sub.stage = dst_stage;
                                    sub.access = dst_access;
                                }
                                sub.visible_stages |= dst_stage;
                                sub.visible_accesses |= dst_access;
                            }
                            sub.last_was_write = a.usage.is_write();
                            sub.last_pass_in_batch = Some(local_pos);
                            sub.last_batch_idx = Some(b_idx);
                            sub.last_queue = queue;
                        };

                    let img_handle = self.images[img_idx].res.image;
                    let aspect = self.images[img_idx].res.aspect;
                    if uniform_state {
                        let mut rep = self.images[img_idx].mips[0];
                        emit_img_transition(
                            &mut rep,
                            0,
                            vk::REMAINING_MIP_LEVELS,
                            img_handle,
                            aspect,
                            &mut barriers,
                            &mut epilogue_split_sets,
                            &mut prologue_split_waits,
                            &mut next_event_idx,
                            &mut generated_image_barriers,
                            &mut merged_read_barriers_saved,
                            &mut split_barrier_events,
                        );
                        for sub in &mut self.images[img_idx].mips {
                            *sub = rep;
                        }
                    } else {
                        for m in mb..me {
                            let sub = &mut self.images[img_idx].mips[m as usize];
                            emit_img_transition(
                                sub,
                                m,
                                1,
                                img_handle,
                                aspect,
                                &mut barriers,
                                &mut epilogue_split_sets,
                                &mut prologue_split_waits,
                                &mut next_event_idx,
                                &mut generated_image_barriers,
                                &mut merged_read_barriers_saved,
                                &mut split_barrier_events,
                            );
                        }
                    }
                }

                // 5B. First-Class Automatic Buffer Barriers + Vulkan 1.3 Memory-Model Read->Read Elision!
                for &(bid, usage) in &pass.buffer_accesses {
                    let btrack = &mut self.buffers[bid.0 as usize];
                    let (dst_stage, dst_access) = usage.vk_state_for_queue(queue);
                    let same_queue = btrack.last_queue == queue;
                    let already_visible = !btrack.ever_written
                        || !same_queue
                        || (btrack.visible_stages.contains(dst_stage)
                            && btrack.visible_accesses.contains(dst_access));

                    if !btrack.last_was_write && !usage.is_write() && already_visible {
                        // Read->Read with already-visible stage/access scope (or static buffer): ZERO barrier!
                        if btrack.last_batch_idx.is_some() {
                            merged_read_barriers_saved += 1;
                        }
                        if same_queue && btrack.last_batch_idx.is_some() {
                            btrack.stage |= dst_stage;
                            btrack.access |= dst_access;
                        } else {
                            btrack.stage = dst_stage;
                            btrack.access = dst_access;
                        }
                        btrack.visible_stages |= dst_stage;
                        btrack.visible_accesses |= dst_access;
                        btrack.last_pass_in_batch = Some(local_pos);
                        btrack.last_batch_idx = Some(b_idx);
                        btrack.last_queue = queue;
                        continue;
                    }

                    // UE 5.7 `BeginUAVOverlap`: consecutive `ComputeAtomicOverlap` passes on the same queue
                    // (e.g. `ClusterSoftRast || BrickSoftRast` atomic `InterlockedMax` on `vis64_buf`, or
                    // disjoint depth-bucket blocks) overlap concurrently on GPU SMs with ZERO WAW barrier!
                    let is_atomic_overlap = usage == RdgBufferUsage::ComputeAtomicOverlap;
                    if same_queue && btrack.last_was_atomic_overlap && is_atomic_overlap {
                        btrack.stage |= dst_stage;
                        btrack.access |= dst_access;
                        btrack.last_pass_in_batch = Some(local_pos);
                        btrack.last_batch_idx = Some(b_idx);
                        btrack.last_queue = queue;
                        continue;
                    }

                    // Same-queue hazard (RAW, WAW, WAR, or new reader stage/access scope needing visibility!)
                    // Cross-queue hazard is already synchronized by the Fork/Join Timeline Semaphore.
                    let needs_bar =
                        same_queue && (btrack.last_batch_idx.is_some() || btrack.ever_written);
                    if needs_bar {
                        let desc = BufferBarrierDesc {
                            buffer: btrack.handle,
                            offset: 0,
                            size: vk::WHOLE_SIZE,
                            src_stage: btrack.stage,
                            src_access: if btrack.last_was_write {
                                btrack.access
                            } else {
                                vk::AccessFlags2::NONE
                            },
                            dst_stage,
                            dst_access,
                        };
                        // Batch SSBO buffer barriers directly into each pass's single `vkCmdPipelineBarrier2`
                        // (per NVIDIA Vulkan Best Practices: reserve GPU-only `VkEvent` Split Barriers for
                        // heavy RenderTarget/Image layout+ROP transitions so SSBOs don't emit dozens of events!).
                        barriers.buffer_barriers.push(desc);
                        generated_buffer_barriers += 1;
                    }

                    if usage.is_write() {
                        btrack.stage = dst_stage;
                        btrack.access = dst_access;
                        btrack.ever_written = true;
                        btrack.visible_stages = vk::PipelineStageFlags2::NONE;
                        btrack.visible_accesses = vk::AccessFlags2::NONE;
                    } else {
                        if !btrack.last_was_write && same_queue && btrack.last_batch_idx.is_some() {
                            btrack.stage |= dst_stage;
                            btrack.access |= dst_access;
                        } else {
                            btrack.stage = dst_stage;
                            btrack.access = dst_access;
                        }
                        btrack.visible_stages |= dst_stage;
                        btrack.visible_accesses |= dst_access;
                    }
                    btrack.last_was_write = usage.is_write();
                    btrack.last_was_atomic_overlap = is_atomic_overlap;
                    btrack.last_pass_in_batch = Some(local_pos);
                    btrack.last_batch_idx = Some(b_idx);
                    btrack.last_queue = queue;
                }

                // 5C. Emit CompiledPassSubmit
                let compiled = match pass.kind {
                    RdgPassKind::Acceleration(build) => CompiledPassSubmit::Acceleration {
                        name: pass.name,
                        barriers,
                        build,
                    },
                    RdgPassKind::GraphicsSecondary {
                        rendering,
                        secondary_cmds,
                    } => CompiledPassSubmit::GraphicsSecondary {
                        name: pass.name.into(),
                        barriers,
                        rendering,
                        secondary_cmds,
                    },
                    RdgPassKind::Compute {
                        pipeline,
                        push_constants,
                        groups,
                    } => CompiledPassSubmit::ComputeDispatch {
                        name: pass.name,
                        barriers,
                        pipeline,
                        push_constants,
                        groups,
                    },
                    RdgPassKind::ComputeIndirect {
                        pipeline,
                        push_constants,
                        args_buffer,
                        args_offset,
                    } => CompiledPassSubmit::ComputeDispatchIndirect {
                        name: pass.name,
                        barriers,
                        pipeline,
                        push_constants,
                        args_buffer,
                        args_offset,
                    },
                    RdgPassKind::CopyImageToBuffer {
                        src_image,
                        dst_buffer,
                    } => {
                        let info = self.images[src_image.0 as usize].res;
                        CompiledPassSubmit::CopyImageToBuffer {
                            name: pass.name,
                            barriers,
                            src_image: info.image,
                            src_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            dst_buffer,
                            extent: info.extent,
                        }
                    }
                    RdgPassKind::FillBuffer { buffer, value } => CompiledPassSubmit::FillBuffer {
                        name: pass.name,
                        barriers,
                        buffer,
                        value,
                    },
                    RdgPassKind::CopyBuffer { src, dst, size } => CompiledPassSubmit::CopyBuffer {
                        name: pass.name,
                        barriers,
                        src,
                        dst,
                        size,
                    },
                };
                local_compiled.push(compiled);
            }

            // 5D. Splice Split Barrier `SetSplitEvent` (Producer Epilogue) & `WaitSplitEvent` (Consumer Prologue),
            //     AND perform Automatic RenderPass Merging (`MergeRenderPasses`) on Graphics batches!
            let mut batch_passes: Vec<CompiledPassSubmit> =
                Vec::with_capacity(local_compiled.len() + (next_event_idx as usize) * 2);
            for (local_pos, pass_cmd) in local_compiled.into_iter().enumerate() {
                for (ev, sp) in std::mem::take(&mut prologue_split_waits[local_pos]) {
                    batch_passes.push(CompiledPassSubmit::WaitSplitEvent {
                        name: "RdgSplitBarrierWait",
                        event_idx: ev,
                        barriers: sp,
                    });
                }

                // Automatic UE 5.7 `MergeRenderPasses`: merge consecutive compatible `GraphicsSecondary`
                // passes when there are zero barriers between them and attachments match with `LOAD`!
                let merged = if queue == RhiQueueKind::Graphics
                    && let CompiledPassSubmit::GraphicsSecondary {
                        name: ref cur_name,
                        barriers: ref cur_bar,
                        rendering: ref cur_ren,
                        secondary_cmds: ref cur_cmds,
                        ..
                    } = pass_cmd
                    && cur_bar.is_empty()
                    && let Some(CompiledPassSubmit::GraphicsSecondary {
                        name: prev_name,
                        rendering: prev_ren,
                        secondary_cmds: prev_cmds,
                        ..
                    }) = batch_passes.last_mut()
                    && can_merge_dynamic_rendering(prev_ren, cur_ren)
                {
                    for (dst_att, src_att) in prev_ren
                        .color_attachments
                        .iter_mut()
                        .zip(&cur_ren.color_attachments)
                    {
                        dst_att.store_op = src_att.store_op;
                    }
                    if let (Some(dst_dep), Some(src_dep)) =
                        (prev_ren.depth_attachment.as_mut(), cur_ren.depth_attachment)
                    {
                        dst_dep.store_op = src_dep.store_op;
                    }
                    prev_name.to_mut().push_str(" + ");
                    prev_name.to_mut().push_str(cur_name);
                    prev_cmds.extend_from_slice(cur_cmds);
                    merged_render_passes += 1;
                    true
                } else {
                    false
                };
                if !merged {
                    batch_passes.push(pass_cmd);
                }

                for (ev, sp) in std::mem::take(&mut epilogue_split_sets[local_pos]) {
                    batch_passes.push(CompiledPassSubmit::SetSplitEvent {
                        name: "RdgSplitBarrierSet",
                        event_idx: ev,
                        barriers: sp,
                    });
                }
            }

            // 5E. Cross-Queue Epilogue Transitions (before Fork/Join Timeline Signal!)
            // Ensures images/buffers read on the opposite queue (or concurrently on BOTH queues) are
            // ALREADY transitioned & cache-visible before signaling the timeline semaphore!
            if !bplan.epilogue_read_images.is_empty() || !bplan.epilogue_read_buffers.is_empty() {
                let mut epi_bar = BarrierPlan::default();
                let (_, epi_img_stage, epi_img_access) =
                    RdgUsage::ShaderSampledRead.vk_state_for_queue(queue);
                for &img_id in &bplan.epilogue_read_images {
                    let img = &mut self.images[img_id.0 as usize];
                    let img_handle = img.res.image;
                    let aspect = img.res.aspect;
                    let uniform = img.mips[1..].iter().all(|s| *s == img.mips[0]);
                    if uniform {
                        let sub0 = img.mips[0];
                        if sub0.layout != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                            || sub0.last_was_write
                        {
                            epi_bar.image_barriers.push(ImageBarrierDesc::full_range(
                                img_handle,
                                aspect,
                                if sub0.last_queue == queue && sub0.last_batch_idx.is_some() {
                                    sub0.stage
                                } else {
                                    vk::PipelineStageFlags2::TOP_OF_PIPE
                                },
                                if sub0.last_queue == queue
                                    && sub0.last_batch_idx.is_some()
                                    && sub0.last_was_write
                                {
                                    sub0.access
                                } else {
                                    vk::AccessFlags2::NONE
                                },
                                epi_img_stage,
                                epi_img_access,
                                sub0.layout,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            ));
                            generated_image_barriers += 1;
                            for sub in &mut img.mips {
                                sub.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                                sub.stage = epi_img_stage;
                                sub.access = epi_img_access;
                                sub.visible_stages = epi_img_stage;
                                sub.visible_accesses = epi_img_access;
                                sub.last_was_write = false;
                                sub.last_batch_idx = Some(b_idx);
                                sub.last_queue = queue;
                            }
                        }
                    } else {
                        for (m, sub) in img.mips.iter_mut().enumerate() {
                            if sub.layout != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                                || sub.last_was_write
                            {
                                epi_bar.image_barriers.push(ImageBarrierDesc {
                                    image: img_handle,
                                    aspect,
                                    base_mip: m as u32,
                                    mip_count: 1,
                                    base_layer: 0,
                                    layer_count: vk::REMAINING_ARRAY_LAYERS,
                                    src_stage: if sub.last_queue == queue
                                        && sub.last_batch_idx.is_some()
                                    {
                                        sub.stage
                                    } else {
                                        vk::PipelineStageFlags2::TOP_OF_PIPE
                                    },
                                    src_access: if sub.last_queue == queue
                                        && sub.last_batch_idx.is_some()
                                        && sub.last_was_write
                                    {
                                        sub.access
                                    } else {
                                        vk::AccessFlags2::NONE
                                    },
                                    dst_stage: epi_img_stage,
                                    dst_access: epi_img_access,
                                    old_layout: sub.layout,
                                    new_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                });
                                generated_image_barriers += 1;
                                sub.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                                sub.stage = epi_img_stage;
                                sub.access = epi_img_access;
                                sub.visible_stages = epi_img_stage;
                                sub.visible_accesses = epi_img_access;
                                sub.last_was_write = false;
                                sub.last_batch_idx = Some(b_idx);
                                sub.last_queue = queue;
                            }
                        }
                    }
                }
                let (epi_buf_stage, epi_buf_access) =
                    RdgBufferUsage::AllShaderStorageRead.vk_state_for_queue(queue);
                for &bid in &bplan.epilogue_read_buffers {
                    let btrack = &mut self.buffers[bid.0 as usize];
                    if btrack.last_was_write && btrack.last_queue == queue {
                        epi_bar.buffer_barriers.push(BufferBarrierDesc {
                            buffer: btrack.handle,
                            offset: 0,
                            size: vk::WHOLE_SIZE,
                            src_stage: btrack.stage,
                            src_access: btrack.access,
                            dst_stage: epi_buf_stage,
                            dst_access: epi_buf_access,
                        });
                        generated_buffer_barriers += 1;
                        btrack.stage = epi_buf_stage;
                        btrack.access = epi_buf_access;
                        btrack.visible_stages = epi_buf_stage;
                        btrack.visible_accesses = epi_buf_access;
                        btrack.last_was_write = false;
                        btrack.last_was_atomic_overlap = false;
                        btrack.last_batch_idx = Some(b_idx);
                        btrack.last_queue = queue;
                    }
                }
                if !epi_bar.is_empty() {
                    batch_passes.push(CompiledPassSubmit::BarrierOnly {
                        name: "RdgCrossQueueEpilogueTransition",
                        barriers: epi_bar,
                    });
                }
            }

            // 5F. Frame-End External Output Final Transitions (on the last Graphics batch)
            if b_idx == last_gfx_batch_idx && !self.external_final_usages.is_empty() {
                let mut final_bar = BarrierPlan::default();
                for &(img_id, final_usage) in &self.external_final_usages {
                    let img = &mut self.images[img_id.0 as usize];
                    let img_handle = img.res.image;
                    let aspect = img.res.aspect;
                    let (dst_layout, dst_stage, dst_access) =
                        final_usage.vk_state_for_queue(RhiQueueKind::Graphics);
                    let uniform = img.mips[1..].iter().all(|s| *s == img.mips[0]);
                    if uniform {
                        let sub0 = img.mips[0];
                        let needs = sub0.layout != dst_layout
                            || (sub0.last_was_write && sub0.last_batch_idx == Some(b_idx));
                        if needs {
                            final_bar.image_barriers.push(ImageBarrierDesc::full_range(
                                img_handle,
                                aspect,
                                if sub0.last_batch_idx == Some(b_idx) {
                                    sub0.stage
                                } else {
                                    vk::PipelineStageFlags2::TOP_OF_PIPE
                                },
                                if sub0.last_batch_idx == Some(b_idx) && sub0.last_was_write {
                                    sub0.access
                                } else {
                                    vk::AccessFlags2::NONE
                                },
                                dst_stage,
                                dst_access,
                                sub0.layout,
                                dst_layout,
                            ));
                            generated_image_barriers += 1;
                            for sub in &mut img.mips {
                                sub.layout = dst_layout;
                                sub.stage = dst_stage;
                                sub.access = dst_access;
                                sub.last_was_write = false;
                            }
                        }
                    } else {
                        for (m, sub) in img.mips.iter_mut().enumerate() {
                            let needs = sub.layout != dst_layout
                                || (sub.last_was_write && sub.last_batch_idx == Some(b_idx));
                            if needs {
                                final_bar.image_barriers.push(ImageBarrierDesc {
                                    image: img_handle,
                                    aspect,
                                    base_mip: m as u32,
                                    mip_count: 1,
                                    base_layer: 0,
                                    layer_count: vk::REMAINING_ARRAY_LAYERS,
                                    src_stage: if sub.last_batch_idx == Some(b_idx) {
                                        sub.stage
                                    } else {
                                        vk::PipelineStageFlags2::TOP_OF_PIPE
                                    },
                                    src_access: if sub.last_batch_idx == Some(b_idx)
                                        && sub.last_was_write
                                    {
                                        sub.access
                                    } else {
                                        vk::AccessFlags2::NONE
                                    },
                                    dst_stage,
                                    dst_access,
                                    old_layout: sub.layout,
                                    new_layout: dst_layout,
                                });
                                generated_image_barriers += 1;
                                sub.layout = dst_layout;
                                sub.stage = dst_stage;
                                sub.access = dst_access;
                                sub.last_was_write = false;
                            }
                        }
                    }
                }
                if !final_bar.is_empty() {
                    batch_passes.push(CompiledPassSubmit::BarrierOnly {
                        name: "RdgExternalOutputsFinalTransition",
                        barriers: final_bar,
                    });
                }
            }

            compiled_batches.push(RhiSubmitBatch {
                queue,
                passes: batch_passes,
                wait_batches: bplan.wait_batches.clone(),
                needs_signal: bplan.needs_signal,
                used_split_events: next_event_idx,
            });
        }

        let generated_barriers =
            generated_image_barriers + generated_buffer_barriers + generated_aliasing_barriers;
        let submit_batches = compiled_batches.len();

        let report = RdgCompileReport {
            total_declared_passes: total,
            executed_passes: executed,
            culled_dead_passes: total - executed,
            generated_barriers,
            generated_image_barriers,
            generated_buffer_barriers,
            generated_aliasing_barriers,
            merged_read_barriers_saved,
            split_barrier_events,
            merged_render_passes,
            async_compute_passes: async_count,
            submit_batches,
            transient_heap_saved_bytes: self.transient_saved_bytes,
        };
        let packet = RhiFramePacket {
            frame_index,
            transfer_copies,
            image_copies: Vec::new(),
            batches: compiled_batches,
            present_blit_src: None,
        };
        (packet, report)
    }
}

fn can_merge_dynamic_rendering(
    prev: &DynamicRenderingPassDesc,
    next: &DynamicRenderingPassDesc,
) -> bool {
    if prev.render_area != next.render_area
        || prev.color_attachments.len() != next.color_attachments.len()
    {
        return false;
    }
    for (a, b) in prev.color_attachments.iter().zip(&next.color_attachments) {
        if a.view != b.view || a.layout != b.layout || b.load_op != vk::AttachmentLoadOp::LOAD {
            return false;
        }
    }
    match (prev.depth_attachment, next.depth_attachment) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.view == b.view && a.layout == b.layout && b.load_op == vk::AttachmentLoadOp::LOAD
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    fn dummy_img(handle: u64, mips: u32) -> RenderImageResource {
        RenderImageResource {
            image: vk::Image::from_raw(handle),
            view: vk::ImageView::null(),
            format: vk::Format::R16G16B16A16_SFLOAT,
            aspect: vk::ImageAspectFlags::COLOR,
            extent: vk::Extent3D {
                width: 64,
                height: 64,
                depth: 1,
            },
            mip_levels: mips,
            sampled_slot: 0,
            storage_slot: 0,
        }
    }

    #[test]
    fn rdg_dead_pass_culling_and_barrier_synthesis() {
        let mut rdg = RdgBuilder::new();
        let a = rdg.register_image(dummy_img(1, 1), vk::ImageLayout::UNDEFINED);
        let b = rdg.register_image(dummy_img(2, 1), vk::ImageLayout::UNDEFINED);
        let dead = rdg.register_image(dummy_img(3, 1), vk::ImageLayout::UNDEFINED);

        rdg.add_pass(
            "produce_a",
            vec![(a, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.add_pass(
            "unused_debug_pass",
            vec![(dead, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.add_pass(
            "consume_a_produce_b",
            vec![
                (a, RdgUsage::ShaderSampledRead),
                (b, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.mark_external_output(b);

        let (packet, report) = rdg.compile(1, vec![]);
        assert_eq!(report.total_declared_passes, 3);
        assert_eq!(report.executed_passes, 2);
        assert_eq!(report.culled_dead_passes, 1);
        assert!(report.generated_barriers >= 3);
        assert_eq!(packet.batches.len(), 1);
        assert_eq!(packet.batches[0].passes.len(), 2);
    }

    #[test]
    fn rdg_buffer_culling_read_read_elision_and_per_mip_bloom() {
        let mut rdg = RdgBuilder::new();
        rdg.set_split_barriers_enabled(false);
        let buf_live = rdg.track_buffer(vk::Buffer::from_raw(100));
        let buf_dead = rdg.track_buffer(vk::Buffer::from_raw(101));
        let bloom = rdg.register_image(dummy_img(200, 3), vk::ImageLayout::UNDEFINED);

        rdg.add_pass_full(
            "write_live_buf",
            RdgQueue::Graphics,
            vec![],
            vec![(buf_live, RdgBufferUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.add_pass_full(
            "write_dead_buf",
            RdgQueue::Graphics,
            vec![],
            vec![(buf_dead, RdgBufferUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.add_pass_full(
            "bloom_mip0",
            RdgQueue::Graphics,
            vec![RdgImageAccess::mip(bloom, 0, RdgUsage::ComputeStorageWrite)],
            vec![(buf_live, RdgBufferUsage::ComputeStorageRead)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        // Second reader of `buf_live` + per-mip Bloom Mip0->Mip1 transition
        rdg.add_pass_full(
            "bloom_mip1",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::mip(bloom, 0, RdgUsage::ShaderSampledRead),
                RdgImageAccess::mip(bloom, 1, RdgUsage::ComputeStorageWrite),
            ],
            vec![(buf_live, RdgBufferUsage::ComputeStorageRead)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        // Third reader of `bloom` Mip 0 -> Read->Read elided!
        rdg.add_pass_full(
            "bloom_mip2",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::mip(bloom, 0, RdgUsage::ShaderSampledRead),
                RdgImageAccess::mip(bloom, 1, RdgUsage::ShaderSampledRead),
                RdgImageAccess::mip(bloom, 2, RdgUsage::ComputeStorageWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.mark_external_output_with_usage(bloom, RdgUsage::TransferSrc);

        let (_pkt, rep) = rdg.compile(1, vec![]);
        assert_eq!(
            rep.culled_dead_passes, 1,
            "dead buffer producer must be culled"
        );
        assert_eq!(rep.executed_passes, 4);
        assert_eq!(
            rep.generated_buffer_barriers, 1,
            "only RAW write->read emits a buffer barrier; second read is elided!"
        );
        assert!(
            rep.merged_read_barriers_saved >= 2,
            "expected both buffer and image Read->Read barriers elided, got {}",
            rep.merged_read_barriers_saved
        );
    }

    #[test]
    fn rdg_async_compute_fork_join_and_transient_aliasing() {
        let mut rdg = RdgBuilder::new();
        rdg.set_async_compute_enabled(true);
        let gbuf = rdg.register_aliased_image(
            dummy_img(10, 1),
            vk::ImageLayout::UNDEFINED,
            RdgAliasRegion {
                heap_id: 0,
                byte_start: 0,
                byte_end: 16_000_000,
            },
        );
        let smap = rdg.register_image(dummy_img(11, 1), vk::ImageLayout::UNDEFINED);
        let gtao = rdg.register_image(dummy_img(12, 1), vk::ImageLayout::UNDEFINED);
        let hdr = rdg.register_aliased_image(
            dummy_img(13, 1),
            vk::ImageLayout::UNDEFINED,
            RdgAliasRegion {
                heap_id: 0,
                byte_start: 0,
                byte_end: 16_000_000,
            },
        );

        // Pass 0 (Graphics): Material writes `gbuf`
        rdg.add_pass(
            "Material",
            vec![(gbuf, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        // Pass 1 (Graphics): Shadow writes `smap` (independent of GTAO!)
        rdg.add_pass(
            "Shadow",
            vec![(smap, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        // Pass 2 (AsyncCompute): GTAO reads `gbuf`, writes `gtao` -> hoisted to overlap Shadow!
        rdg.add_pass_full(
            "AsyncGtao",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(gbuf, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(gtao, RdgUsage::ComputeStorageWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        // Pass 3 (Graphics): Lighting joins `smap` + `gtao` + `gbuf` (last use of `gbuf`!)
        let lit = rdg.register_image(dummy_img(14, 1), vk::ImageLayout::UNDEFINED);
        rdg.add_pass(
            "Lighting",
            vec![
                (gbuf, RdgUsage::ShaderSampledRead),
                (smap, RdgUsage::ShaderSampledRead),
                (gtao, RdgUsage::ShaderSampledRead),
                (lit, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        // Pass 4 (Graphics): Effects aliases `hdr` over dead `gbuf` heap!
        rdg.add_pass(
            "Effects",
            vec![
                (lit, RdgUsage::ShaderSampledRead),
                (hdr, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.mark_external_output(hdr);

        let (pkt, rep) = rdg.compile(1, vec![]);
        assert_eq!(rep.async_compute_passes, 1);
        assert_eq!(
            rep.submit_batches, 4,
            "Fork Gfx + AsyncCompute + Overlap Shadow Gfx + Join Gfx"
        );
        assert_eq!(pkt.batches[1].queue, RhiQueueKind::AsyncCompute);
        assert_eq!(pkt.batches[1].wait_batches[0].0, 0);
        assert_eq!(pkt.batches[3].wait_batches[0].0, 1);
        assert_eq!(
            rep.generated_aliasing_barriers, 1,
            "expected automatic MemoryBarrier2 aliasing handoff from gbuf -> hdr"
        );
    }

    #[test]
    fn merged_gpu_scope_preserves_all_executed_names() {
        let mut rdg = RdgBuilder::new();
        for (name, pinned) in [("first", true), ("unused", false), ("second", true)] {
            rdg.add_pass(
                name,
                vec![],
                RdgPassKind::GraphicsSecondary {
                    rendering: DynamicRenderingPassDesc {
                        render_area: vk::Rect2D::default(),
                        color_attachments: Vec::new(),
                        depth_attachment: None,
                    },
                    secondary_cmds: Vec::new(),
                },
                pinned,
            );
        }
        let (packet, report) = rdg.compile(1, vec![]);
        assert_eq!(report.merged_render_passes, 1);
        assert!(matches!(
            &packet.batches[0].passes[..],
            [CompiledPassSubmit::GraphicsSecondary { name, .. }] if name == "first + second"
        ));
    }

    #[test]
    fn rdg_split_barriers_and_renderpass_merging() {
        let mut rdg = RdgBuilder::new();
        let a = rdg.register_image(dummy_img(30, 1), vk::ImageLayout::UNDEFINED);
        let b = rdg.register_image(dummy_img(31, 1), vk::ImageLayout::UNDEFINED);
        let out = rdg.register_image(dummy_img(32, 1), vk::ImageLayout::UNDEFINED);

        // Pass 0 writes `a`, Pass 1 does independent work on `b`, Pass 2 reads `a` -> Split Barrier!
        rdg.add_pass(
            "p0",
            vec![(a, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.add_pass(
            "p1_independent",
            vec![(b, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.add_pass(
            "p2_consumer",
            vec![
                (a, RdgUsage::ShaderSampledRead),
                (b, RdgUsage::ShaderSampledRead),
                (out, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [1, 1, 1],
            },
            false,
        );
        rdg.mark_external_output(out);

        let (_pkt, rep) = rdg.compile(1, vec![]);
        assert_eq!(
            rep.split_barrier_events, 1,
            "a's P0->P2 RAW barrier should split across P1!"
        );
    }
}
