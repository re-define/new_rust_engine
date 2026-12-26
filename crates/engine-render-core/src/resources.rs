//! Pure backend-agnostic owned GPU resource handles backed by `engine-rhi` traits
//! (`RhiBuffer` / `RhiImage`) — zero concrete graphics backend imports!

use anyhow::Result;
use engine_rdg::RenderImageResource;
use engine_rhi::{
    BufferHandle, Extent3D, Format, ImageHandle, ImageViewHandle, RhiBuffer, RhiImage,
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

    #[inline]
    pub fn as_ref_handle(&self) -> BufferRef {
        BufferRef {
            handle: self.handle,
            device_address: self.device_address,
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
        RenderImageResource {
            image: self.handle,
            view: self.inner.view(),
            extent: self.extent,
            format: self.format,
            aspect: self.inner.aspect(),
            mip_levels: self.mip_levels,
            array_layers: 1,
            sampled_slot,
            storage_slot,
        }
    }
}
