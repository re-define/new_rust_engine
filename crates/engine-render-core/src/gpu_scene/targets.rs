//! Screen-sized targets, aliased heaps and their bindless views.
use crate::{blackboard::RenderImageResource, rdg::RdgAliasRegion};
use anyhow::Result;
use ash::vk;
use engine_rhi_vulkan::{BindlessHeap, GpuBuffer, GpuImage, TransientImage, VulkanDevice};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};
use std::{collections::HashMap, sync::Arc};

/// Flat BDA Reverse-Z Furthest-Depth Hi-Z Pyramid mip-chain layout (`mip 0` = half-res down to `1×1` + 24-float footer).
#[derive(Clone, Debug)]
pub struct HiZLayout {
    pub mip0_width: u32,
    pub mip0_height: u32,
    /// `(width, height, float_offset)` for each mip level starting at half-res.
    pub mips: Vec<(u32, u32, u32)>,
    pub footer_offset: u32,
    /// Same level offsets as the culling pyramid. Reverse Z stores maxima here.
    pub nearest_offset: u32,
    pub total_floats: u32,
}

impl HiZLayout {
    pub fn for_extent(width: u32, height: u32) -> Self {
        let mut w = width.max(1).div_ceil(2);
        let mut h = height.max(1).div_ceil(2);
        let mip0_width = w.max(1);
        let mip0_height = h.max(1);
        let mut mips = Vec::with_capacity(14);
        let mut offset = 0u32;
        loop {
            mips.push((w, h, offset));
            offset += w * h;
            if w == 1 && h == 1 {
                break;
            }
            w = w.div_ceil(2).max(1);
            h = h.div_ceil(2).max(1);
        }
        let footer_offset = offset;
        let nearest_offset = (footer_offset + 24).next_multiple_of(4);
        let total_floats = nearest_offset + offset;
        Self {
            mip0_width,
            mip0_height,
            mips,
            footer_offset,
            nearest_offset,
            total_floats,
        }
    }
}

/// Physical byte ranges used by the render graph to validate lifetimes and
/// insert barriers when the next target starts using the same memory.
#[derive(Clone, Copy, Debug)]
pub struct TargetAliasRegions {
    pub gbuf_albedo: RdgAliasRegion,
    pub hdr_color: RdgAliasRegion,
    pub ldr_output: RdgAliasRegion,
    pub raw_direct: RdgAliasRegion,
    pub reflections: RdgAliasRegion,
    pub vol_fog_raw: RdgAliasRegion,
    pub bloom_pyramid: RdgAliasRegion,
    pub shadow_mask: RdgAliasRegion,
    pub gtao_raw: RdgAliasRegion,
    pub gtao_filtered: RdgAliasRegion,
    pub resolved_lighting: RdgAliasRegion,
    pub raw_indirect: RdgAliasRegion,
    pub vol_fog_integrated: RdgAliasRegion,
}

/// Resolution-dependent images and bindless slots rebuilt on resize.
pub struct FrameRenderTargets {
    pub(crate) compute_buffers: std::sync::Mutex<HashMap<&'static str, GpuBuffer>>,
    pub width: u32,
    pub height: u32,
    pub guides: Option<crate::reconstruction::GuideImages>,
    pub gbuf_albedo: GpuImage,
    pub gbuf_normal: GpuImage,
    pub depth: GpuImage,
    pub motion: GpuImage,
    pub shadow_map_far: GpuImage,
    /// 2048×4096 R32F Dual-Slice VSM Physical Page Pool (`y=[0..2048)` Static Slice 0, `y=[2048..4096)` Dynamic Slice 1).
    pub vsm_pool: GpuImage,
    pub shadow_mask: GpuImage,
    /// Bruneton/Hillaire Physical SkyAtmosphere 4-LUTs + Time-Sliced 4-Band Octahedral SkyLight Prefilter
    pub sky_transmittance: GpuImage,
    pub sky_multiscatter: GpuImage,
    pub cloud_field: GpuImage,
    pub sky_view: GpuImage,
    pub sky_aerial: GpuImage,
    pub sky_prefilter: GpuImage,
    /// Half-Resolution HZB Short-Range GTAO + Bent Normal
    pub gtao_raw: GpuImage,
    pub gtao_filtered: GpuImage,
    pub raw_direct: GpuImage,
    pub raw_indirect: GpuImage,
    pub resolved_lighting: GpuImage,
    pub reflections: GpuImage,
    /// 160×90×64 Froxel Volumetric Fog Atlas (`1280×720`, 8×8 tiles of 160×90!)
    pub vol_fog_raw: GpuImage,
    pub vol_fog_integrated: GpuImage,
    pub hdr_color: GpuImage,
    /// Single 6-Mip Dual-Kawase HDR Bloom Pyramid (`w/2 .. w/64`, per-mip subresource tracked in RDG!)
    pub bloom_pyramid: GpuImage,
    pub bloom_mip_views: [vk::ImageView; crate::blackboard::MAX_BLOOM_MIPS],
    pub taa_history: [GpuImage; 2],
    pub ldr_output: GpuImage,
    pub readback_rgba8: GpuBuffer,
    pub readback_visibility: Option<GpuBuffer>,
    /// Canonical UE 5.7 64-bit Visibility Buffer (`uint64_t[W*H]`: high 32b = Reverse-Z depth, low 32b = vis_id).
    /// Written atomically via `InterlockedMax` by BOTH Hardware Mesh/Vertex AND Compute Software Rasterizers!
    pub vis64_buf: GpuBuffer,
    pub surface_buf: GpuBuffer,
    /// Packed 4-bit/pixel 8×8-tile ShadingMask (`8 uints / tile = 0.5 B/px`) written by `material_bin_count`
    /// and read in O(1) by `material_bin_scatter` (zero VisBuffer/Instance/Material BDA chases!).
    pub shading_mask_buf: GpuBuffer,
    /// One packed coordinate per visible pixel at the internal extent.
    pub mat_pixel_list_buf: GpuBuffer,
    /// Flat BDA Hi-Z pyramid buffer (`mips[0..N]` + camera footer) for Two-Pass Hi-Z Occlusion Culling.
    pub hiz_pyramid_buf: GpuBuffer,
    pub hiz_layout: HiZLayout,
    pub alias_regions: TargetAliasRegions,
    pub transient_vram_physical_bytes: u64,
    pub transient_vram_unaliased_bytes: u64,
    pub transient_vram_saved_bytes: u64,
    // Fixed bindless descriptor slots for every target
    pub slots: TargetBindlessSlots,
}

#[derive(Clone, Copy, Debug)]
pub struct TargetBindlessSlots {
    pub gbuf_albedo_s: u32,
    pub gbuf_albedo_u: u32,
    pub gbuf_normal_s: u32,
    pub gbuf_normal_u: u32,
    pub motion_s: u32,
    pub motion_u: u32,
    pub shadow_map_far_s: u32,
    pub vsm_pool_s: u32,
    pub vsm_pool_u: u32,
    pub shadow_mask_s: u32,
    pub shadow_mask_u: u32,
    pub sky_transmittance_s: u32,
    pub sky_transmittance_u: u32,
    pub sky_multiscatter_s: u32,
    pub sky_multiscatter_u: u32,
    pub cloud_field_s: u32,
    pub cloud_field_u: u32,
    pub sky_view_s: u32,
    pub sky_view_u: u32,
    pub sky_aerial_s: u32,
    pub sky_aerial_u: u32,
    pub sky_prefilter_s: u32,
    pub sky_prefilter_u: u32,
    pub gtao_raw_s: u32,
    pub gtao_raw_u: u32,
    pub gtao_filtered_s: u32,
    pub gtao_filtered_u: u32,
    pub raw_direct_s: u32,
    pub raw_direct_u: u32,
    pub raw_indirect_s: u32,
    pub raw_indirect_u: u32,
    pub resolved_s: u32,
    pub resolved_u: u32,
    pub reflections_s: u32,
    pub reflections_u: u32,
    pub vol_fog_raw_s: u32,
    pub vol_fog_raw_u: u32,
    pub vol_fog_integrated_s: u32,
    pub vol_fog_integrated_u: u32,
    pub hdr_s: u32,
    pub hdr_u: u32,
    pub bloom_s: [u32; crate::blackboard::MAX_BLOOM_MIPS],
    pub bloom_u: [u32; crate::blackboard::MAX_BLOOM_MIPS],
    pub taa_s: [u32; 2],
    pub taa_u: [u32; 2],
    pub ldr_s: u32,
    pub ldr_u: u32,
}

/// Account for each heap once and derive RDG ranges from the same offsets
/// passed to Vulkan. Heap IDs are local to this set of frame targets.
#[derive(Default)]
struct TargetHeaps {
    next_id: u32,
    physical_bytes: u64,
    unaliased_bytes: u64,
}

impl TargetHeaps {
    fn bind<const N: usize>(
        &mut self,
        name: &str,
        targets: [TransientImage<'_>; N],
    ) -> Result<([GpuImage; N], [RdgAliasRegion; N])> {
        let regions = targets.each_ref().map(|target| {
            let bytes = target.range();
            RdgAliasRegion {
                heap_id: self.next_id,
                byte_start: bytes.start,
                byte_end: bytes.end,
            }
        });
        let (heap, images) = TransientImage::bind(name, targets)?;
        self.next_id += 1;
        self.physical_bytes += heap.size_bytes;
        self.unaliased_bytes += heap.unaliased_total_bytes;
        Ok((images, regions))
    }
}

impl FrameRenderTargets {
    /// Use the actual output image for presentation, readback and post effects.
    /// Geometry and lighting remain at the input width and height.
    pub fn display_extent(&self) -> vk::Extent2D {
        let extent = self.ldr_output.extent;
        vk::Extent2D {
            width: extent.width,
            height: extent.height,
        }
    }

    /// The diagnostic buffer is only used by submit-and-wait frames. No live
    /// packet can still reference the previous allocation when disabling it.
    pub(crate) fn visibility_capture(
        &mut self,
        device: &Arc<VulkanDevice>,
        enabled: bool,
    ) -> Result<()> {
        if !enabled {
            self.readback_visibility = None;
        } else if self.readback_visibility.is_none() {
            self.readback_visibility = Some(GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Readback,
                "VisibilityReadback",
                self.vis64_buf.size,
                vk::BufferUsageFlags::TRANSFER_DST,
                MemoryLocation::GpuToCpu,
            )?);
        }
        Ok(())
    }

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        resolve: &crate::reconstruction::Reconstruction,
    ) -> Result<Self> {
        let [width, height] = resolve.input;
        let display = resolve.output;
        use crate::layout::{FOG_ATLAS_SIDE, FOG_TILE};
        let [fog_w, fog_h] = FOG_TILE.map(|v| v * FOG_ATLAS_SIDE);
        let w = width.max(16);
        let h = height.max(16);
        // Pixel coordinates are stored as two u16s and the prefix sum runs
        // over u32s. Validate before allocating any resolution-dependent data.
        anyhow::ensure!(
            w <= u32::from(u16::MAX)
                && h <= u32::from(u16::MAX)
                && display.iter().all(|&x| x <= u32::from(u16::MAX)),
            "render extent {w}x{h} exceeds packed visibility coordinates"
        );
        let compute_s_u = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE;

        let full = [w, h];
        let half = [(w / 2).max(8), (h / 2).max(8)];
        let fog = [fog_w, fog_h];
        let rgba = vk::Format::R16G16B16A16_SFLOAT;
        let persistent = |class, name, [width, height]: [u32; 2], format| {
            GpuImage::new_2d(
                Arc::clone(&device),
                class,
                name,
                width,
                height,
                format,
                compute_s_u,
                vk::ImageAspectFlags::COLOR,
                1,
            )
        };
        let gbuf_normal = persistent(MemoryClass::Target, "GBuf_Normal", full, rgba)?;
        let depth = GpuImage::new_2d(
            Arc::clone(&device),
            MemoryClass::Target,
            "Depth_ReverseZ",
            w,
            h,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let motion = persistent(MemoryClass::Target, "MotionVectors", full, rgba)?;
        let shadow_map_far = GpuImage::new_2d(
            Arc::clone(&device),
            MemoryClass::Shadow,
            "ShadowMap_Far",
            crate::layout::FAR_SHADOW_RES,
            crate::layout::FAR_SHADOW_RES,
            vk::Format::D32_SFLOAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::DEPTH,
            1,
        )?;
        let vsm_pool = persistent(
            MemoryClass::Shadow,
            "VsmPhysicalPool_DualSlice_2048x4096",
            [2048, 4096],
            vk::Format::R32_SFLOAT,
        )?;
        let sky_transmittance = persistent(
            MemoryClass::Target,
            "SkyTransmittanceLut_256x64",
            [256, 64],
            rgba,
        )?;
        let sky_multiscatter = persistent(
            MemoryClass::Target,
            "SkyMultiScatterLut_32x32",
            [32, 32],
            rgba,
        )?;
        let cloud_field = persistent(MemoryClass::Target, "CloudField_256x256", [256, 256], rgba)?;
        let sky_view = persistent(MemoryClass::Target, "SkyViewLut_192x108", [192, 108], rgba)?;
        let sky_aerial = persistent(
            MemoryClass::Target,
            "SkyAerialLut_1024x32",
            [1024, 32],
            rgba,
        )?;
        let sky_prefilter = persistent(
            MemoryClass::Target,
            "SkyPrefilterEnv_256x64",
            [256, 64],
            rgba,
        )?;

        let mut heaps = TargetHeaps::default();
        let color =
            |name, size| TransientImage::color_2d(&device, name, size, rgba, compute_s_u, 1);
        let ldr = TransientImage::color_2d(
            &device,
            "LdrOutput_RGBA8",
            display,
            vk::Format::R8G8B8A8_UNORM,
            compute_s_u | vk::ImageUsageFlags::TRANSFER_SRC,
            1,
        )?;
        let ([gbuf_albedo, hdr_color, ldr_output], [albedo_region, hdr_region, ldr_region]) = heaps
            .bind(
                "RdgTransientHeap_A",
                [color("GBuf_Albedo", full)?, color("HdrColor", full)?, ldr],
            )?;

        let display_half = display.map(|v| (v / 2).max(8));
        let bloom_mip_count = (display_half[0].max(display_half[1]).ilog2() + 1)
            .min(crate::blackboard::MAX_BLOOM_MIPS as u32);
        let bloom = TransientImage::color_2d(
            &device,
            "BloomPyramid",
            display_half,
            rgba,
            compute_s_u,
            bloom_mip_count,
        )?;
        // After fog integration and radiance denoising, screen reflections reuse this heap.
        let (
            [raw_direct, vol_fog_raw, reflections, bloom_pyramid],
            [direct_region, fog_region, reflection_region, bloom_region],
        ) = heaps.bind(
            "RdgTransientHeap_B",
            [
                color("RawDirect", full)?,
                color("VolFogRaw", fog)?,
                color("ScreenReflections", full)?,
                bloom,
            ],
        )?;

        // Shadow and both GTAO images coexist. Resolved lighting reuses
        // their memory after the graphics and async compute queues join.
        let mask = TransientImage::color_2d(
            &device,
            "ShadowMaskSlot",
            full,
            vk::Format::R16_SFLOAT,
            compute_s_u,
            1,
        )?;
        let raw = color("GtaoRaw_HalfRes", half)?.after(&mask);
        let filtered = color("GtaoFiltered_HalfRes", half)?.after(&raw);
        let (
            [shadow_mask, gtao_raw, gtao_filtered, resolved_lighting],
            [shadow_region, raw_region, filtered_region, resolved_region],
        ) = heaps.bind(
            "RdgTransientHeap_C",
            [mask, raw, filtered, color("ResolvedLighting", full)?],
        )?;

        let ([raw_indirect, vol_fog_integrated], [indirect_region, integrated_region]) = heaps
            .bind(
                "RdgTransientHeap_D",
                [color("RawIndirect", full)?, color("VolFogIntegrated", fog)?],
            )?;

        let transient_vram_physical_bytes = heaps.physical_bytes;
        let transient_vram_unaliased_bytes = heaps.unaliased_bytes;
        let transient_vram_saved_bytes = heaps.unaliased_bytes.saturating_sub(heaps.physical_bytes);
        let alias_regions = TargetAliasRegions {
            gbuf_albedo: albedo_region,
            hdr_color: hdr_region,
            ldr_output: ldr_region,
            raw_direct: direct_region,
            vol_fog_raw: fog_region,
            reflections: reflection_region,
            bloom_pyramid: bloom_region,
            shadow_mask: shadow_region,
            gtao_raw: raw_region,
            gtao_filtered: filtered_region,
            resolved_lighting: resolved_region,
            raw_indirect: indirect_region,
            vol_fog_integrated: integrated_region,
        };

        let hiz_layout = HiZLayout::for_extent(w, h);
        let vis64_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "VisBuffer64",
            (w as u64) * (h as u64) * 8,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::GpuOnly,
        )?;
        let surface_buf = GpuBuffer::new(
            device.clone(),
            MemoryClass::Visibility,
            "SurfaceIdentity",
            u64::from(w) * u64::from(h) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let mat_pixel_list_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "MatPixelList",
            u64::from(w) * u64::from(h) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let shading_mask_bytes = (w.div_ceil(8) as u64) * (h.div_ceil(8) as u64) * 32;
        let shading_mask_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "ShadingMask4Bit",
            shading_mask_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let hiz_pyramid_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "HiZPyramidBuf",
            (hiz_layout.total_floats as u64) * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let history = |name| {
            GpuImage::new_2d(
                device.clone(),
                MemoryClass::Target,
                name,
                display[0],
                display[1],
                rgba,
                compute_s_u | vk::ImageUsageFlags::TRANSFER_DST,
                vk::ImageAspectFlags::COLOR,
                1,
            )
        };
        let taa0 = history("TaaHistory_0")?;
        let taa1 = history("TaaHistory_1")?;
        let readback_rgba8 = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Readback,
            "LdrReadback",
            u64::from(display[0]) * u64::from(display[1]) * 4,
            vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )?;

        // Transition initial persistent targets (TAA histories, Dual-Slice VSM pool, Time-Sliced SkyPrefilter) cleanly!
        device.immediate_submit(|cmd| {
            let barriers = [
                taa0.handle,
                taa1.handle,
                vsm_pool.handle,
                sky_prefilter.handle,
            ]
            .map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::UNDEFINED)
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
            let dep = vk::DependencyInfo::default().image_memory_barriers(&barriers);
            unsafe {
                device.device.cmd_pipeline_barrier2(cmd, &dep);
                device
                    .device
                    .cmd_fill_buffer(cmd, hiz_pyramid_buf.handle, 0, vk::WHOLE_SIZE, 0);
                device
                    .device
                    .cmd_fill_buffer(cmd, vis64_buf.handle, 0, vk::WHOLE_SIZE, 0);
            }
        })?;

        // Create views only after the fallible setup is complete. Release
        // partially constructed mip chains before returning a creation error.
        let mut bloom_mip_views = [vk::ImageView::null(); crate::blackboard::MAX_BLOOM_MIPS];
        for lvl in 0..bloom_mip_count {
            bloom_mip_views[lvl as usize] =
                bloom_pyramid.create_mip_view(lvl).inspect_err(|_| {
                    destroy_mip_views(&bloom_pyramid, &bloom_mip_views);
                })?;
        }
        let ro = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let slots = TargetBindlessSlots {
            gbuf_albedo_s: bindless.register_sampled_image(gbuf_albedo.view, ro),
            gbuf_albedo_u: bindless.register_storage_image(gbuf_albedo.view),
            gbuf_normal_s: bindless.register_sampled_image(gbuf_normal.view, ro),
            gbuf_normal_u: bindless.register_storage_image(gbuf_normal.view),
            motion_s: bindless.register_sampled_image(motion.view, ro),
            motion_u: bindless.register_storage_image(motion.view),
            shadow_map_far_s: bindless.register_sampled_image(
                shadow_map_far.view,
                vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL,
            ),
            vsm_pool_s: bindless.register_sampled_image(vsm_pool.view, ro),
            vsm_pool_u: bindless.register_storage_image(vsm_pool.view),
            shadow_mask_s: bindless.register_sampled_image(shadow_mask.view, ro),
            shadow_mask_u: bindless.register_storage_image(shadow_mask.view),
            sky_transmittance_s: bindless.register_sampled_image(sky_transmittance.view, ro),
            sky_transmittance_u: bindless.register_storage_image(sky_transmittance.view),
            sky_multiscatter_s: bindless.register_sampled_image(sky_multiscatter.view, ro),
            sky_multiscatter_u: bindless.register_storage_image(sky_multiscatter.view),
            cloud_field_s: bindless.register_sampled_image(cloud_field.view, ro),
            cloud_field_u: bindless.register_storage_image(cloud_field.view),
            sky_view_s: bindless.register_sampled_image(sky_view.view, ro),
            sky_view_u: bindless.register_storage_image(sky_view.view),
            sky_aerial_s: bindless.register_sampled_image(sky_aerial.view, ro),
            sky_aerial_u: bindless.register_storage_image(sky_aerial.view),
            sky_prefilter_s: bindless.register_sampled_image(sky_prefilter.view, ro),
            sky_prefilter_u: bindless.register_storage_image(sky_prefilter.view),
            gtao_raw_s: bindless.register_sampled_image(gtao_raw.view, ro),
            gtao_raw_u: bindless.register_storage_image(gtao_raw.view),
            gtao_filtered_s: bindless.register_sampled_image(gtao_filtered.view, ro),
            gtao_filtered_u: bindless.register_storage_image(gtao_filtered.view),
            raw_direct_s: bindless.register_sampled_image(raw_direct.view, ro),
            raw_direct_u: bindless.register_storage_image(raw_direct.view),
            raw_indirect_s: bindless.register_sampled_image(raw_indirect.view, ro),
            raw_indirect_u: bindless.register_storage_image(raw_indirect.view),
            resolved_s: bindless.register_sampled_image(resolved_lighting.view, ro),
            resolved_u: bindless.register_storage_image(resolved_lighting.view),
            reflections_s: bindless.register_sampled_image(reflections.view, ro),
            reflections_u: bindless.register_storage_image(reflections.view),
            vol_fog_raw_s: bindless.register_sampled_image(vol_fog_raw.view, ro),
            vol_fog_raw_u: bindless.register_storage_image(vol_fog_raw.view),
            vol_fog_integrated_s: bindless.register_sampled_image(vol_fog_integrated.view, ro),
            vol_fog_integrated_u: bindless.register_storage_image(vol_fog_integrated.view),
            hdr_s: bindless.register_sampled_image(hdr_color.view, ro),
            hdr_u: bindless.register_storage_image(hdr_color.view),
            bloom_s: bloom_mip_views.map(|v| {
                if v == vk::ImageView::null() {
                    u32::MAX
                } else {
                    bindless.register_sampled_image(v, ro)
                }
            }),
            bloom_u: bloom_mip_views.map(|v| {
                if v == vk::ImageView::null() {
                    u32::MAX
                } else {
                    bindless.register_storage_image(v)
                }
            }),
            taa_s: [
                bindless.register_sampled_image(taa0.view, ro),
                bindless.register_sampled_image(taa1.view, ro),
            ],
            taa_u: [
                bindless.register_storage_image(taa0.view),
                bindless.register_storage_image(taa1.view),
            ],
            ldr_s: bindless.register_sampled_image(ldr_output.view, ro),
            ldr_u: bindless.register_storage_image(ldr_output.view),
        };

        Ok(Self {
            width: w,
            height: h,
            guides: crate::reconstruction::GuideImages::allocate(&device, bindless, resolve)?,
            compute_buffers: Default::default(),
            gbuf_albedo,
            gbuf_normal,
            depth,
            motion,
            shadow_map_far,
            vsm_pool,
            shadow_mask,
            sky_transmittance,
            sky_multiscatter,
            cloud_field,
            sky_view,
            sky_aerial,
            sky_prefilter,
            gtao_raw,
            gtao_filtered,
            raw_direct,
            raw_indirect,
            resolved_lighting,
            reflections,
            vol_fog_raw,
            vol_fog_integrated,
            hdr_color,
            bloom_pyramid,
            bloom_mip_views,
            taa_history: [taa0, taa1],
            ldr_output,
            readback_rgba8,
            readback_visibility: None,
            vis64_buf,
            surface_buf,
            shading_mask_buf,
            mat_pixel_list_buf,
            hiz_pyramid_buf,
            hiz_layout,
            alias_regions,
            transient_vram_physical_bytes,
            transient_vram_unaliased_bytes,
            transient_vram_saved_bytes,
            slots,
        })
    }

    pub fn as_rdg_resource(
        img: &GpuImage,
        sampled_slot: u32,
        storage_slot: u32,
    ) -> RenderImageResource {
        RenderImageResource {
            image: img.handle,
            view: img.view,
            format: img.format,
            aspect: img.aspect,
            extent: img.extent,
            mip_levels: img.mip_levels,
            sampled_slot,
            storage_slot,
        }
    }
}

fn destroy_mip_views(image: &GpuImage, views: &[vk::ImageView]) {
    for &view in views {
        if view != vk::ImageView::null() {
            unsafe { image.destroy_mip_view(view) };
        }
    }
}

impl Drop for FrameRenderTargets {
    fn drop(&mut self) {
        destroy_mip_views(&self.bloom_pyramid, &self.bloom_mip_views);
    }
}
