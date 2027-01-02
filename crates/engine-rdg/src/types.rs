//! Core backend-agnostic RDG resource handles, queue tags, access states, and debug config.

use engine_rhi::{
    AccessFlags, DeviceSize, Extent3D, Format, ImageAspect, ImageHandle, ImageLayout,
    ImageViewHandle, RhiImage, RhiQueueKind, StageFlags, WHOLE_SIZE,
};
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

impl RenderImageResource {
    /// Import the full mip chain of a single-layer image. The caller owns
    /// the image and the sampled/storage bindings for the graph's lifetime.
    pub fn single_layer(
        image: &(impl RhiImage + ?Sized),
        sampled_slot: u32,
        storage_slot: u32,
    ) -> Self {
        Self {
            image: image.handle(),
            view: image.view(),
            format: image.format(),
            aspect: image.aspect(),
            extent: image.extent(),
            mip_levels: image.mip_levels(),
            array_layers: 1,
            sampled_slot,
            storage_slot,
        }
    }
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
    pub(crate) fn rhi_state_for_queue(
        self,
        queue: RhiQueueKind,
    ) -> (ImageLayout, StageFlags, AccessFlags) {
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
                    StageFlags::PRE_RASTERIZATION_SHADERS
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
    /// Geometry, instance data, or other structures read directly by a build.
    AccelerationInput,
    /// Build commands and counts consumed by the build stage, not a draw or dispatch.
    AccelerationIndirectInput,
    /// Built structures and auxiliary outputs such as addresses or sizes.
    AccelerationOutput,
    /// Build workspace accessed for both reads and writes within a command.
    AccelerationScratch,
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
    pub(crate) fn rhi_state_for_queue(self, queue: RhiQueueKind) -> (StageFlags, AccessFlags) {
        let is_async = queue == RhiQueueKind::AsyncCompute;
        let is_transfer = queue == RhiQueueKind::Transfer;
        let gfx_stages = StageFlags::PRE_RASTERIZATION_SHADERS | StageFlags::FRAGMENT_SHADER;
        match self {
            Self::AccelerationInput => (
                StageFlags::ACCELERATION_STRUCTURE_BUILD,
                AccessFlags::SHADER_READ | AccessFlags::ACCELERATION_STRUCTURE_READ,
            ),
            Self::AccelerationIndirectInput => (
                StageFlags::ACCELERATION_STRUCTURE_BUILD,
                AccessFlags::INDIRECT_COMMAND_READ,
            ),
            Self::AccelerationOutput => (
                StageFlags::ACCELERATION_STRUCTURE_BUILD,
                AccessFlags::ACCELERATION_STRUCTURE_WRITE,
            ),
            Self::AccelerationScratch => (
                StageFlags::ACCELERATION_STRUCTURE_BUILD,
                AccessFlags::ACCELERATION_STRUCTURE_READ
                    | AccessFlags::ACCELERATION_STRUCTURE_WRITE,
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
            Self::TransferDst => (StageFlags::TRANSFER, AccessFlags::TRANSFER_WRITE),
        }
    }

    #[inline]
    pub(crate) const fn is_atomic_overlap(self) -> bool {
        matches!(
            self,
            Self::ComputeAtomicOverlap | Self::GraphicsAtomicOverlap
        )
    }

    #[inline]
    pub(super) fn is_write_only(self) -> bool {
        matches!(
            self,
            Self::ComputeStorageWrite | Self::AccelerationOutput | Self::TransferDst
        )
    }

    #[inline]
    pub fn is_write(self) -> bool {
        self.is_write_only()
            || matches!(
                self,
                Self::AccelerationScratch
                    | Self::ComputeStorageReadWrite
                    | Self::ComputeAtomicOverlap
                    | Self::IndirectAndComputeReadWrite
                    | Self::GraphicsStorageReadWrite
                    | Self::GraphicsAtomicOverlap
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
    pub const fn with_overwrite(mut self, overwrite: bool) -> Self {
        self.full_overwrite = overwrite;
        self
    }

    #[inline]
    pub(crate) fn is_pure_overwrite(self) -> bool {
        self.full_overwrite
            && self.usage.is_write()
            && !matches!(
                self.usage,
                RdgUsage::ComputeStorageReadWrite | RdgUsage::ComputeStorageOverlap
            )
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
    /// The indirect dispatch operand contains the X, Y and Z group counts.
    pub(crate) const fn dispatch_args(id: RdgBufferId, offset: DeviceSize) -> Self {
        Self::range(
            id,
            RdgBufferUsage::IndirectArgsRead,
            offset,
            size_of::<[u32; 3]>() as DeviceSize,
        )
    }

    pub(crate) fn covers(self, range: Self) -> bool {
        self.id == range.id
            && range
                .offset
                .checked_sub(self.offset)
                .and_then(|start| start.checked_add(range.size))
                .is_some_and(|end| end <= self.size)
    }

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
    pub(crate) const fn is_whole(self) -> bool {
        self.offset == 0 && self.size == WHOLE_SIZE
    }

    #[inline]
    pub(crate) fn is_pure_overwrite(self) -> bool {
        self.full_overwrite && self.is_whole() && self.usage.is_write_only()
    }

    /// True iff two byte ranges on the same buffer can overlap in memory.
    #[inline]
    pub const fn overlaps(self, other: Self) -> bool {
        ranges_overlap(self.offset, self.size, other.offset, other.size)
    }
}

#[inline]
pub(crate) const fn ranges_overlap(
    a_offset: DeviceSize,
    a_size: DeviceSize,
    b_offset: DeviceSize,
    b_size: DeviceSize,
) -> bool {
    if a_size == 0 || b_size == 0 {
        return false;
    }
    let a_end = if a_size == WHOLE_SIZE {
        u64::MAX
    } else {
        a_offset.saturating_add(a_size)
    };
    let b_end = if b_size == WHOLE_SIZE {
        u64::MAX
    } else {
        b_offset.saturating_add(b_size)
    };
    a_offset < b_end && b_offset < a_end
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
            enable_parallel_record: false,
        }
    }
}
