//! Input-resolution sampled images, allocated only for a live provider.
use super::{Reconstruction, ReconstructionMode};
use crate::{GpuSystemGraph, RdgImageId, gpu_scene::FrameRenderTargets};
use anyhow::Result;
use engine_rhi::{Format, ImageAspect, ImageLayout, ImageUsage, RhiImageBinding};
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
            ImageLayout::Undefined,
        )
    }
}
pub struct GuideImages {
    depth: Target,
    motion: Target,
    rays: Option<[Target; 6]>,
}
/// Keep all fallible creation ahead of descriptor registration.
pub(crate) struct PendingGuides {
    depth: GpuImage,
    motion: GpuImage,
    rays: Option<[GpuImage; 6]>,
}

impl PendingGuides {
    pub(crate) fn allocate(
        device: &Arc<VulkanDevice>,
        resolve: &Reconstruction,
    ) -> Result<Option<Self>> {
        if resolve.name().is_none() {
            return Ok(None);
        }
        let [w, h] = resolve.input;
        let target = |name, format| {
            GpuImage::new_2d(
                device.clone(),
                engine_rhi::RhiImageDesc {
                    name,
                    width: w,
                    height: h,
                    format,
                    usage: ImageUsage::STORAGE | ImageUsage::SAMPLED,
                    aspect: ImageAspect::COLOR,
                    mip_levels: 1,
                    memory_class: MemoryClass::Target as u8,
                },
            )
        };
        let rays = if resolve.request.mode == ReconstructionMode::RayReconstruction {
            Some([
                target("GuideDiffuse", Format::R8G8B8A8Unorm)?,
                target("GuideSpecular", Format::R8G8B8A8Unorm)?,
                target("GuideNormalRoughness", Format::R16G16B16A16Sfloat)?,
                target("GuideSpecularDistance", Format::R16Sfloat)?,
                target("GuideDiffuseDistance", Format::R16Sfloat)?,
                target("GuideDisocclusion", Format::R8Unorm)?,
            ])
        } else {
            None
        };
        Ok(Some(Self {
            depth: target("GuideDepth", Format::R32Sfloat)?,
            motion: target("GuideVelocity", Format::R16G16Sfloat)?,
            rays,
        }))
    }
    pub(crate) fn bindings(&self) -> impl Iterator<Item = RhiImageBinding> {
        [&self.depth, &self.motion]
            .into_iter()
            .chain(self.rays.iter().flatten())
            .map(|image| RhiImageBinding::storage(image.view))
    }

    pub(crate) fn publish(self, bindings: &[RhiImageBinding]) -> GuideImages {
        let mut slots = bindings.iter();
        let mut bind = |image: GpuImage| {
            let binding = slots.next().expect("one slot per guide image");
            debug_assert_eq!(binding.view, image.view);
            Target {
                slot: binding.storage_slot,
                image,
            }
        };
        let guides = GuideImages {
            depth: bind(self.depth),
            motion: bind(self.motion),
            rays: self.rays.map(|images| images.map(bind)),
        };
        debug_assert!(slots.next().is_none());
        guides
    }
}

impl GuideImages {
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

    pub(crate) fn retire_slots(&self, bindless: &BindlessHeap, retire_tl: u64) {
        bindless.retire_storage_image(self.depth.slot, retire_tl);
        bindless.retire_storage_image(self.motion.slot, retire_tl);
        if let Some(rays) = &self.rays {
            for t in rays {
                bindless.retire_storage_image(t.slot, retire_tl);
            }
        }
    }
}
