//! Backend-agnostic GPU resource ownership and device allocation traits (`RhiBuffer`, `RhiImage`, `RhiDevice`).
//!
//! Enables `engine-render-core` (`RenderBuffer`, `RenderImage`, `SkyState`, `ExposureState`)
//! to allocate and manage GPU buffers/images without importing concrete backend types
//! (`engine_rhi_vulkan::{GpuBuffer, GpuImage, VulkanDevice}`).

use crate::encoder::{DeviceCapabilities, ImmediateEncoder};
use crate::handles::{BufferHandle, ImageHandle, ImageViewHandle};
use crate::types::{
    BufferUsage, Extent3D, Format, ImageAspect, ImageLayout, ImageUsage, MemoryLocation,
};
use anyhow::Result;

/// Backend-agnostic GPU buffer creation descriptor.
#[derive(Clone, Copy, Debug)]
pub struct RhiBufferDesc<'a> {
    pub name: &'a str,
    pub size: u64,
    pub usage: BufferUsage,
    pub location: MemoryLocation,
    /// Opaque telemetry memory-class discriminant (mapped by the backend allocator).
    pub memory_class: u8,
}

/// Backend-agnostic 2D GPU image creation descriptor.
#[derive(Clone, Copy, Debug)]
pub struct RhiImageDesc<'a> {
    pub name: &'a str,
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub usage: ImageUsage,
    pub aspect: ImageAspect,
    pub mip_levels: u32,
    /// Opaque telemetry memory-class discriminant (mapped by the backend allocator).
    pub memory_class: u8,
}

/// Backend-agnostic owned GPU buffer.
pub trait RhiBuffer: Send + Sync + 'static {
    fn handle(&self) -> BufferHandle;
    fn device_address(&self) -> u64;
    fn size(&self) -> u64;
    fn write_mapped(&mut self, offset: usize, data: &[u8]) -> Result<()>;
}

/// Backend-agnostic owned GPU image and default view.
pub trait RhiImage: Send + Sync + 'static {
    fn handle(&self) -> ImageHandle;
    fn view(&self) -> ImageViewHandle;
    fn extent(&self) -> Extent3D;
    fn format(&self) -> Format;
    fn aspect(&self) -> ImageAspect;
    fn mip_levels(&self) -> u32;
}

/// One view in a bindless registration batch. Unrequested and unpublished
/// slots use the shader sentinel `u32::MAX`. Each request is single use.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct RhiImageBinding {
    pub view: ImageViewHandle,
    pub sampled_layout: Option<ImageLayout>,
    pub storage: bool,
    pub sampled_slot: u32,
    pub storage_slot: u32,
}

impl RhiImageBinding {
    pub fn sampled(view: ImageViewHandle, layout: ImageLayout) -> Self {
        Self::new(view, Some(layout), false)
    }

    pub fn storage(view: ImageViewHandle) -> Self {
        Self::new(view, None, true)
    }

    pub fn paired(view: ImageViewHandle, layout: ImageLayout) -> Self {
        Self::new(view, Some(layout), true)
    }

    fn new(view: ImageViewHandle, sampled_layout: Option<ImageLayout>, storage: bool) -> Self {
        Self {
            view,
            sampled_layout,
            storage,
            sampled_slot: u32::MAX,
            storage_slot: u32::MAX,
        }
    }
}

/// Backend-agnostic GPU resource allocation, bindless registration, and immediate-command interface.
pub trait RhiDevice: Send + Sync + 'static {
    fn capabilities(&self) -> DeviceCapabilities;
    fn create_buffer(&self, desc: RhiBufferDesc<'_>) -> Result<Box<dyn RhiBuffer>>;
    fn create_image_2d(&self, desc: RhiImageDesc<'_>) -> Result<Box<dyn RhiImage>>;
    /// Register every requested view or leave all entries and slots untouched.
    /// A successful owner must retire both sets of slots after their last use.
    fn register_images(&self, bindings: &mut [RhiImageBinding]) -> Result<()>;
    fn retire_sampled_image(&self, slot: u32, retire_timeline: u64);
    fn retire_storage_image(&self, slot: u32, retire_timeline: u64);
    fn immediate_submit(&self, record: &mut dyn FnMut(&dyn ImmediateEncoder)) -> Result<()>;
}
