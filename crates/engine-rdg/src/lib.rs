//! Backend-agnostic Render Dependency Graph (RDG) compiler.
//!
//! Systems declare per-subresource image accesses `(mip, array_layer, aspect)` and
//! byte-range buffer accesses `(offset, size)`. The compiled plan owns dead-pass culling
//! (including overwrite truncation & deferred Execute callbacks), multi-wave monotonic
//! Fork/Join scheduling across `Graphics` / `AsyncCompute` / `Transfer`, transient
//! image & buffer aliasing barriers, RenderPass merging with Prologue barrier hoisting,
//! and optional `ClobberResources` debug poisoning — with zero dependency on `engine-rhi-vulkan`.

mod batches;
mod capture;
mod lower;
mod plan;
pub mod transient;
mod validation;

pub use capture::{QueueBatch, RenderGraphCapture};
use engine_core::system_graph::GraphSnapshot;
use engine_rhi::{
    AccelerationKernel, AccessFlags, BarrierPlan, BufferBarrierDesc, BufferHandle,
    CommandBufferHandle, CompiledPassSubmit, DeviceSize, DynamicRenderingPassDesc, Extent3D,
    Format, ImageAspect, ImageBarrierDesc, ImageHandle, ImageLayout, ImageViewHandle, LoadOp,
    MAX_SPLIT_BARRIER_EVENTS, MemoryBarrierDesc, PipelineHandle, PushConstants,
    REMAINING_ARRAY_LAYERS, REMAINING_MIP_LEVELS, ResourceAuditFrame, ResourceSiteDesc,
    RhiFramePacket, RhiQueueKind, RhiSubmitBatch, StageFlags, StagingCopyCmd, WHOLE_SIZE,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
pub use transient::{RdgGanttBar, TransientInterval};

/// Physical backing info registered into RDG for an imported/transient image resource.
#[derive(Clone, Copy, Debug)]
pub struct RenderImageResource {
    pub image: ImageHandle,
    pub view: ImageViewHandle,
    pub format: Format,
    pub aspect: ImageAspect,
    pub extent: Extent3D,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub sampled_slot: u32,
    pub storage_slot: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgImageId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgBufferId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RdgQueue {
    Graphics,
    AsyncCompute,
    Transfer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdgUsage {
    ColorAttachmentWrite,
    DepthAttachmentWrite,
    DepthAttachmentReadOnly,
    ShaderSampledRead,
    ComputeStorageWrite,
    ComputeStorageReadWrite,
    /// Disjoint-pixel compute image writes (e.g. material shading bins) that synchronize
    /// with non-overlap writers/readers before & after, while allowing consecutive
    /// `ComputeStorageOverlap` dispatches to overlap concurrently on GPU SMs with ZERO WAW flush.
    ComputeStorageOverlap,
    /// Providers can clear or copy the output before compute evaluation.
    ExternalWrite,
    TransferSrc,
    TransferDst,
}

impl RdgUsage {
    /// Queue-aware synchronization state: strips graphics-only stages (`FRAGMENT_SHADER`, etc.)
    /// when executing on a dedicated `AsyncCompute` or `Transfer` queue.
    pub fn vk_state_for_queue(self, queue: RhiQueueKind) -> (ImageLayout, StageFlags, AccessFlags) {
        let is_async = queue == RhiQueueKind::AsyncCompute;
        let is_transfer = queue == RhiQueueKind::Transfer;
        match self {
            Self::ColorAttachmentWrite => (
                ImageLayout::ColorAttachmentOptimal,
                StageFlags::COLOR_ATTACHMENT_OUTPUT,
                AccessFlags::COLOR_ATTACHMENT_WRITE | AccessFlags::COLOR_ATTACHMENT_READ,
            ),
            Self::DepthAttachmentWrite => (
                ImageLayout::DepthAttachmentOptimal,
                StageFlags::EARLY_FRAGMENT_TESTS | StageFlags::LATE_FRAGMENT_TESTS,
                AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
            ),
            Self::DepthAttachmentReadOnly => (
                ImageLayout::DepthReadOnlyOptimal,
                if is_async {
                    StageFlags::COMPUTE_SHADER
                } else {
                    StageFlags::FRAGMENT_SHADER | StageFlags::COMPUTE_SHADER
                },
                AccessFlags::SHADER_SAMPLED_READ,
            ),
            Self::ShaderSampledRead => (
                ImageLayout::ShaderReadOnlyOptimal,
                if is_async {
                    StageFlags::COMPUTE_SHADER
                } else {
                    StageFlags::VERTEX_SHADER
                        | StageFlags::FRAGMENT_SHADER
                        | StageFlags::COMPUTE_SHADER
                },
                AccessFlags::SHADER_SAMPLED_READ,
            ),
            Self::ComputeStorageWrite | Self::ComputeStorageOverlap => (
                ImageLayout::General,
                StageFlags::COMPUTE_SHADER,
                AccessFlags::SHADER_STORAGE_WRITE,
            ),
            Self::ComputeStorageReadWrite => (
                ImageLayout::General,
                StageFlags::COMPUTE_SHADER,
                AccessFlags::SHADER_STORAGE_READ | AccessFlags::SHADER_STORAGE_WRITE,
            ),
            Self::ExternalWrite => (
                ImageLayout::General,
                StageFlags::COMPUTE_SHADER | StageFlags::ALL_TRANSFER,
                AccessFlags::SHADER_STORAGE_WRITE | AccessFlags::TRANSFER_WRITE,
            ),
            Self::TransferSrc => (
                ImageLayout::TransferSrcOptimal,
                if is_transfer {
                    StageFlags::COPY
                } else {
                    StageFlags::TRANSFER
                },
                AccessFlags::TRANSFER_READ,
            ),
            Self::TransferDst => (
                ImageLayout::TransferDstOptimal,
                if is_transfer {
                    StageFlags::COPY
                } else {
                    StageFlags::TRANSFER
                },
                AccessFlags::TRANSFER_WRITE,
            ),
        }
    }

    #[inline]
    pub fn is_write(self) -> bool {
        matches!(
            self,
            Self::ColorAttachmentWrite
                | Self::DepthAttachmentWrite
                | Self::ComputeStorageWrite
                | Self::ComputeStorageReadWrite
                | Self::ComputeStorageOverlap
                | Self::ExternalWrite
                | Self::TransferDst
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
    /// UE `BeginUAVOverlap`: commutative atomic / disjoint-slice compute writes that
    /// synchronize with non-overlap writers/readers before & after, while allowing consecutive
    /// `ComputeAtomicOverlap` dispatches to overlap concurrently on GPU SMs with ZERO WAW flush.
    ComputeAtomicOverlap,
    GraphicsStorageRead,
    GraphicsStorageReadWrite,
    /// Commutative fragment-stage atomic writes (e.g. 64-bit `InterlockedMax` visibility buffer)
    /// allowing adjacent compatible graphics passes to fuse into one dynamic render pass without WAW flush.
    GraphicsAtomicOverlap,
    AllShaderStorageRead,
    IndirectArgsRead,
    IndirectAndComputeRead,
    IndirectAndComputeReadWrite,
    IndirectAndGraphicsRead,
    TransferSrc,
    TransferDst,
}

impl RdgBufferUsage {
    pub fn vk_state_for_queue(self, queue: RhiQueueKind) -> (StageFlags, AccessFlags) {
        let is_async = queue == RhiQueueKind::AsyncCompute;
        let is_transfer = queue == RhiQueueKind::Transfer;
        let gfx_stages =
            StageFlags::VERTEX_SHADER | StageFlags::MESH_SHADER | StageFlags::FRAGMENT_SHADER;
        match self {
            Self::AccelerationInput => (
                StageFlags::ACCELERATION_STRUCTURE_BUILD,
                AccessFlags::SHADER_READ | AccessFlags::ACCELERATION_STRUCTURE_READ,
            ),
            Self::ComputeStorageRead => {
                (StageFlags::COMPUTE_SHADER, AccessFlags::SHADER_STORAGE_READ)
            }
            Self::ComputeStorageWrite => (
                StageFlags::COMPUTE_SHADER,
                AccessFlags::SHADER_STORAGE_WRITE,
            ),
            Self::ComputeStorageReadWrite | Self::ComputeAtomicOverlap => (
                StageFlags::COMPUTE_SHADER,
                AccessFlags::SHADER_STORAGE_READ | AccessFlags::SHADER_STORAGE_WRITE,
            ),
            Self::GraphicsStorageRead => (
                if is_async {
                    StageFlags::COMPUTE_SHADER
                } else {
                    gfx_stages
                },
                AccessFlags::SHADER_STORAGE_READ,
            ),
            Self::GraphicsStorageReadWrite | Self::GraphicsAtomicOverlap => (
                if is_async {
                    StageFlags::COMPUTE_SHADER
                } else {
                    StageFlags::FRAGMENT_SHADER
                },
                AccessFlags::SHADER_STORAGE_READ | AccessFlags::SHADER_STORAGE_WRITE,
            ),
            Self::AllShaderStorageRead => (
                if is_async {
                    StageFlags::COMPUTE_SHADER
                } else {
                    StageFlags::COMPUTE_SHADER | gfx_stages
                },
                AccessFlags::SHADER_STORAGE_READ,
            ),
            Self::IndirectArgsRead => (
                StageFlags::DRAW_INDIRECT,
                AccessFlags::INDIRECT_COMMAND_READ,
            ),
            Self::IndirectAndComputeRead => (
                StageFlags::DRAW_INDIRECT | StageFlags::COMPUTE_SHADER,
                AccessFlags::INDIRECT_COMMAND_READ | AccessFlags::SHADER_STORAGE_READ,
            ),
            Self::IndirectAndComputeReadWrite => (
                StageFlags::DRAW_INDIRECT | StageFlags::COMPUTE_SHADER,
                AccessFlags::INDIRECT_COMMAND_READ
                    | AccessFlags::SHADER_STORAGE_READ
                    | AccessFlags::SHADER_STORAGE_WRITE,
            ),
            Self::IndirectAndGraphicsRead => (
                if is_async {
                    StageFlags::DRAW_INDIRECT | StageFlags::COMPUTE_SHADER
                } else {
                    StageFlags::DRAW_INDIRECT | gfx_stages
                },
                AccessFlags::INDIRECT_COMMAND_READ | AccessFlags::SHADER_STORAGE_READ,
            ),
            Self::TransferSrc => (
                if is_transfer {
                    StageFlags::COPY
                } else {
                    StageFlags::TRANSFER
                },
                AccessFlags::TRANSFER_READ,
            ),
            Self::TransferDst => (
                if is_transfer {
                    StageFlags::COPY
                } else {
                    StageFlags::TRANSFER
                },
                AccessFlags::TRANSFER_WRITE,
            ),
        }
    }

    #[inline]
    pub fn is_write(self) -> bool {
        matches!(
            self,
            Self::ComputeStorageWrite
                | Self::ComputeStorageReadWrite
                | Self::ComputeAtomicOverlap
                | Self::IndirectAndComputeReadWrite
                | Self::GraphicsStorageReadWrite
                | Self::GraphicsAtomicOverlap
                | Self::TransferDst
        )
    }
}

/// Full subresource-aware image access descriptor: `(mip_range, layer_range, aspect, overwrite)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdgImageAccess {
    pub id: RdgImageId,
    pub usage: RdgUsage,
    pub base_mip: u32,
    /// `0` means all mip levels of the image.
    pub mip_count: u32,
    pub base_layer: u32,
    /// `0` means all array layers of the image.
    pub layer_count: u32,
    /// Optional explicit aspect override (e.g. `ImageAspect::DEPTH` vs `STENCIL`).
    pub aspect: Option<ImageAspect>,
    /// True when this write completely overwrites the addressed subresource without depending
    /// on prior contents (enables overwrite-truncating Dead-Pass Culling!).
    pub full_overwrite: bool,
}

impl RdgImageAccess {
    #[inline]
    pub fn all(id: RdgImageId, usage: RdgUsage) -> Self {
        Self {
            id,
            usage,
            base_mip: 0,
            mip_count: 0,
            base_layer: 0,
            layer_count: 0,
            aspect: None,
            full_overwrite: false,
        }
    }

    #[inline]
    pub fn mip(id: RdgImageId, mip_level: u32, usage: RdgUsage) -> Self {
        Self {
            id,
            usage,
            base_mip: mip_level,
            mip_count: 1,
            base_layer: 0,
            layer_count: 0,
            aspect: None,
            full_overwrite: false,
        }
    }

    #[inline]
    pub fn layer(id: RdgImageId, base_layer: u32, layer_count: u32, usage: RdgUsage) -> Self {
        Self {
            id,
            usage,
            base_mip: 0,
            mip_count: 0,
            base_layer,
            layer_count,
            aspect: None,
            full_overwrite: false,
        }
    }

    #[inline]
    pub fn subresource(
        id: RdgImageId,
        usage: RdgUsage,
        base_mip: u32,
        mip_count: u32,
        base_layer: u32,
        layer_count: u32,
    ) -> Self {
        Self {
            id,
            usage,
            base_mip,
            mip_count,
            base_layer,
            layer_count,
            aspect: None,
            full_overwrite: false,
        }
    }

    #[inline]
    pub const fn with_aspect(mut self, aspect: ImageAspect) -> Self {
        self.aspect = Some(aspect);
        self
    }

    #[inline]
    pub const fn with_overwrite(mut self, overwrite: bool) -> Self {
        self.full_overwrite = overwrite;
        self
    }

    #[inline]
    pub(crate) fn resolved_mip_range(self, total_mips: u32) -> (u32, u32) {
        let mips = total_mips.max(1);
        if self.mip_count == 0 {
            (0, mips)
        } else {
            (self.base_mip, self.base_mip + self.mip_count)
        }
    }

    #[inline]
    pub(crate) fn resolved_layer_range(self, total_layers: u32) -> (u32, u32) {
        let layers = total_layers.max(1);
        if self.layer_count == 0 {
            (0, layers)
        } else {
            (self.base_layer, self.base_layer + self.layer_count)
        }
    }
}

impl From<(RdgImageId, RdgUsage)> for RdgImageAccess {
    #[inline]
    fn from((id, usage): (RdgImageId, RdgUsage)) -> Self {
        Self::all(id, usage)
    }
}

/// Byte-range-aware buffer access descriptor for fine-grained sub-allocation hazard tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdgBufferRange {
    pub id: RdgBufferId,
    pub usage: RdgBufferUsage,
    pub offset: DeviceSize,
    /// `WHOLE_SIZE` covers the entire buffer from `offset` to end.
    pub size: DeviceSize,
    /// True when this write completely overwrites the addressed range without reading prior bytes.
    pub full_overwrite: bool,
}

impl RdgBufferRange {
    #[inline]
    pub const fn whole(id: RdgBufferId, usage: RdgBufferUsage) -> Self {
        Self {
            id,
            usage,
            offset: 0,
            size: WHOLE_SIZE,
            full_overwrite: false,
        }
    }

    #[inline]
    pub const fn range(
        id: RdgBufferId,
        usage: RdgBufferUsage,
        offset: DeviceSize,
        size: DeviceSize,
    ) -> Self {
        Self {
            id,
            usage,
            offset,
            size,
            full_overwrite: false,
        }
    }

    #[inline]
    pub const fn with_overwrite(mut self, overwrite: bool) -> Self {
        self.full_overwrite = overwrite;
        self
    }

    #[inline]
    pub const fn is_whole(self) -> bool {
        self.offset == 0 && self.size == WHOLE_SIZE
    }

    /// True iff two byte ranges on the same buffer can overlap in memory.
    #[inline]
    pub const fn overlaps(self, other: Self) -> bool {
        if self.size == 0 || other.size == 0 {
            return false;
        }
        let a_end = if self.size == WHOLE_SIZE {
            u64::MAX
        } else {
            self.offset.saturating_add(self.size)
        };
        let b_end = if other.size == WHOLE_SIZE {
            u64::MAX
        } else {
            other.offset.saturating_add(other.size)
        };
        self.offset < b_end && other.offset < a_end
    }
}

impl From<(RdgBufferId, RdgBufferUsage)> for RdgBufferRange {
    #[inline]
    fn from((id, usage): (RdgBufferId, RdgBufferUsage)) -> Self {
        Self::whole(id, usage)
    }
}

/// Physical transient memory heap byte region for `VK_IMAGE_CREATE_ALIAS_BIT` / aliased buffer validation & handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdgAliasRegion {
    pub heap_id: u32,
    pub byte_start: u64,
    pub byte_end: u64,
}

impl RdgAliasRegion {
    #[inline]
    pub const fn overlaps(self, other: Self) -> bool {
        self.heap_id == other.heap_id
            && self.byte_start < other.byte_end
            && other.byte_start < self.byte_end
    }
}

/// Runtime debug and feature gates for the RDG compiler (mirrors UE `r.RDG.*` CVars).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdgDebugConfig {
    /// Poison transient/aliased images (`NaN`/1000) and buffers (`0x7FC0_0000`) on first write / handoff.
    pub clobber_resources: bool,
    /// Stretch every transient lifetime to the full frame (disables physical aliasing for bug bisection).
    pub extend_lifetimes: bool,
    /// Allow `AsyncCompute` multi-wave scheduling when the device exposes a dedicated compute queue.
    pub enable_async_compute: bool,
    /// Allow compute-queue inline `RayQuery` (`reads_tlas = true`) passes on `AsyncCompute`.
    pub enable_compute_ray_query: bool,
    /// Allow in-graph `RdgQueue::Transfer` DMA batches on the dedicated transfer queue.
    pub enable_transfer_queue: bool,
    /// Merge consecutive compatible `GraphicsSecondary` passes (with Prologue barrier hoisting).
    pub enable_render_pass_merge: bool,
    /// Promote long-span heavy image RAW transitions into GPU-only `VkEvent` split barriers.
    pub enable_split_barriers: bool,
    /// Record self-contained Graphics compute slices concurrently across worker threads.
    pub enable_parallel_record: bool,
}

impl Default for RdgDebugConfig {
    fn default() -> Self {
        Self {
            clobber_resources: false,
            extend_lifetimes: false,
            enable_async_compute: true,
            enable_compute_ray_query: true,
            enable_transfer_queue: true,
            enable_render_pass_merge: true,
            enable_split_barriers: true,
            enable_parallel_record: true,
        }
    }
}

/// Work dimensions are independent of acceleration-structure access. The graph
/// derives indirect reads and queue waits from this same command operand.
#[derive(Clone, Copy, Debug)]
pub enum DispatchSize {
    Groups([u32; 3]),
    Indirect {
        args_buffer: RdgBufferId,
        args_offset: DeviceSize,
    },
}

impl DispatchSize {
    /// Work queue with indirect dispatch command at byte zero.
    pub const fn indirect(args_buffer: RdgBufferId) -> Self {
        Self::Indirect {
            args_buffer,
            args_offset: 0,
        }
    }

    pub fn command(
        self,
        pipeline: PipelineHandle,
        push: &impl bytemuck::Pod,
        reads_tlas: bool,
    ) -> GpuCommand {
        GpuCommand::Dispatch {
            pipeline,
            push_constants: PushConstants::from_pod(push),
            size: self,
            reads_tlas,
        }
    }
}

impl GpuCommand {
    pub fn compute(pipeline: PipelineHandle, push: &impl bytemuck::Pod, groups: [u32; 3]) -> Self {
        DispatchSize::Groups(groups).command(pipeline, push, false)
    }

    pub fn acceleration(build: impl AccelerationKernel + 'static) -> Self {
        Self::Acceleration(Box::new(build))
    }

    pub fn deferred(build: impl FnOnce() -> GpuCommand + Send + 'static) -> Self {
        Self::Deferred(Box::new(build))
    }
}

pub enum GpuCommand {
    /// Opaque vendor work, always on a graphics primary. Inputs and outputs
    /// participate in normal scheduling, layout transitions, and validation.
    External(engine_rhi::ExternalDispatch),
    Acceleration(Box<dyn AccelerationKernel>),
    GraphicsSecondary {
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<CommandBufferHandle>,
    },
    Dispatch {
        pipeline: PipelineHandle,
        push_constants: PushConstants,
        size: DispatchSize,
        /// Inline queries depend on the TLAS build; runs on AsyncCompute when supported.
        reads_tlas: bool,
    },
    /// Setup/Execute separation: closure is evaluated ONLY if this pass survives Dead-Pass Culling!
    Deferred(Box<dyn FnOnce() -> GpuCommand + Send>),
    CopyImageToBuffer {
        src_image: RdgImageId,
        dst_buffer: RdgBufferId,
    },
    FillBuffer {
        buffer: RdgBufferId,
        offset: DeviceSize,
        size: DeviceSize,
        value: u32,
    },
    CopyBuffer {
        src: RdgBufferId,
        src_offset: DeviceSize,
        dst: RdgBufferId,
        dst_offset: DeviceSize,
        size: DeviceSize,
    },
}

struct GpuSystem {
    group: &'static str,
    name: &'static str,
    image_accesses: std::ops::Range<u32>,
    buffer_accesses: std::ops::Range<u32>,
    kind: GpuCommand,
    queue: RdgQueue,
    pinned: bool,
}

impl GpuSystem {
    #[inline]
    pub(crate) fn image_slice<'a>(&self, arena: &'a [RdgImageAccess]) -> &'a [RdgImageAccess] {
        &arena[self.image_accesses.start as usize..self.image_accesses.end as usize]
    }

    #[inline]
    pub(crate) fn buffer_slice<'a>(&self, arena: &'a [RdgBufferRange]) -> &'a [RdgBufferRange] {
        &arena[self.buffer_accesses.start as usize..self.buffer_accesses.end as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubresourceTrack {
    layout: ImageLayout,
    stage: StageFlags,
    access: AccessFlags,
    visible_stages: StageFlags,
    visible_accesses: AccessFlags,
    ever_written: bool,
    last_was_write: bool,
    last_was_overlap: bool,
    last_pass_in_batch: Option<usize>,
    last_batch_idx: Option<usize>,
    last_queue: RhiQueueKind,
}

struct ImageStateTrack {
    res: RenderImageResource,
    /// Slice into `GpuSystemGraph::image_subresources`, indexed as `start + layer * mips + mip`.
    subresources: std::ops::Range<u32>,
    alias: Option<RdgAliasRegion>,
    label: Option<&'static str>,
}

impl ImageStateTrack {
    #[inline]
    fn mip_count(&self) -> usize {
        self.res.mip_levels.max(1) as usize
    }

    #[inline]
    fn layer_count(&self) -> usize {
        self.res.array_layers.max(1) as usize
    }

    #[inline]
    fn sub_index(&self, layer: u32, mip: u32) -> usize {
        self.subresources.start as usize + (layer as usize) * self.mip_count() + (mip as usize)
    }

    #[inline]
    fn sub_slice<'a>(&self, arena: &'a [SubresourceTrack]) -> &'a [SubresourceTrack] {
        &arena[self.subresources.start as usize..self.subresources.end as usize]
    }

    #[inline]
    fn sub_slice_mut<'a>(&self, arena: &'a mut [SubresourceTrack]) -> &'a mut [SubresourceTrack] {
        &mut arena[self.subresources.start as usize..self.subresources.end as usize]
    }
}

#[derive(Clone, Copy, Debug)]
struct BufferSubrangeTrack {
    offset: DeviceSize,
    size: DeviceSize,
    stage: StageFlags,
    access: AccessFlags,
    visible_stages: StageFlags,
    visible_accesses: AccessFlags,
    ever_written: bool,
    last_was_write: bool,
    last_was_atomic_overlap: bool,
    last_pass_in_batch: Option<usize>,
    last_batch_idx: Option<usize>,
    last_queue: RhiQueueKind,
}

struct BufferStateTrack {
    handle: BufferHandle,
    alias: Option<RdgAliasRegion>,
    label: Option<&'static str>,
    /// Whole-buffer state (fast path when no partial subranges are used).
    whole: BufferSubrangeTrack,
    /// Disjoint subrange states populated on demand when partial byte ranges are declared.
    subranges: Vec<BufferSubrangeTrack>,
}

/// Exact Pass-level resource lifetimes observed after compiling a frame's RDG.
/// Fed back into `TransientTargetPool` and `TransientBufferPool` for Pass-granularity aliasing!
#[derive(Clone, Debug, Default)]
pub struct ObservedPassLifetimes {
    pub image_intervals: HashMap<&'static str, TransientInterval>,
    pub buffer_intervals: HashMap<&'static str, TransientInterval>,
}

#[derive(Clone, Debug, Default)]
pub struct RdgCompileReport {
    pub graph: Option<Arc<RenderGraphCapture>>,
    pub total_declared_passes: usize,
    pub executed_passes: usize,
    pub culled_dead_passes: usize,
    pub deferred_passes_skipped: usize,
    pub generated_barriers: usize,
    pub generated_image_barriers: usize,
    pub generated_buffer_barriers: usize,
    pub generated_aliasing_barriers: usize,
    pub merged_read_barriers_saved: usize,
    pub split_barrier_events: usize,
    pub merged_render_passes: usize,
    pub merged_render_passes_hoisted: usize,
    pub async_compute_passes: usize,
    pub transfer_passes: usize,
    pub cross_queue_forks: usize,
    pub cross_queue_joins: usize,
    pub submit_batches: usize,
    pub parallel_recorded_passes: usize,
    pub parallel_secondary_cmds: usize,
    pub clobber_passes_injected: usize,
    pub transient_heap_saved_bytes: u64,
    pub transient_image_physical_bytes: u64,
    pub transient_image_saved_bytes: u64,
    pub transient_buffer_physical_bytes: u64,
    pub transient_buffer_saved_bytes: u64,
    pub placed_cache_hits: u32,
    pub placed_cache_misses: u32,
    pub gantt: Vec<RdgGanttBar>,
    pub observed_lifetimes: ObservedPassLifetimes,
}

pub struct GpuSystemGraph {
    resources: Option<Box<dyn ResourceAuditFrame>>,
    group: &'static str,
    group_ordinals: HashMap<&'static str, usize>,
    capture: Option<capture::Capture>,
    images: Vec<ImageStateTrack>,
    image_lookup: HashMap<ImageHandle, RdgImageId>,
    /// Linear subresource-state arena shared by all registered images (zero per-image Vec allocs).
    image_subresources: Vec<SubresourceTrack>,
    buffers: Vec<BufferStateTrack>,
    buffer_lookup: HashMap<BufferHandle, RdgBufferId>,
    passes: Vec<GpuSystem>,
    /// Linear per-pass image access arena (zero per-pass Vec allocs).
    pass_images: Vec<RdgImageAccess>,
    /// Linear per-pass buffer access arena (zero per-pass Vec allocs).
    pass_buffers: Vec<RdgBufferRange>,
    external_outputs: HashSet<RdgImageId>,
    external_final_usages: Vec<(RdgImageId, RdgUsage)>,
    external_buffer_outputs: HashSet<RdgBufferId>,
    debug: RdgDebugConfig,
    transient_image_physical_bytes: u64,
    transient_image_saved_bytes: u64,
    transient_buffer_physical_bytes: u64,
    transient_buffer_saved_bytes: u64,
    placed_cache_hits: u32,
    placed_cache_misses: u32,
    gantt_bars: Vec<RdgGanttBar>,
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
            group_ordinals: HashMap::new(),
            capture: None,
            images: Vec::new(),
            image_lookup: HashMap::new(),
            image_subresources: Vec::new(),
            buffers: Vec::new(),
            buffer_lookup: HashMap::new(),
            passes: Vec::new(),
            pass_images: Vec::new(),
            pass_buffers: Vec::new(),
            external_outputs: HashSet::new(),
            external_final_usages: Vec::new(),
            external_buffer_outputs: HashSet::new(),
            debug: RdgDebugConfig {
                enable_async_compute: false,
                ..RdgDebugConfig::default()
            },
            transient_image_physical_bytes: 0,
            transient_image_saved_bytes: 0,
            transient_buffer_physical_bytes: 0,
            transient_buffer_saved_bytes: 0,
            placed_cache_hits: 0,
            placed_cache_misses: 0,
            gantt_bars: Vec::new(),
        }
    }

    /// Clear all per-frame passes, resources, and linear arenas while retaining backing heap
    /// capacities so the render thread reuses a single `GpuSystemGraph` across frames with
    /// zero per-pass/per-image heap allocations.
    pub fn reset(&mut self) {
        self.resources = None;
        self.group = "Unassigned";
        self.group_ordinals.clear();
        self.capture = None;
        self.images.clear();
        self.image_lookup.clear();
        self.image_subresources.clear();
        self.buffers.clear();
        self.buffer_lookup.clear();
        self.passes.clear();
        self.pass_images.clear();
        self.pass_buffers.clear();
        self.external_outputs.clear();
        self.external_final_usages.clear();
        self.external_buffer_outputs.clear();
        self.transient_image_physical_bytes = 0;
        self.transient_image_saved_bytes = 0;
        self.transient_buffer_physical_bytes = 0;
        self.transient_buffer_saved_bytes = 0;
        self.placed_cache_hits = 0;
        self.placed_cache_misses = 0;
        self.gantt_bars.clear();
    }

    /// Record the owner of the following commands without allocating per-system strings.
    pub fn set_group(&mut self, name: &'static str) {
        self.group = name;
    }

    /// Supply the stable logical system order from `RenderSystemGraph::plan` so observed
    /// transient resource lifetimes stay invariant to variable-length prefix passes (e.g. RayScene).
    pub fn set_group_order(&mut self, order: impl IntoIterator<Item = &'static str>) {
        self.group_ordinals.clear();
        for (idx, name) in order.into_iter().enumerate() {
            self.group_ordinals.insert(name, idx);
        }
    }

    pub fn capture(&mut self, graph: GraphSnapshot) {
        self.capture = Some(capture::Capture::new(graph));
    }

    pub fn set_debug_config(&mut self, debug: RdgDebugConfig) {
        self.debug = debug;
    }

    pub fn debug_config(&self) -> RdgDebugConfig {
        self.debug
    }

    pub fn set_async_compute_enabled(&mut self, enabled: bool) {
        self.debug.enable_async_compute = enabled;
    }

    pub fn set_compute_ray_query_enabled(&mut self, enabled: bool) {
        self.debug.enable_compute_ray_query = enabled;
    }

    pub fn set_transfer_queue_enabled(&mut self, enabled: bool) {
        self.debug.enable_transfer_queue = enabled;
    }

    pub fn set_split_barriers_enabled(&mut self, enabled: bool) {
        self.debug.enable_split_barriers = enabled;
    }

    pub fn set_render_pass_merge_enabled(&mut self, enabled: bool) {
        self.debug.enable_render_pass_merge = enabled;
    }

    pub fn set_clobber_resources(&mut self, enabled: bool) {
        self.debug.clobber_resources = enabled;
    }

    pub fn set_transient_saved_bytes(&mut self, saved_bytes: u64) {
        self.transient_image_saved_bytes = saved_bytes;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_transient_telemetry(
        &mut self,
        img_physical: u64,
        img_saved: u64,
        buf_physical: u64,
        buf_saved: u64,
        cache_hits: u32,
        cache_misses: u32,
        gantt: Vec<RdgGanttBar>,
    ) {
        self.transient_image_physical_bytes = img_physical;
        self.transient_image_saved_bytes = img_saved;
        self.transient_buffer_physical_bytes = buf_physical;
        self.transient_buffer_saved_bytes = buf_saved;
        self.placed_cache_hits = cache_hits;
        self.placed_cache_misses = cache_misses;
        self.gantt_bars = gantt;
    }

    pub fn register_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register (or look up existing) persistent `ImageHandle` as a deduplicated RDG resource
    /// so multiple passes (e.g. RVT tile baking + vertex/fragment sampling) share one `RdgImageId`
    /// and automatic Sync2 layout/memory barriers.
    pub fn track_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        if let Some(&id) = self.image_lookup.get(&res.image) {
            return id;
        }
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register a transient image backed by a shared `TransientMemoryHeap`.
    /// The RDG compiler validates zero byte-range lifetime overlap and inserts exact aliasing barriers.
    pub fn register_aliased_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
        alias: RdgAliasRegion,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, Some(alias))
    }

    fn register_image_with_alias(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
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
        let layers = res.array_layers.max(1) as usize;
        let init_sub = SubresourceTrack {
            layout: initial_layout,
            stage: StageFlags::TOP_OF_PIPE,
            access: AccessFlags::NONE,
            visible_stages: StageFlags::NONE,
            visible_accesses: AccessFlags::NONE,
            ever_written: false,
            last_was_write: false,
            last_was_overlap: false,
            last_pass_in_batch: None,
            last_batch_idx: None,
            last_queue: RhiQueueKind::Graphics,
        };
        let sub_start = self.image_subresources.len() as u32;
        self.image_subresources
            .resize(self.image_subresources.len() + mips * layers, init_sub);
        let sub_end = self.image_subresources.len() as u32;
        self.images.push(ImageStateTrack {
            res: RenderImageResource {
                mip_levels: res.mip_levels.max(1),
                array_layers: res.array_layers.max(1),
                ..res
            },
            subresources: sub_start..sub_end,
            alias,
            label: None,
        });
        self.image_lookup.insert(res.image, id);
        id
    }

    fn default_buffer_subrange() -> BufferSubrangeTrack {
        BufferSubrangeTrack {
            offset: 0,
            size: WHOLE_SIZE,
            stage: StageFlags::TOP_OF_PIPE,
            access: AccessFlags::NONE,
            visible_stages: StageFlags::NONE,
            visible_accesses: AccessFlags::NONE,
            ever_written: false,
            last_was_write: false,
            last_was_atomic_overlap: false,
            last_pass_in_batch: None,
            last_batch_idx: None,
            last_queue: RhiQueueKind::Graphics,
        }
    }

    /// Register (or look up existing) `BufferHandle` as a first-class RDG resource for automatic
    /// buffer barriers, Dead-Pass Culling, and multi-queue dependency tracking.
    pub fn track_buffer(&mut self, handle: BufferHandle) -> RdgBufferId {
        self.track_buffer_with_alias(handle, None, None)
    }

    /// Register a transient buffer backed by a shared linear `TransientMemoryHeap`.
    /// Validates zero lifetime overlap and inserts exact aliasing barriers on physical handoff.
    pub fn register_aliased_buffer(
        &mut self,
        handle: BufferHandle,
        alias: RdgAliasRegion,
        label: &'static str,
    ) -> RdgBufferId {
        self.track_buffer_with_alias(handle, Some(alias), Some(label))
    }

    fn track_buffer_with_alias(
        &mut self,
        handle: BufferHandle,
        alias: Option<RdgAliasRegion>,
        label: Option<&'static str>,
    ) -> RdgBufferId {
        if let Some(&id) = self.buffer_lookup.get(&handle) {
            let b = &mut self.buffers[id.0 as usize];
            if b.alias.is_none() && alias.is_some() {
                b.alias = alias;
            }
            if b.label.is_none() && label.is_some() {
                b.label = label;
            }
            return id;
        }
        if let Some(frame) = &mut self.resources {
            frame.import_buffer(handle, alias.map(|a| (a.heap_id, a.byte_start..a.byte_end)));
        }
        let id = RdgBufferId(self.buffers.len() as u32);
        self.buffers.push(BufferStateTrack {
            handle,
            alias,
            label,
            whole: Self::default_buffer_subrange(),
            subranges: Vec::new(),
        });
        self.buffer_lookup.insert(handle, id);
        if let Some(lbl) = label {
            self.name_buffer(handle, lbl);
        }
        id
    }

    /// Import a persistent buffer whose last use was compute on Graphics.
    /// The next frame can start before the previous GPU dispatch has retired.
    pub fn import_graphics_compute(&mut self, handle: BufferHandle, indirect: bool) -> RdgBufferId {
        let id = self.track_buffer(handle);
        let b = &mut self.buffers[id.0 as usize].whole;
        b.stage = StageFlags::COMPUTE_SHADER;
        b.access = AccessFlags::SHADER_STORAGE_WRITE;
        if indirect {
            b.stage |= StageFlags::DRAW_INDIRECT;
            b.access |= AccessFlags::INDIRECT_COMMAND_READ;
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
    pub fn writes_image(&self, id: RdgImageId) -> bool {
        self.passes.iter().rev().any(|system| {
            system
                .image_slice(&self.pass_images)
                .iter()
                .any(|a| a.id == id && a.usage.is_write())
        })
    }

    pub fn mark_external_output(&mut self, id: RdgImageId) {
        self.external_outputs.insert(id);
    }

    /// Mark an external image output AND declare its required final layout/usage at frame end.
    pub fn mark_external_output_with_usage(&mut self, id: RdgImageId, final_usage: RdgUsage) {
        self.external_outputs.insert(id);
        if let Some(entry) = self
            .external_final_usages
            .iter_mut()
            .find(|(existing, _)| *existing == id)
        {
            entry.1 = final_usage;
        } else {
            self.external_final_usages.push((id, final_usage));
        }
    }

    /// Mark a GPU buffer as a graph output so Dead-Pass Culling preserves its producer chain.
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
        self.fill_buffer_range(name, RdgQueue::Graphics, buffer, 0, WHOLE_SIZE, value);
    }

    pub fn fill_buffer_on_queue(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        buffer: RdgBufferId,
        value: u32,
    ) {
        self.fill_buffer_range(name, queue, buffer, 0, WHOLE_SIZE, value);
    }

    pub fn fill_buffer_range(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        buffer: RdgBufferId,
        offset: DeviceSize,
        size: DeviceSize,
        value: u32,
    ) {
        self.add_system_ranged(
            name,
            queue,
            Vec::new(),
            Vec::new(),
            GpuCommand::FillBuffer {
                buffer,
                offset,
                size,
                value,
            },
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
        self.copy_buffer_range(name, RdgQueue::Graphics, src, 0, dst, 0, size);
    }

    pub fn copy_buffer_on_queue(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        src: RdgBufferId,
        dst: RdgBufferId,
        size: u64,
    ) {
        self.copy_buffer_range(name, queue, src, 0, dst, 0, size);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_buffer_range(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        src: RdgBufferId,
        src_offset: DeviceSize,
        dst: RdgBufferId,
        dst_offset: DeviceSize,
        size: DeviceSize,
    ) {
        self.add_system_ranged(
            name,
            queue,
            Vec::new(),
            Vec::new(),
            GpuCommand::CopyBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            },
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

    /// Declare a Setup/Execute deferred pass whose command builder runs ONLY if it survives
    /// Dead-Pass Culling (zero wasted CPU prep or Secondary CB work on culled passes!).
    pub fn add_deferred_pass(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<RdgBufferRange>,
        pinned: bool,
        execute: impl FnOnce() -> GpuCommand + Send + 'static,
    ) {
        self.add_system_ranged(
            name,
            queue,
            image_accesses,
            buffer_accesses,
            GpuCommand::deferred(execute),
            pinned,
        );
    }

    /// Declare one schedulable GPU operation with whole-buffer accesses.
    pub fn add_system(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        let ranged = buffer_accesses
            .into_iter()
            .map(RdgBufferRange::from)
            .collect();
        self.add_system_ranged(name, queue, image_accesses, ranged, kind, pinned);
    }

    /// Declare one schedulable GPU operation with full subresource image accesses and
    /// byte-range buffer accesses.
    pub fn add_system_ranged(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<RdgBufferRange>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        use RdgBufferUsage::*;
        let img_start = self.pass_images.len() as u32;
        self.pass_images.extend(image_accesses);
        let buf_start = self.pass_buffers.len() as u32;
        self.pass_buffers.extend(buffer_accesses);
        match kind {
            GpuCommand::FillBuffer {
                buffer,
                offset,
                size,
                ..
            } => self.pass_buffers.push(
                RdgBufferRange::range(buffer, TransferDst, offset, size)
                    .with_overwrite(offset == 0 && size == WHOLE_SIZE),
            ),
            GpuCommand::CopyBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            } => {
                self.pass_buffers.extend([
                    RdgBufferRange::range(src, TransferSrc, src_offset, size),
                    RdgBufferRange::range(dst, TransferDst, dst_offset, size),
                ]);
            }
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            } => {
                self.pass_images
                    .push(RdgImageAccess::all(src_image, RdgUsage::TransferSrc));
                self.pass_buffers
                    .push(RdgBufferRange::whole(dst_buffer, TransferDst));
            }
            GpuCommand::Dispatch {
                size: DispatchSize::Indirect { args_buffer, .. },
                ..
            } => {
                if let Some(entry) = self.pass_buffers[buf_start as usize..]
                    .iter_mut()
                    .find(|r| r.id == args_buffer)
                {
                    entry.usage = match entry.usage {
                        ComputeStorageRead | AllShaderStorageRead => IndirectAndComputeRead,
                        ComputeStorageWrite | ComputeStorageReadWrite | ComputeAtomicOverlap => {
                            IndirectAndComputeReadWrite
                        }
                        other => other,
                    };
                } else {
                    self.pass_buffers
                        .push(RdgBufferRange::whole(args_buffer, IndirectArgsRead));
                }
            }
            _ => {}
        }
        let img_end = self.pass_images.len() as u32;
        let buf_end = self.pass_buffers.len() as u32;
        self.passes.push(GpuSystem {
            group: self.group,
            name,
            image_accesses: img_start..img_end,
            buffer_accesses: buf_start..buf_end,
            kind,
            queue,
            pinned,
        });
    }

    /// Cull unused systems, place independent workloads on AsyncCompute/Transfer queues,
    /// and lower surviving systems into synchronized backend-agnostic RHI batches, retaining
    /// all arena capacities inside `self` for subsequent frames via [`Self::reset`].
    pub fn compile_in_place(
        &mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
    ) -> anyhow::Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.schedule()?;
        self.manifest(&plan).inspect_err(|err| {
            if let Some(frame) = &self.resources {
                frame.record_rejection(err);
            }
        })?;
        let graph = self.capture.take().map(|systems| {
            Arc::new(plan.describe(
                frame_index,
                systems,
                &self.images,
                &self.pass_images,
                &self.pass_buffers,
                &self.gantt_bars,
            ))
        });
        Ok(self.lower(frame_index, transfer_copies, plan, graph))
    }

    /// Consuming convenience wrapper around [`Self::compile_in_place`].
    pub fn compile(
        mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
    ) -> anyhow::Result<(RhiFramePacket, RdgCompileReport)> {
        self.compile_in_place(frame_index, transfer_copies)
    }
}

#[cfg(test)]
mod tests;
