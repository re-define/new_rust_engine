//! Backend-agnostic Render Hardware Interface (RHI) abstractions.
//!
//! Defines opaque resource handles, format/usage/barrier descriptors,
//! graphics/compute pipeline descriptors, render/immediate command encoders,
//! ray-tracing capability traits, and cross-platform surface configuration
//! with zero dependency on `ash`, `gpu-allocator`, or any platform WSI crate.

pub mod commands;
pub mod device;
pub mod encoder;
pub mod handles;
pub mod mock;
pub mod pipeline;
pub mod surface;
pub mod types;

pub use commands::{
    AccelerationKernel, BarrierPlan, BufferBarrierDesc, CompiledPassSubmit, DynamicAttachmentDesc,
    DynamicRenderingPassDesc, ExternalDispatch, ExternalKernel, ImageBarrierDesc,
    MAX_SPLIT_BARRIER_EVENTS, MemoryBarrierDesc, ResourceAuditFrame, ResourceSiteDesc,
    RhiFramePacket, RhiQueueKind, RhiSubmitBatch, StagingCopyCmd, StagingImageCopyCmd,
    StagingImageRegion,
};
pub use device::{RhiBuffer, RhiBufferDesc, RhiDevice, RhiImage, RhiImageDesc};
pub use encoder::{
    DeviceCapabilities, ExtensionRequest, ImmediateEncoder, NativeDeviceHandle, NativeDeviceProbe,
    RayTracingBackend, RayTracingCapabilities, RayTracingTier, RenderEncoder,
};
pub use handles::{
    BufferHandle, CommandBufferHandle, DescriptorSetHandle, DeviceSize, ImageHandle,
    ImageViewHandle, PipelineHandle, PipelineLayoutHandle, REMAINING_ARRAY_LAYERS,
    REMAINING_MIP_LEVELS, SamplerHandle, WHOLE_SIZE,
};
pub use pipeline::{
    BlendFactor, BlendOp, ColorBlendAttachment, ColorWriteMask, CompareOp, ComputePipelineDesc,
    CullMode, FrontFace, GraphicsPipelineDesc, GraphicsShaderStages, PolygonMode, RasterSource,
    RhiPipelineBuilder, SampleCount, SpecializationEntry, SpecializationValue,
};
pub use surface::{AcquireStatus, PresentMode, SurfaceColorSpace, SwapchainConfig};
pub use types::{
    AccessFlags, BufferCopy, BufferImageCopy, BufferUsage, ClearColorValue, ClearDepthStencilValue,
    ClearValue, Extent2D, Extent3D, Format, GeometryInstanceFlags, ImageAspect, ImageLayout,
    ImageUsage, IndexType, LoadOp, MemoryLocation, Offset2D, Offset3D, PushConstants, Rect2D,
    ShaderStage, StageFlags, StoreOp,
};

/// Round `val` upward to the next multiple of `align` (clamping `align` to at least 1).
#[inline]
pub const fn align_up_u64(val: u64, align: u64) -> u64 {
    let a = if align == 0 { 1 } else { align };
    val.div_ceil(a) * a
}
