//! Backend-agnostic owned GPU resource handles exposed by `engine-render-core` to
//! `render-*` feature crates without leaking `engine_rhi_vulkan::{GpuBuffer, GpuImage}`.

use crate::blackboard::RenderImageResource;
use crate::gpu_scene::FrameRenderTargets;
use anyhow::Result;
use engine_rhi::{BufferHandle, Extent3D, Format, ImageHandle};
use engine_rhi_vulkan::{GpuBuffer, GpuImage};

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

impl From<&GpuBuffer> for BufferRef {
    #[inline]
    fn from(buf: &GpuBuffer) -> Self {
        Self {
            handle: buf.handle,
            device_address: buf.device_address,
        }
    }
}

impl From<&std::sync::Arc<GpuBuffer>> for BufferRef {
    #[inline]
    fn from(buf: &std::sync::Arc<GpuBuffer>) -> Self {
        Self {
            handle: buf.handle,
            device_address: buf.device_address,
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

/// Opaque feature-owned GPU buffer concealing concrete Vulkan memory/device details.
pub struct RenderBuffer {
    pub handle: BufferHandle,
    pub device_address: u64,
    pub size: u64,
    inner: GpuBuffer,
}

impl RenderBuffer {
    pub(crate) fn from_vulkan(inner: GpuBuffer) -> Self {
        Self {
            handle: inner.handle,
            device_address: inner.device_address,
            size: inner.size,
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

/// Opaque feature-owned 2D/3D GPU image concealing concrete Vulkan image/view details.
pub struct RenderImage {
    pub handle: ImageHandle,
    pub extent: Extent3D,
    pub format: Format,
    pub mip_levels: u32,
    pub(crate) inner: GpuImage,
}

impl RenderImage {
    pub(crate) fn from_vulkan(inner: GpuImage) -> Self {
        Self {
            handle: inner.handle,
            extent: inner.extent,
            format: inner.format,
            mip_levels: inner.mip_levels,
            inner,
        }
    }

    /// Build a backend-agnostic `RenderImageResource` descriptor for `GpuSystemGraph::register_image`.
    #[inline]
    pub fn as_rdg_resource(&self, sampled_slot: u32, storage_slot: u32) -> RenderImageResource {
        FrameRenderTargets::as_rdg_resource(&self.inner, sampled_slot, storage_slot)
    }
}
