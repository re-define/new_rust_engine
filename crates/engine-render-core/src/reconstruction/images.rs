//! Input-resolution sampled images, allocated only for a live provider.
use super::{Reconstruction, ReconstructionMode};
use crate::{GpuSystemGraph, RdgImageId, gpu_scene::FrameRenderTargets};
use anyhow::Result;
use ash::vk;
use engine_rhi_vulkan::{BindlessHeap, GpuImage, MemoryClass, VulkanDevice};
use std::sync::Arc;

struct Target {
    image: GpuImage,
    slot: u32,
}
impl Target {
    fn declare(&self, rdg: &mut GpuSystemGraph) -> RdgImageId {
        // External providers take a VkImageView, so only the output of
        // the conversion shader needs a bindless storage index.
        rdg.register_image(
            FrameRenderTargets::as_rdg_resource(&self.image, u32::MAX, self.slot),
            vk::ImageLayout::UNDEFINED,
        )
    }
}
pub struct GuideImages {
    depth: Target,
    motion: Target,
    rays: Option<[Target; 6]>,
}
impl GuideImages {
    pub(crate) fn allocate(
        device: &Arc<VulkanDevice>,
        heap: &BindlessHeap,
        resolve: &Reconstruction,
    ) -> Result<Option<Self>> {
        if resolve.name().is_none() {
            return Ok(None);
        }
        let [w, h] = resolve.input;
        let target = |name, format| -> Result<Target> {
            let image = GpuImage::new_2d(
                device.clone(),
                MemoryClass::Target,
                name,
                w,
                h,
                format,
                vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
                vk::ImageAspectFlags::COLOR,
                1,
            )?;
            let slot = heap.register_storage_image(image.view);
            Ok(Target { image, slot })
        };
        let rgba = vk::Format::R16G16B16A16_SFLOAT;
        let rays = if resolve.request.mode == ReconstructionMode::RayReconstruction {
            Some([
                target("GuideDiffuse", rgba)?,
                target("GuideSpecular", rgba)?,
                target("GuideNormalRoughness", rgba)?,
                target("GuideSpecularDistance", vk::Format::R32_SFLOAT)?,
                target("GuideDiffuseDistance", vk::Format::R32_SFLOAT)?,
                target("GuideDisocclusion", vk::Format::R16_SFLOAT)?,
            ])
        } else {
            None
        };
        Ok(Some(Self {
            depth: target("GuideDepth", vk::Format::R32_SFLOAT)?,
            motion: target("GuideVelocity", vk::Format::R16G16_SFLOAT)?,
            rays,
        }))
    }
    pub fn declare(
        &self,
        rdg: &mut GpuSystemGraph,
    ) -> (RdgImageId, RdgImageId, Option<[RdgImageId; 6]>) {
        (
            self.depth.declare(rdg),
            self.motion.declare(rdg),
            self.rays
                .as_ref()
                .map(|r| r.each_ref().map(|t| t.declare(rdg))),
        )
    }
}
