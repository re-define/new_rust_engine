//! Official UE5-Style Modular Physical Lighting Algorithm (`LightingAlgorithm`):
//! 1. **Bruneton/Hillaire Physical SkyAtmosphere 4-LUTs** (`Transmittance`, `MultiScatter`, `SkyView`, `Aerial`)
//!    + **Time-Sliced Real-Time SkyLight L2 SH & 4-Band Octahedral GGX Prefilter IBL**!
//! 2. **Half-Res HZB Short-Range GTAO + Bent Normal + Bilateral Blur** (`gtao_pass.slang`)!
//! 3. **`16×10×24` 3D Froxel Clustered LightGrid Culling** (`light_grid_cull.slang`)!
//! 4. **Physical Direct & Indirect Lighting** (`lighting_direct.slang`):
//!    `O(k)` Clustered LightGrid, Heitz 64×64 LTC Rect/Disk Area lights, Karis Sphere/Tube Area lights,
//!    Multi-Bounce GTAO + Bent Normal + Real-Time SkyLight SH + Split-Sum GGX BRDF LUT!

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    LightingAlgorithm, RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard,
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{BufferBarrierDesc, MAX_FRAMES_IN_FLIGHT, vk};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct SkyLutPush {
    camera_bda: u64,
    sky_sh_bda: u64,
    transmittance_s: u32,
    multiscatter_s: u32,
    skyview_s: u32,
    out_slot_u: u32,
    width: u32,
    height: u32,
    flags: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<SkyLutPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct GtaoPush {
    camera_bda: u64,
    vis64_bda: u64,
    hiz_bda: u64,
    gbuf_normal_slot: u32,
    in_gtao_slot: u32,
    out_gtao_slot: u32,
    half_w: u32,
    half_h: u32,
    full_w: u32,
    full_h: u32,
    hiz_w: u32,
    hiz_h: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<GtaoPush>() == 64);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightGridPush {
    camera_bda: u64,
    lights_bda: u64,
    light_grid_bda: u64,
    light_count: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<LightGridPush>() == 32);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightingPush {
    camera_bda: u64,
    lights_bda: u64,
    light_grid_bda: u64,
    vis64_bda: u64,
    sky_sh_bda: u64,
    gbuf_albedo_slot: u32,
    gbuf_normal_slot: u32,
    shadow_mask_slot: u32,
    gtao_slot: u32,
    sky_prefilter_slot: u32,
    brdf_lut_slot: u32,
    ltc_mat_slot: u32,
    ltc_amp_slot: u32,
    out_direct_slot: u32,
    out_indirect_slot: u32,
    width: u32,
    height: u32,
}
const _: () = assert!(std::mem::size_of::<LightingPush>() == 88);

pub struct PhysicalLightingAlgorithm;

impl LightingAlgorithm for PhysicalLightingAlgorithm {
    fn name(&self) -> &'static str {
        "render-lighting::PhysicalLightingAlgorithm"
    }

    fn build_lighting_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let alb_id = bb.gbuf_albedo.expect("gbuf_albedo registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");
        let smask_id = bb.shadow_mask.expect("shadow_mask registered");
        let dir_id = bb.raw_direct.expect("raw_direct registered");
        let ind_id = bb.raw_indirect.expect("raw_indirect registered");
        let trans_id = bb.sky_transmittance.expect("sky_transmittance registered");
        let ms_id = bb.sky_multiscatter.expect("sky_multiscatter registered");
        let sv_id = bb.sky_view.expect("sky_view registered");
        let aer_id = bb.sky_aerial.expect("sky_aerial registered");
        let pref_id = bb.sky_prefilter.expect("sky_prefilter registered");
        let gtao_raw_id = bb.gtao_raw.expect("gtao_raw registered");
        let gtao_filt_id = bb.gtao_filtered.expect("gtao_filtered registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let cam_bda = fb.camera_buf.device_address;
        let vis64_bda = env.gpu_scene.targets.vis64_buf.device_address;
        let hiz_bda = env.gpu_scene.targets.hiz_pyramid_buf.device_address;
        let sky_sh_bda = env.gpu_scene.sky_sh_buf.device_address;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;
        let half_w = (w / 2).max(8);
        let half_h = (h / 2).max(8);
        let atmo_flags = if env.config.alpine_atmosphere { 1 } else { 0 };

        // 1A. Bruneton/Hillaire Transmittance LUT (256 × 64)
        let trans_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            transmittance_s: 0,
            multiscatter_s: 0,
            skyview_s: 0,
            out_slot_u: rdg.image_info(trans_id).storage_slot,
            width: 256,
            height: 64,
            flags: atmo_flags,
            _pad0: 0,
        };
        rdg.add_pass(
            "SkyAtmosphereTransmittanceLut",
            vec![(trans_id, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_transmittance,
                push_constants: bytemuck::bytes_of(&trans_pc).to_vec(),
                groups: [256 / 8, 64 / 8, 1],
            },
            false,
        );

        // 1B. Hillaire Multi-Scattering LUT (32 × 32)
        let ms_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: 0,
            skyview_s: 0,
            out_slot_u: rdg.image_info(ms_id).storage_slot,
            width: 32,
            height: 32,
            flags: atmo_flags,
            _pad0: 0,
        };
        rdg.add_pass(
            "SkyAtmosphereMultiScatterLut",
            vec![
                (trans_id, RdgUsage::ShaderSampledRead),
                (ms_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_multiscatter,
                push_constants: bytemuck::bytes_of(&ms_pc).to_vec(),
                groups: [32 / 8, 32 / 8, 1],
            },
            false,
        );

        // 1C. Physical SkyView LUT (192 × 108)
        let sv_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: 0,
            out_slot_u: rdg.image_info(sv_id).storage_slot,
            width: 192,
            height: 108,
            flags: atmo_flags,
            _pad0: 0,
        };
        rdg.add_pass(
            "SkyAtmosphereViewLut",
            vec![
                (trans_id, RdgUsage::ShaderSampledRead),
                (ms_id, RdgUsage::ShaderSampledRead),
                (sv_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_view,
                push_constants: bytemuck::bytes_of(&sv_pc).to_vec(),
                groups: [192u32.div_ceil(8), 108u32.div_ceil(8), 1],
            },
            false,
        );

        // 1D. Camera-Frustum 3D Aerial Perspective LUT (`32×32×32` packed as `1024×32` atlas!)
        let aer_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: 0,
            out_slot_u: rdg.image_info(aer_id).storage_slot,
            width: 1024,
            height: 32,
            flags: atmo_flags,
            _pad0: 0,
        };
        rdg.add_pass(
            "SkyAtmosphereAerialPerspectiveLut",
            vec![
                (trans_id, RdgUsage::ShaderSampledRead),
                (ms_id, RdgUsage::ShaderSampledRead),
                (aer_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_aerial,
                push_constants: bytemuck::bytes_of(&aer_pc).to_vec(),
                groups: [1024 / 8, 32 / 8, 1],
            },
            false,
        );

        // 1E. Real-Time SkyLight L2 SH Irradiance Integration (`sky_sh_buf`, 1 WG!)
        rdg.add_pass(
            "PreSkyShUpdateBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: env.gpu_scene.sky_sh_buf.handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                }],
            },
            true,
        );
        let sh_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: rdg.image_info(sv_id).sampled_slot,
            out_slot_u: 0,
            width: 64,
            height: 1,
            flags: atmo_flags,
            _pad0: 0,
        };
        rdg.add_pass(
            "RealTimeSkyLightSHPass",
            vec![
                (trans_id, RdgUsage::ShaderSampledRead),
                (sv_id, RdgUsage::ShaderSampledRead),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_ibl_sh,
                push_constants: bytemuck::bytes_of(&sh_pc).to_vec(),
                groups: [1, 1, 1],
            },
            true,
        );

        // 1F. Time-Sliced 4-Band Octahedral GGX Specular SkyLight Prefilter (`256×64`, 1 band / frame!)
        let pref_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: rdg.image_info(sv_id).sampled_slot,
            out_slot_u: rdg.image_info(pref_id).storage_slot,
            width: 256,
            height: 64,
            flags: atmo_flags,
            _pad0: 0,
        };
        rdg.add_pass(
            "RealTimeSkyLightPrefilterPass",
            vec![
                (sv_id, RdgUsage::ShaderSampledRead),
                (pref_id, RdgUsage::ComputeStorageReadWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_ibl_prefilter,
                push_constants: bytemuck::bytes_of(&pref_pc).to_vec(),
                groups: [256 / 8, 64 / 8, 1],
            },
            false,
        );

        // 2A. Half-Res HZB Short-Range GTAO + Bent Normal (`gtao_raw`)
        let gtao_pc = GtaoPush {
            camera_bda: cam_bda,
            vis64_bda,
            hiz_bda,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            in_gtao_slot: 0,
            out_gtao_slot: rdg.image_info(gtao_raw_id).storage_slot,
            half_w,
            half_h,
            full_w: w,
            full_h: h,
            hiz_w: env.gpu_scene.targets.hiz_layout.mip0_width,
            hiz_h: env.gpu_scene.targets.hiz_layout.mip0_height,
            _pad0: 0,
        };
        rdg.add_pass(
            "HalfResHzbGtaoPass",
            vec![
                (nrm_id, RdgUsage::ShaderSampledRead),
                (gtao_raw_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.gtao,
                push_constants: bytemuck::bytes_of(&gtao_pc).to_vec(),
                groups: [half_w.div_ceil(8), half_h.div_ceil(8), 1],
            },
            false,
        );

        // 2B. Half-Res 3×3 Depth-Normal Bilateral GTAO Blur (`gtao_filtered`)
        let gtao_blur_pc = GtaoPush {
            in_gtao_slot: rdg.image_info(gtao_raw_id).sampled_slot,
            out_gtao_slot: rdg.image_info(gtao_filt_id).storage_slot,
            ..gtao_pc
        };
        rdg.add_pass(
            "HalfResGtaoBilateralBlurPass",
            vec![
                (nrm_id, RdgUsage::ShaderSampledRead),
                (gtao_raw_id, RdgUsage::ShaderSampledRead),
                (gtao_filt_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.gtao_blur,
                push_constants: bytemuck::bytes_of(&gtao_blur_pc).to_vec(),
                groups: [half_w.div_ceil(8), half_h.div_ceil(8), 1],
            },
            false,
        );

        // 3. 3D Froxel Clustered LightGrid Culling (`16×10×24 = 3,840` clusters!)
        let lg_pc = LightGridPush {
            camera_bda: cam_bda,
            lights_bda: fb.lights_buf.device_address,
            light_grid_bda: fb.light_grid_buf.device_address,
            light_count: env.gpu_scene.active_light_count,
            _pad0: 0,
        };
        rdg.add_pass(
            "ClusteredLightGridCullPass",
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.light_grid_cull,
                push_constants: bytemuck::bytes_of(&lg_pc).to_vec(),
                groups: [16, 10, 24],
            },
            true,
        );

        rdg.add_pass(
            "LightingInputsReadyBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    BufferBarrierDesc {
                        buffer: env.gpu_scene.sky_sh_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                    BufferBarrierDesc {
                        buffer: fb.light_grid_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                    },
                ],
            },
            true,
        );

        // 4. Physical Direct (Clustered LightGrid + Heitz LTC + Karis Area) & Indirect (GTAO + SkyLight SH/IBL)!
        let pc = LightingPush {
            camera_bda: cam_bda,
            lights_bda: fb.lights_buf.device_address,
            light_grid_bda: fb.light_grid_buf.device_address,
            vis64_bda,
            sky_sh_bda,
            gbuf_albedo_slot: rdg.image_info(alb_id).sampled_slot,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            shadow_mask_slot: rdg.image_info(smask_id).sampled_slot,
            gtao_slot: rdg.image_info(gtao_filt_id).sampled_slot,
            sky_prefilter_slot: rdg.image_info(pref_id).sampled_slot,
            brdf_lut_slot: env.gpu_scene.brdf_lut_slot,
            ltc_mat_slot: env.gpu_scene.ltc_mat_slot,
            ltc_amp_slot: env.gpu_scene.ltc_amp_slot,
            out_direct_slot: rdg.image_info(dir_id).storage_slot,
            out_indirect_slot: rdg.image_info(ind_id).storage_slot,
            width: w,
            height: h,
        };

        rdg.add_pass(
            "PhysicalDirectAndIndirectLightingPass",
            vec![
                (alb_id, RdgUsage::ShaderSampledRead),
                (nrm_id, RdgUsage::ShaderSampledRead),
                (smask_id, RdgUsage::ShaderSampledRead),
                (gtao_filt_id, RdgUsage::ShaderSampledRead),
                (pref_id, RdgUsage::ShaderSampledRead),
                (dir_id, RdgUsage::ComputeStorageWrite),
                (ind_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.lighting_direct,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
