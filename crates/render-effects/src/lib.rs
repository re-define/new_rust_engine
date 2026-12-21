//! Modular Physical SkyAtmosphere, 3D Aerial Perspective & 160×90×64 Froxel Volumetric Fog (`RenderSystem`).

mod particles;
mod pipelines;
mod reflections;
mod schedule;
pub use schedule::{
    add_atmosphere, add_fog_systems, add_particle_systems, add_reflection_trace,
    add_surface_composition,
};
mod transmission;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderRequests, RenderSystem,
};
use particles::{ParticleStage, WorldScatter};
use pipelines::EffectsPipelines;
use reflections::Reflections;
use transmission::Transmission;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct VolFogPush {
    cutouts: u64,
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
const _: () = assert!(std::mem::size_of::<VolFogPush>() == 80);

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

pub(crate) enum Atmosphere {
    FogInject,
    FogIntegrate,
    Composite,
}

impl RenderSystem for Atmosphere {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if matches!(self, Self::FogInject) && r.config.fog_enabled() {
            r.camera_light_grid();
        }
    }
    fn is_enabled(&self, env: &RenderContext) -> bool {
        matches!(self, Self::Composite) || env.config.fog_enabled()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let res_id = bb.resolved_lighting;
        let hdr_id = bb.hdr_color;
        let sky = engine_render_core::SkyState::bind_frame(env.gpu_scene, rdg, bb)?;
        let sv_id = sky.view;
        let aer_id = sky.aerial;
        let vf_raw_id = bb.vol_fog_raw;
        let vf_int_id = bb.vol_fog_integrated;

        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let atmo_bda = fb.atmosphere_buf.device_address;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        use engine_render_core::layout::{FOG_ATLAS_SIDE, FOG_TILE};
        let pipes = EffectsPipelines::get(env)?;
        let [gx, gy] = FOG_TILE.map(|d| d.div_ceil(8));
        match self {
            Self::FogInject => {
                let sky_sh_buf = rdg.track_buffer(sky.sky_sh_handle);
                let tlas = env.gpu_scene.rays.primary();
                let vsm_res = if env.config.shadows_enabled() && tlas == 0 {
                    bb.get_custom::<engine_render_core::VsmResources>().copied()
                } else {
                    None
                };
                let mut images = vec![RdgImageAccess::all(
                    vf_raw_id,
                    RdgUsage::ComputeStorageWrite,
                )];
                let mut buffers = vec![(sky_sh_buf, RdgBufferUsage::ComputeStorageRead)];
                let light_grid_bda = bb.read_light_grid(&mut buffers)?;
                env.read_clouds(bb, &mut images);
                let (vsm_mapping_bda, vsm_pool_slot) = if let Some(vr) = vsm_res {
                    images.push(RdgImageAccess::all(vr.pool, RdgUsage::ShaderSampledRead));
                    let vsm_mapping_buf = rdg.track_buffer(vr.mapping_buf);
                    buffers.push((vsm_mapping_buf, RdgBufferUsage::ComputeStorageRead));
                    (vr.mapping_bda, rdg.image_info(vr.pool).sampled_slot)
                } else {
                    (0, 0)
                };
                let vf_inj_pc = VolFogPush {
                    cutouts: if tlas != 0 {
                        env.shadow_reads(rdg, &mut buffers)
                    } else {
                        0
                    },
                    camera_bda: cam_bda,
                    lights_bda: fb.lights_buf.device_address,
                    light_grid_bda,
                    vsm_frame_bda: if vsm_res.is_some() {
                        fb.vsm_frame_buf.device_address
                    } else {
                        tlas
                    },
                    vsm_mapping_bda,
                    sky_sh_bda: sky.sky_sh_bda,
                    atmosphere_bda: atmo_bda,
                    vsm_pool_slot,
                    in_fog_slot: 0,
                    out_fog_slot: rdg.image_info(vf_raw_id).storage_slot,
                    _pad0: 0,
                };
                rdg.add_system(
                    "VolumetricFogInjectPass",
                    RdgQueue::AsyncCompute,
                    images,
                    buffers,
                    DispatchSize::Groups([gx, gy, FOG_ATLAS_SIDE * FOG_ATLAS_SIDE]).command(
                        if tlas != 0 {
                            pipes.fog_rt
                        } else {
                            pipes.vol_fog_inject
                        },
                        &vf_inj_pc,
                        tlas != 0,
                    ),
                    false,
                );
            }
            Self::FogIntegrate => {
                let vf_int_pc = VolFogPush {
                    in_fog_slot: rdg.image_info(vf_raw_id).sampled_slot,
                    out_fog_slot: rdg.image_info(vf_int_id).storage_slot,
                    ..VolFogPush::zeroed()
                };
                rdg.add_system(
                    "VolumetricFogIntegratePass",
                    RdgQueue::AsyncCompute,
                    vec![
                        RdgImageAccess::all(vf_raw_id, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::all(vf_int_id, RdgUsage::ComputeStorageWrite),
                    ],
                    vec![],
                    GpuCommand::compute(pipes.vol_fog_integrate, &vf_int_pc, [gx, gy, 1]),
                    false,
                );
            }
            Self::Composite => {
                let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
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

                let mut images = vec![
                    RdgImageAccess::all(res_id, RdgUsage::ShaderSampledRead),
                    RdgImageAccess::all(sv_id, RdgUsage::ShaderSampledRead),
                    RdgImageAccess::all(hdr_id, RdgUsage::ComputeStorageWrite),
                ];
                images.push(RdgImageAccess::all(aer_id, RdgUsage::ShaderSampledRead));
                if env.config.fog_enabled() {
                    images.push(RdgImageAccess::all(vf_int_id, RdgUsage::ShaderSampledRead));
                }
                env.read_clouds(bb, &mut images);
                let sh = rdg.track_buffer(sky.sky_sh_handle);
                rdg.add_system(
                    "AtmosphereComposite",
                    RdgQueue::Graphics,
                    images,
                    vec![
                        (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                        (sh, RdgBufferUsage::ComputeStorageRead),
                    ],
                    GpuCommand::compute(pipes.sky_effects, &pc, [w.div_ceil(8), h.div_ceil(8), 1]),
                    false,
                );
            }
        }
        Ok(())
    }
}
