//! Backend-agnostic barriers, dynamic rendering descriptors, transfer copies, and external kernels.

use crate::handles::{
    BufferHandle, CommandBufferHandle, ImageHandle, ImageViewHandle, PipelineHandle,
    REMAINING_ARRAY_LAYERS, REMAINING_MIP_LEVELS,
};
use crate::types::{
    AccessFlags, ClearValue, Extent3D, ImageAspect, ImageLayout, LoadOp, Rect2D, StageFlags,
    StoreOp,
};

/// RDG budget for GPU-only events per batch for split barriers (`SetEvent`/`WaitEvents`).
pub const MAX_SPLIT_BARRIER_EVENTS: usize = 32;

/// Per-subresource image barrier translated by the RHI backend.
#[derive(Clone, Copy, Debug)]
pub struct ImageBarrierDesc {
    pub image: ImageHandle,
    pub aspect: ImageAspect,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub src_stage: StageFlags,
    pub src_access: AccessFlags,
    pub dst_stage: StageFlags,
    pub dst_access: AccessFlags,
    pub old_layout: ImageLayout,
    pub new_layout: ImageLayout,
}

impl ImageBarrierDesc {
    #[allow(clippy::too_many_arguments)]
    pub const fn full_range(
        image: ImageHandle,
        aspect: ImageAspect,
        src_stage: StageFlags,
        src_access: AccessFlags,
        dst_stage: StageFlags,
        dst_access: AccessFlags,
        old_layout: ImageLayout,
        new_layout: ImageLayout,
    ) -> Self {
        Self {
            image,
            aspect,
            base_mip: 0,
            mip_count: REMAINING_MIP_LEVELS,
            base_layer: 0,
            layer_count: REMAINING_ARRAY_LAYERS,
            src_stage,
            src_access,
            dst_stage,
            dst_access,
            old_layout,
            new_layout,
        }
    }
}

/// Global memory barrier (e.g. transient heap aliasing handoff or compute-to-compute barrier).
#[derive(Clone, Copy, Debug)]
pub struct MemoryBarrierDesc {
    pub src_stage: StageFlags,
    pub src_access: AccessFlags,
    pub dst_stage: StageFlags,
    pub dst_access: AccessFlags,
}

#[derive(Clone, Copy, Debug)]
pub struct BufferBarrierDesc {
    pub buffer: BufferHandle,
    pub offset: u64,
    pub size: u64,
    pub src_stage: StageFlags,
    pub src_access: AccessFlags,
    pub dst_stage: StageFlags,
    pub dst_access: AccessFlags,
}

#[derive(Clone, Debug, Default)]
pub struct BarrierPlan {
    pub memory_barriers: Vec<MemoryBarrierDesc>,
    pub image_barriers: Vec<ImageBarrierDesc>,
    pub buffer_barriers: Vec<BufferBarrierDesc>,
}

impl BarrierPlan {
    pub fn is_empty(&self) -> bool {
        self.memory_barriers.is_empty()
            && self.image_barriers.is_empty()
            && self.buffer_barriers.is_empty()
    }
}

/// Target hardware execution queue for an RDG-scheduled submission batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RhiQueueKind {
    Graphics,
    AsyncCompute,
}

#[derive(Clone, Copy, Debug)]
pub struct DynamicAttachmentDesc {
    pub view: ImageViewHandle,
    pub layout: ImageLayout,
    pub load_op: LoadOp,
    pub store_op: StoreOp,
    pub clear_value: ClearValue,
}

#[derive(Clone, Debug)]
pub struct DynamicRenderingPassDesc {
    pub render_area: Rect2D,
    pub color_attachments: Vec<DynamicAttachmentDesc>,
    pub depth_attachment: Option<DynamicAttachmentDesc>,
}

#[derive(Clone, Copy, Debug)]
pub struct StagingCopyCmd {
    pub src_buffer: BufferHandle,
    pub src_offset: u64,
    pub dst_buffer: BufferHandle,
    pub dst_offset: u64,
    pub size: u64,
}

/// One mip/sub-rect DMA copy region inside a `StagingImageCopyCmd`.
#[derive(Clone, Copy, Debug)]
pub struct StagingImageRegion {
    pub buffer_offset: u64,
    pub mip_level: u32,
    pub dst_offset: [i32; 3],
    pub extent: Extent3D,
}

/// Non-blocking Dedicated Transfer Queue buffer-to-image DMA copy command.
#[derive(Clone, Debug)]
pub struct StagingImageCopyCmd {
    pub src_buffer: BufferHandle,
    pub dst_image: ImageHandle,
    pub mip_levels: u32,
    /// `Undefined` for fresh textures, `ShaderReadOnlyOptimal` for persistent atlas patches.
    pub old_layout: ImageLayout,
    pub regions: Vec<StagingImageRegion>,
}

/// A provider records compute work on the RHI thread. Implementations may
/// change bind state, but must restore the declared layouts and cannot submit.
pub trait ExternalKernel: Send + Sync {
    /// # Safety
    /// The graph must keep every declared resource alive in its stated
    /// layout. The command buffer must be a recording graphics primary.
    unsafe fn record(&self, cmd: CommandBufferHandle) -> anyhow::Result<()>;
}

/// A failed evaluation must still produce a valid image for later passes.
pub struct ExternalDispatch {
    pub kernel: Box<dyn ExternalKernel>,
    pub fallback_pipeline: PipelineHandle,
    pub fallback_push: Vec<u8>,
    pub groups: [u32; 3],
}
