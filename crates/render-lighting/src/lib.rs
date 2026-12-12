//! Official UE5-Style Modular Physical Lighting Algorithm (`LightingAlgorithm`):
//! 1. **Bruneton/Hillaire Physical SkyAtmosphere 4-LUTs** (`Transmittance`, `MultiScatter`, `SkyView`, `Aerial`)
//!    + **Time-Sliced Real-Time SkyLight L2 SH & 4-Band Octahedral GGX Prefilter IBL**!
//! 2. **Half-Res HZB Short-Range GTAO + Bent Normal + Bilateral Blur** (`gtao_pass.slang`)!
//! 3. **`16×10×24` 3D Froxel Clustered LightGrid Culling** (`light_grid_cull.slang`)!
//! 4. **Physical Direct & Indirect Lighting** (`lighting_direct.slang`):
//!    `O(k)` Clustered LightGrid, Heitz 64×64 LTC Rect/Disk Area lights, Karis Sphere/Tube Area lights,
//!    Multi-Bounce GTAO + Bent Normal + Real-Time SkyLight SH + Split-Sum GGX BRDF LUT!

mod gi;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    LightingAlgorithm, RdgBufferUsage, RdgBuilder, RdgImageAccess, RdgPassKind, RdgQueue, RdgUsage,
    RenderBlackboard, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;
pub use gi::Gi12;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct SkyLutPush {
    camera_bda: u64,
    sky_sh_bda: u64,
    atmosphere_bda: u64,
    transmittance_s: u32,
    multiscatter_s: u32,
    skyview_s: u32,
    out_slot_u: u32,
    width: u32,
    height: u32,
}
const _: () = assert!(std::mem::size_of::<SkyLutPush>() == 48);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct GtaoPush {
    camera_bda: u64,
    vis64_bda: u64,
    gbuf_normal_slot: u32,
    in_gtao_slot: u32,
    out_gtao_slot: u32,
    half_w: u32,
    half_h: u32,
    full_w: u32,
    full_h: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<GtaoPush>() == 48);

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
    tlas: u64,
    samples: u32,
    shadows: u32,
    guide: [u64; 2],
}
const _: () = assert!(std::mem::size_of::<LightingPush>() == 120);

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
        let atmo_bda = fb.atmosphere_buf.device_address;
        let vis64_bda = env.gpu_scene.targets.vis64_buf.device_address;
        let sky_sh_bda = env.gpu_scene.sky_sh_buf.device_address;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;
        let ao_extent = rdg.image_info(gtao_raw_id).extent;
        let (half_w, half_h) = (ao_extent.width, ao_extent.height);

        let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
        let sky_sh_buf = rdg.track_buffer(env.gpu_scene.sky_sh_buf.handle);
        let light_grid_buf = rdg.track_buffer(fb.light_grid_buf.handle);

        // -----------------------------------------------------------------------------------------
        // RDG may overlap these prepasses with shadow work on a dedicated queue.
        // 1A. Bruneton/Hillaire Transmittance LUT (256 × 64)
        let trans_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            atmosphere_bda: atmo_bda,
            transmittance_s: 0,
            multiscatter_s: 0,
            skyview_s: 0,
            out_slot_u: rdg.image_info(trans_id).storage_slot,
            width: rdg.image_info(trans_id).extent.width,
            height: rdg.image_info(trans_id).extent.height,
        };
        rdg.add_pass_full(
            "SkyAtmosphereTransmittanceLut",
            RdgQueue::AsyncCompute,
            vec![RdgImageAccess::all(trans_id, RdgUsage::ComputeStorageWrite)],
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_transmittance,
                push_constants: bytemuck::bytes_of(&trans_pc).to_vec(),
                groups: [trans_pc.width.div_ceil(8), trans_pc.height.div_ceil(8), 1],
            },
            false,
        );

        // 1B. Hillaire Multi-Scattering LUT (32 × 32)
        let ms_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            atmosphere_bda: atmo_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: 0,
            skyview_s: 0,
            out_slot_u: rdg.image_info(ms_id).storage_slot,
            width: rdg.image_info(ms_id).extent.width,
            height: rdg.image_info(ms_id).extent.height,
        };
        rdg.add_pass_full(
            "SkyAtmosphereMultiScatterLut",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(trans_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(ms_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_multiscatter,
                push_constants: bytemuck::bytes_of(&ms_pc).to_vec(),
                groups: [ms_pc.width.div_ceil(8), ms_pc.height.div_ceil(8), 1],
            },
            false,
        );

        // 1C. Physical SkyView LUT (192 × 108)
        let sv_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            atmosphere_bda: atmo_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: 0,
            out_slot_u: rdg.image_info(sv_id).storage_slot,
            width: rdg.image_info(sv_id).extent.width,
            height: rdg.image_info(sv_id).extent.height,
        };
        rdg.add_pass_full(
            "SkyAtmosphereViewLut",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(trans_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(ms_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(sv_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_view,
                push_constants: bytemuck::bytes_of(&sv_pc).to_vec(),
                groups: [sv_pc.width.div_ceil(8), sv_pc.height.div_ceil(8), 1],
            },
            false,
        );

        // 1D. Camera-Frustum 3D Aerial Perspective LUT (`32×32×32` packed as `1024×32` atlas!)
        let aer_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            atmosphere_bda: atmo_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: 0,
            out_slot_u: rdg.image_info(aer_id).storage_slot,
            width: rdg.image_info(aer_id).extent.width,
            height: rdg.image_info(aer_id).extent.height,
        };
        rdg.add_pass_full(
            "SkyAtmosphereAerialPerspectiveLut",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(trans_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(ms_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(aer_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_aerial,
                push_constants: bytemuck::bytes_of(&aer_pc).to_vec(),
                groups: [aer_pc.width.div_ceil(8), aer_pc.height.div_ceil(8), 1],
            },
            false,
        );

        // 1E. Real-Time SkyLight L2 SH Irradiance Integration (`sky_sh_buf`, 1 WG, tracked by RDG!)
        let sh_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            atmosphere_bda: atmo_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: rdg.image_info(sv_id).sampled_slot,
            out_slot_u: 0,
            width: 64,
            height: 1,
        };
        rdg.add_pass_full(
            "RealTimeSkyLightSHPass",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(trans_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(sv_id, RdgUsage::ShaderSampledRead),
            ],
            vec![(sky_sh_buf, RdgBufferUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_ibl_sh,
                push_constants: bytemuck::bytes_of(&sh_pc).to_vec(),
                groups: [1, 1, 1],
            },
            false,
        );

        // 1F. Time-Sliced 4-Band Octahedral GGX Specular SkyLight Prefilter (`256×64`, 1 band / frame!)
        let pref_pc = SkyLutPush {
            camera_bda: cam_bda,
            sky_sh_bda,
            atmosphere_bda: atmo_bda,
            transmittance_s: rdg.image_info(trans_id).sampled_slot,
            multiscatter_s: rdg.image_info(ms_id).sampled_slot,
            skyview_s: rdg.image_info(sv_id).sampled_slot,
            out_slot_u: rdg.image_info(pref_id).storage_slot,
            width: rdg.image_info(pref_id).extent.width,
            height: rdg.image_info(pref_id).extent.height,
        };
        rdg.add_pass_full(
            "RealTimeSkyLightPrefilterPass",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(sv_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(pref_id, RdgUsage::ComputeStorageReadWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_ibl_prefilter,
                push_constants: bytemuck::bytes_of(&pref_pc).to_vec(),
                groups: [pref_pc.width.div_ceil(8), pref_pc.height.div_ceil(8), 1],
            },
            false,
        );

        // 2A. Half-Res Short-Range GTAO + Bent Normal (`gtao_raw`, reads `vis64_buf` directly — zero HiZ barrier!)
        let gtao_pc = GtaoPush {
            camera_bda: cam_bda,
            vis64_bda,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            in_gtao_slot: 0,
            out_gtao_slot: rdg.image_info(gtao_raw_id).storage_slot,
            half_w,
            half_h,
            full_w: w,
            full_h: h,
            _pad0: 0,
        };
        rdg.add_pass_full(
            "HalfResHzbGtaoPass",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(nrm_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(gtao_raw_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![(vis64_buf, RdgBufferUsage::ComputeStorageRead)],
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
        rdg.add_pass_full(
            "HalfResGtaoBilateralBlurPass",
            RdgQueue::AsyncCompute,
            vec![
                RdgImageAccess::all(nrm_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(gtao_raw_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(gtao_filt_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![(vis64_buf, RdgBufferUsage::ComputeStorageRead)],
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
        rdg.add_pass_full(
            "ClusteredLightGridCullPass",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(light_grid_buf, RdgBufferUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.light_grid_cull,
                push_constants: bytemuck::bytes_of(&lg_pc).to_vec(),
                groups: engine_render_core::layout::LIGHT_GRID,
            },
            false,
        );

        // 4. Physical Direct & Indirect Lighting (Graphics Join — consumes ShadowMask + AsyncCompute outputs!)
        let mega = env.config.options.direct == engine_render_core::modules::DirectMode::Mega;
        let tlas = env.gpu_scene.rays.tlas;
        let mut images = vec![
            RdgImageAccess::all(alb_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(nrm_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(gtao_filt_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(pref_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(dir_id, RdgUsage::ComputeStorageWrite),
            RdgImageAccess::all(ind_id, RdgUsage::ComputeStorageWrite),
        ];
        if env.config.enable_shadows {
            images.push(RdgImageAccess::all(smask_id, RdgUsage::ShaderSampledRead));
        }
        let mut buffers = vec![
            (vis64_buf, RdgBufferUsage::ComputeStorageRead),
            (sky_sh_buf, RdgBufferUsage::ComputeStorageRead),
            (light_grid_buf, RdgBufferUsage::ComputeStorageRead),
        ];
        let mut guide = [0; 2];
        if mega {
            let names = ["VisibleLightsA", "VisibleLightsB"];
            let ping = env.snapshot.frame_index as usize & 1;
            let bytes = u64::from(w.div_ceil(8)) * u64::from(h.div_ceil(8)) * 8;
            let old = env.compute_buffer(rdg, names[ping ^ 1], bytes)?;
            let new = env.compute_buffer(rdg, names[ping], bytes)?;
            if old.fresh {
                old.clear(rdg, "MegaLightsInitGuide");
            }
            buffers.push((old.id, RdgBufferUsage::ComputeStorageRead));
            buffers.push((new.id, RdgBufferUsage::ComputeStorageWrite));
            rdg.mark_external_buffer_output(new.id);
            guide = [old.address, new.address];
        }
        let pc = LightingPush {
            guide,
            tlas,
            samples: if mega { 4 } else { 0 },
            shadows: u32::from(env.config.enable_shadows),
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

        rdg.add_pass_full(
            if mega {
                "MegaLightsDirect"
            } else {
                "ClusteredDirect"
            },
            RdgQueue::Graphics,
            images,
            buffers,
            RdgPassKind::Compute {
                pipeline: if tlas != 0 {
                    env.gpu_scene.pipelines.lighting_rt
                } else {
                    env.gpu_scene.pipelines.lighting_direct
                },
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        rdg.mark_external_output_with_usage(pref_id, RdgUsage::ShaderSampledRead);
        Ok(())
    }
}
