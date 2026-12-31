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
        Ok(Box::new(crate::GpuImage::new_2d(
            Arc::clone(&self.device),
            desc,
        )?))
    }

    fn register_images(&self, bindings: &mut [engine_rhi::RhiImageBinding]) -> Result<()> {
        self.bindless.register_images(bindings)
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
