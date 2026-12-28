//! Production Vulkan adapter implementing backend-agnostic [`engine_rhi::RhiDevice`].

use super::VulkanDevice;
use anyhow::Result;
use engine_rhi::DeviceCapabilities;
use std::sync::Arc;

/// Production Vulkan adapter implementing backend-agnostic [`engine_rhi::RhiDevice`] over
/// [`VulkanDevice`] + [`crate::BindlessHeap`].
pub struct VulkanRhiDevice {
    device: Arc<VulkanDevice>,
    bindless: Arc<crate::BindlessHeap>,
}

impl VulkanRhiDevice {
    pub fn new(device: Arc<VulkanDevice>, bindless: Arc<crate::BindlessHeap>) -> Self {
        Self { device, bindless }
    }
}

impl engine_rhi::RhiDevice for VulkanRhiDevice {
    fn capabilities(&self) -> DeviceCapabilities {
        self.device.capabilities()
    }

    fn create_buffer(
        &self,
        desc: engine_rhi::RhiBufferDesc<'_>,
    ) -> Result<Box<dyn engine_rhi::RhiBuffer>> {
        let class = crate::MemoryClass::ALL
            .get(desc.memory_class as usize)
            .copied()
            .unwrap_or(crate::MemoryClass::Compute);
        let buf = crate::GpuBuffer::new(
            Arc::clone(&self.device),
            class,
            desc.name,
            desc.size,
            desc.usage,
            desc.location,
        )?;
        Ok(Box::new(buf))
    }

    fn create_image_2d(
        &self,
        desc: engine_rhi::RhiImageDesc<'_>,
    ) -> Result<Box<dyn engine_rhi::RhiImage>> {
        let class = crate::MemoryClass::ALL
            .get(desc.memory_class as usize)
            .copied()
            .unwrap_or(crate::MemoryClass::Target);
        let img = crate::GpuImage::new_2d(
            Arc::clone(&self.device),
            class,
            desc.name,
            desc.width,
            desc.height,
            desc.format,
            desc.usage,
            desc.aspect,
            desc.mip_levels,
        )?;
        Ok(Box::new(img))
    }

    fn register_sampled_image(
        &self,
        view: engine_rhi::ImageViewHandle,
        layout: engine_rhi::ImageLayout,
    ) -> u32 {
        self.bindless.register_sampled_image(view, layout)
    }

    fn register_storage_image(&self, view: engine_rhi::ImageViewHandle) -> u32 {
        self.bindless.register_storage_image(view)
    }

    fn retire_sampled_image(&self, slot: u32, retire_timeline: u64) {
        self.bindless.retire_sampled_image(slot, retire_timeline);
    }

    fn retire_storage_image(&self, slot: u32, retire_timeline: u64) {
        self.bindless.retire_storage_image(slot, retire_timeline);
    }

    fn immediate_submit(
        &self,
        record: &mut dyn FnMut(&dyn engine_rhi::ImmediateEncoder),
    ) -> Result<()> {
        self.device.immediate_submit(|enc| record(enc))
    }
}
