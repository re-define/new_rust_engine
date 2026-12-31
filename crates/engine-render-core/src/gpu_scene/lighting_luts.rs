//! Immutable sampled tables share one staging allocation and transition.
use crate::lighting_luts::{BLUE_NOISE, bake_brdf_lut_128, bake_ltc_luts_64};
use anyhow::Result;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferImageCopy, BufferUsage, Format, ImageAspect, ImageBarrierDesc,
    ImageLayout, ImageUsage, StageFlags,
};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MemoryClass, MemoryLocation, VulkanDevice,
    VulkanImmediateEncoder,
};
use std::sync::Arc;

pub struct LightingLuts {
    _images: [GpuImage; 4],
    pub brdf: u32,
    pub ltc_matrix: u32,
    pub ltc_amplitude: u32,
    pub blue_noise: u32,
}

impl LightingLuts {
    pub(super) fn retire_slots(&self, heap: &BindlessHeap, after: u64) {
        for slot in [
            self.brdf,
            self.ltc_matrix,
            self.ltc_amplitude,
            self.blue_noise,
        ] {
            heap.retire_sampled_image(slot, after);
        }
    }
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
                Format::R16G16Sfloat,
                brdf.as_slice(),
            ),
            (
                "StaticLtcMatLut_64x64",
                64,
                Format::R16G16B16A16Sfloat,
                matrix.as_slice(),
            ),
            (
                "StaticLtcAmpLut_64x64",
                64,
                Format::R16G16Sfloat,
                amplitude.as_slice(),
            ),
            (
                "SpatiotemporalBlueNoise",
                crate::layout::NOISE_ATLAS_SIDE,
                Format::R8G8B8A8Unorm,
                BLUE_NOISE.as_slice(),
            ),
        ];
        let mut staging = GpuBuffer::new(
            device.clone(),
            MemoryClass::Upload,
            "StageLightingLuts",
            luts.iter().map(|x| x.3.len() as u64).sum(),
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        let mut offset = 0;
        let mut stage =
            |(name, side, format, bytes): (&'static str, u32, Format, &[u8])| -> Result<_> {
                let image = GpuImage::new_2d(
                    device.clone(),
                    engine_rhi::RhiImageDesc {
                        name,
                        width: side,
                        height: side,
                        format,
                        usage: ImageUsage::SAMPLED | ImageUsage::TRANSFER_DST,
                        aspect: ImageAspect::COLOR,
                        mip_levels: 1,
                        memory_class: MemoryClass::Texture as u8,
                    },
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

    pub(super) fn record(&self, enc: &VulkanImmediateEncoder<'_>) {
        let Self { staging, images } = self;
        let lut_imgs = images.each_ref().map(|entry| entry.0.handle);
        let to_dst = BarrierPlan {
            image_barriers: lut_imgs
                .iter()
                .map(|&img| {
                    ImageBarrierDesc::full_range(
                        img,
                        ImageAspect::COLOR,
                        (
                            StageFlags::TOP_OF_PIPE,
                            AccessFlags::NONE,
                            ImageLayout::Undefined,
                        ),
                        (
                            StageFlags::COPY,
                            AccessFlags::TRANSFER_WRITE,
                            ImageLayout::TransferDstOptimal,
                        ),
                    )
                })
                .collect(),
            ..Default::default()
        };
        enc.pipeline_barrier(&to_dst);
        for (image, offset, side) in images {
            enc.copy_buffer_to_image(
                staging.handle,
                image.handle,
                ImageLayout::TransferDstOptimal,
                &[BufferImageCopy::color_2d(*offset, *side, *side)],
            );
        }
        let to_ro = BarrierPlan {
            image_barriers: lut_imgs
                .iter()
                .map(|&img| {
                    ImageBarrierDesc::full_range(
                        img,
                        ImageAspect::COLOR,
                        (
                            StageFlags::COPY,
                            AccessFlags::TRANSFER_WRITE,
                            ImageLayout::TransferDstOptimal,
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
        };
        enc.pipeline_barrier(&to_ro);
    }

    pub(super) fn publish(self, bindless: &BindlessHeap) -> Result<LightingLuts> {
        let images = self.images;
        let ro = ImageLayout::ShaderReadOnlyOptimal;
        let mut bindings = images
            .each_ref()
            .map(|entry| engine_rhi::RhiImageBinding::sampled(entry.0.view, ro));
        bindless.register_images(&mut bindings)?;
        let [brdf, ltc_matrix, ltc_amplitude, blue_noise] = bindings.map(|b| b.sampled_slot);
        Ok(LightingLuts {
            _images: images.map(|entry| entry.0),
            brdf,
            ltc_matrix,
            ltc_amplitude,
            blue_noise,
        })
    }
}
