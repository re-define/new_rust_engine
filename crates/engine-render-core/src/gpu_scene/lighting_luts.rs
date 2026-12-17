//! Immutable sampled tables share one staging allocation and transition.
use crate::lighting_luts::{BLUE_NOISE, bake_brdf_lut_128, bake_ltc_luts_64};
use anyhow::Result;
use ash::vk;
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MemoryClass, MemoryLocation, VulkanDevice,
};
use std::sync::Arc;

pub struct LightingLuts {
    _images: [GpuImage; 4],
    pub brdf: u32,
    pub ltc_matrix: u32,
    pub ltc_amplitude: u32,
    pub blue_noise: u32,
}

/// The scene owns submission. Hold both the staging allocation and images
/// until the copy completes, then publish the immutable descriptors.
pub(super) struct StagedLuts {
    staging: GpuBuffer,
    images: [(GpuImage, u64, u32); 4],
}

impl StagedLuts {
    pub(super) fn new(device: &Arc<VulkanDevice>) -> Result<Self> {
        let brdf = bake_brdf_lut_128();
        let (matrix, amplitude) = bake_ltc_luts_64();
        let luts = [
            (
                "StaticBrdfLut_128x128",
                128,
                vk::Format::R16G16_SFLOAT,
                brdf.as_slice(),
            ),
            (
                "StaticLtcMatLut_64x64",
                64,
                vk::Format::R16G16B16A16_SFLOAT,
                matrix.as_slice(),
            ),
            (
                "StaticLtcAmpLut_64x64",
                64,
                vk::Format::R16G16_SFLOAT,
                amplitude.as_slice(),
            ),
            (
                "SpatiotemporalBlueNoise",
                crate::layout::NOISE_ATLAS_SIDE,
                vk::Format::R8G8B8A8_UNORM,
                BLUE_NOISE.as_slice(),
            ),
        ];
        let mut staging = GpuBuffer::new(
            device.clone(),
            MemoryClass::Upload,
            "StageLightingLuts",
            luts.iter().map(|x| x.3.len() as u64).sum(),
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        let mut offset = 0;
        let mut stage =
            |(name, side, format, bytes): (&'static str, u32, vk::Format, &[u8])| -> Result<_> {
                let image = GpuImage::new_2d(
                    device.clone(),
                    MemoryClass::Texture,
                    name,
                    side,
                    side,
                    format,
                    vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                    vk::ImageAspectFlags::COLOR,
                    1,
                )?;
                let start = offset;
                staging.write_mapped(start, bytes)?;
                offset += bytes.len();
                Ok((image, start as u64, side))
            };
        let [a, b, c, d] = luts.map(&mut stage);
        let images = [a?, b?, c?, d?];
        Ok(Self { staging, images })
    }

    pub(super) fn record(&self, device: &VulkanDevice, cmd: vk::CommandBuffer) {
        let Self { staging, images } = self;
        unsafe {
            let lut_imgs = images.each_ref().map(|entry| entry.0.handle);
            let to_dst = lut_imgs.map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(img)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
            });
            device.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
            );
            let make_copy = |buf_off: u64, w: u32, h: u32| {
                [vk::BufferImageCopy::default()
                    .buffer_offset(buf_off)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    })]
            };
            for (image, offset, side) in images {
                device.device.cmd_copy_buffer_to_image(
                    cmd,
                    staging.handle,
                    image.handle,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &make_copy(*offset, *side, *side),
                );
            }
            let to_ro = lut_imgs.map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(img)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
            });
            device.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_ro),
            );
        }
    }

    pub(super) fn publish(self, bindless: &BindlessHeap) -> LightingLuts {
        let images = self.images;
        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let [brdf, ltc_matrix, ltc_amplitude, blue_noise] = images
            .each_ref()
            .map(|entry| bindless.register_sampled_image(entry.0.view, ro));
        LightingLuts {
            _images: images.map(|entry| entry.0),
            brdf,
            ltc_matrix,
            ltc_amplitude,
            blue_noise,
        }
    }
}
