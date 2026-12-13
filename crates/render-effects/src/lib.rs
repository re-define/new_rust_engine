//! Modular Physical SkyAtmosphere, 3D Aerial Perspective & 160×90×64 Froxel Volumetric Fog (`RenderModule`).

mod particles;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderModule, RenderStage, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;
pub use particles::{ParticleSystem, PcgPoints, WorldScatter};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VolFogPush {
    camera_bda: u64,
    lights_bda: u64,
    light_grid_bda: u64,
    vsm_frame_bda: u64,
    vsm_mapping_bda: u64,
    sky_sh_bda: u64,
    atmosphere_bda: u64,
    vsm_pool_slot: u32,
    in_fog_slot: u32,
    out_fog_slot: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<VolFogPush>() == 72);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct EffectsPush {
    camera_bda: u64,
    vis64_bda: u64,
    atmosphere_bda: u64,
    resolved_lighting_slot: u32,
    sky_view_slot: u32,
    sky_aerial_slot: u32,
    vol_fog_slot: u32,
    out_hdr_slot: u32,
    width: u32,
    height: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<EffectsPush>() == 56);

pub struct AerialSkyEffectsModule;

impl RenderModule for AerialSkyEffectsModule {
    fn name(&self) -> &'static str {
        "render-effects::AerialSkyEffectsModule"
    }

    fn stage(&self) -> RenderStage {
        RenderStage::EffectsAndSky
    }

    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let res_id = bb.resolved_lighting.expect("resolved_lighting registered");
        let hdr_id = bb.hdr_color.expect("hdr_color registered");
        let sv_id = bb.sky_view.expect("sky_view registered");
        let aer_id = bb.sky_aerial.expect("sky_aerial registered");
        let vsm_pool_id = bb.vsm_pool.expect("vsm_pool registered");
        let vf_raw_id = bb.vol_fog_raw.expect("vol_fog_raw registered");
        let vf_int_id = bb
            .vol_fog_integrated
            .expect("vol_fog_integrated registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let cam_bda = fb.camera_buf.device_address;
        let atmo_bda = fb.atmosphere_buf.device_address;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
        let light_grid_buf = rdg.track_buffer(fb.light_grid_buf.handle);
        let vsm_mapping_buf = rdg.track_buffer(env.gpu_scene.vsm_mapping_buf.handle);
        let sky_sh_buf = rdg.track_buffer(env.gpu_scene.sky_sh_buf.handle);

        use engine_render_core::layout::{FOG_ATLAS_SIDE, FOG_TILE};
        let [gx, gy] = FOG_TILE.map(|d| d.div_ceil(8));
        // 1A. `160 × 90 × 64` Froxel Volumetric Fog Scattering & VSM God-Rays Injection!
        let tlas = env.gpu_scene.rays.tlas;
        let vsm = env.config.enable_shadows && tlas == 0;
        let mut images = vec![RdgImageAccess::all(
            vf_raw_id,
            RdgUsage::ComputeStorageWrite,
        )];
        let mut buffers = vec![
            (light_grid_buf, RdgBufferUsage::ComputeStorageRead),
            (sky_sh_buf, RdgBufferUsage::ComputeStorageRead),
        ];
        if vsm {
            images.push(RdgImageAccess::all(
                vsm_pool_id,
                RdgUsage::ShaderSampledRead,
            ));
            buffers.push((vsm_mapping_buf, RdgBufferUsage::ComputeStorageRead));
        }
        let vf_inj_pc = VolFogPush {
            camera_bda: cam_bda,
            lights_bda: fb.lights_buf.device_address,
            light_grid_bda: fb.light_grid_buf.device_address,
            vsm_frame_bda: if vsm {
                fb.vsm_frame_buf.device_address
            } else {
                tlas
            },
            vsm_mapping_bda: env.gpu_scene.vsm_mapping_buf.device_address,
            sky_sh_bda: env.gpu_scene.sky_sh_buf.device_address,
            atmosphere_bda: atmo_bda,
            vsm_pool_slot: rdg.image_info(vsm_pool_id).sampled_slot,
            in_fog_slot: 0,
            out_fog_slot: rdg.image_info(vf_raw_id).storage_slot,
            _pad0: 0,
        };
        rdg.add_system(
            "VolumetricFogInjectPass",
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::Compute {
                pipeline: if tlas != 0 {
                    env.gpu_scene.pipelines.fog_rt
                } else {
                    env.gpu_scene.pipelines.vol_fog_inject
                },
                push_constants: bytemuck::bytes_of(&vf_inj_pc).to_vec(),
                groups: [gx, gy, FOG_ATLAS_SIDE * FOG_ATLAS_SIDE],
            },
            false,
        );

        // 1B. Front-to-Back Exponential Volumetric Fog Transmittance Integration (`z = 0..63`)!
        let vf_int_pc = VolFogPush {
            in_fog_slot: rdg.image_info(vf_raw_id).sampled_slot,
            out_fog_slot: rdg.image_info(vf_int_id).storage_slot,
            ..vf_inj_pc
        };
        rdg.add_image_system(
            "VolumetricFogIntegratePass",
            vec![
                (vf_raw_id, RdgUsage::ShaderSampledRead),
                (vf_int_id, RdgUsage::ComputeStorageWrite),
            ],
            GpuCommand::Compute {
                pipeline: env.gpu_scene.pipelines.vol_fog_integrate,
                push_constants: bytemuck::bytes_of(&vf_int_pc).to_vec(),
                groups: [gx, gy, 1],
            },
            false,
        );

        // 2. Physical SkyView Dome + 3D Aerial Perspective LUT + Trilinear Froxel Volumetric Fog Composite!
        let pc = EffectsPush {
            camera_bda: cam_bda,
            vis64_bda: env.gpu_scene.targets.vis64_buf.device_address,
            atmosphere_bda: atmo_bda,
            resolved_lighting_slot: rdg.image_info(res_id).sampled_slot,
            sky_view_slot: rdg.image_info(sv_id).sampled_slot,
            sky_aerial_slot: rdg.image_info(aer_id).sampled_slot,
            vol_fog_slot: rdg.image_info(vf_int_id).sampled_slot,
            out_hdr_slot: rdg.image_info(hdr_id).storage_slot,
            width: w,
            height: h,
            _pad0: 0,
        };

        rdg.add_system(
            "PhysicalSkyAndVolumetricFogPass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(res_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(sv_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(aer_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(vf_int_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(hdr_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![(vis64_buf, RdgBufferUsage::ComputeStorageRead)],
            GpuCommand::Compute {
                pipeline: env.gpu_scene.pipelines.sky_effects,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
