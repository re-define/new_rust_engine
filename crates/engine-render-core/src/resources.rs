//! Pure backend-agnostic owned GPU resource handles backed by `engine-rhi` traits
//! (`RhiBuffer` / `RhiImage`) — zero concrete graphics backend imports!

use anyhow::Result;
use engine_rdg::RenderImageResource;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferHandle, Extent3D, Format, ImageAspect, ImageBarrierDesc,
    ImageHandle, ImageLayout, ImageViewHandle, RhiBuffer, RhiImage, StageFlags,
};

/// Lightweight non-owning reference to any GPU buffer's RHI handle and 64-bit BDA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferRef {
    pub handle: BufferHandle,
    pub device_address: u64,
}

impl BufferRef {
    #[inline]
    pub const fn new(handle: BufferHandle, device_address: u64) -> Self {
        Self {
            handle,
            device_address,
        }
    }
}

impl From<&RenderBuffer> for BufferRef {
    #[inline]
    fn from(buf: &RenderBuffer) -> Self {
        Self {
            handle: buf.handle,
            device_address: buf.device_address,
        }
    }
}

/// Opaque feature-owned GPU buffer backed by `Box<dyn RhiBuffer>` (zero Vulkan coupling).
pub struct RenderBuffer {
    pub handle: BufferHandle,
    pub device_address: u64,
    pub size: u64,
    inner: Box<dyn RhiBuffer>,
}

impl RenderBuffer {
    pub fn from_rhi(inner: Box<dyn RhiBuffer>) -> Self {
        Self {
            handle: inner.handle(),
            device_address: inner.device_address(),
            size: inner.size(),
            inner,
        }
    }

    /// Write raw bytes into a host-visible (`CpuToGpu`) buffer at `offset`.
    #[inline]
    pub fn write_mapped(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        self.inner.write_mapped(offset, data)
    }
}

/// Opaque feature-owned 2D/3D GPU image backed by `Box<dyn RhiImage>` (zero Vulkan coupling).
pub struct RenderImage {
    pub handle: ImageHandle,
    pub extent: Extent3D,
    pub format: Format,
    pub mip_levels: u32,
    inner: Box<dyn RhiImage>,
}

impl RenderImage {
    pub fn from_rhi(inner: Box<dyn RhiImage>) -> Self {
        Self {
            handle: inner.handle(),
            extent: inner.extent(),
            format: inner.format(),
            mip_levels: inner.mip_levels(),
            inner,
        }
    }

    #[inline]
    pub fn view(&self) -> ImageViewHandle {
        self.inner.view()
    }

    /// Build a backend-agnostic `RenderImageResource` descriptor for `GpuSystemGraph::register_image`.
    #[inline]
    pub fn as_rdg_resource(&self, sampled_slot: u32, storage_slot: u32) -> RenderImageResource {
        RenderImageResource::single_layer(self.inner.as_ref(), sampled_slot, storage_slot)
    }
}

/// Initial layout for persistent color images sampled by compute before
/// their first update. This transition does not populate their contents.
pub(crate) fn initial_sampled_layout(images: impl IntoIterator<Item = ImageHandle>) -> BarrierPlan {
    BarrierPlan {
        image_barriers: images
            .into_iter()
            .map(|image| {
                ImageBarrierDesc::full_range(
                    image,
                    ImageAspect::COLOR,
                    (
                        StageFlags::TOP_OF_PIPE,
                        AccessFlags::NONE,
                        ImageLayout::Undefined,
                    ),
                    (
                        StageFlags::COMPUTE_SHADER,
                        AccessFlags::SHADER_SAMPLED_READ,
                        ImageLayout::ShaderReadOnlyOptimal,
                    ),
                )
            })
            .collect(),
        ..Default::default()
    }
}
