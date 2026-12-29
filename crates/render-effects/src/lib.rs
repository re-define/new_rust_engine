//! Modular Physical SkyAtmosphere, 3D Aerial Perspective, Reflections, Transmission & Particles (`RenderSystem`).

mod niagara;
mod particles;
mod pipelines;
mod reflections;
mod schedule;
pub use schedule::{
    add_atmosphere, add_particle_systems, add_reflection_trace, add_surface_composition,
};
mod transmission;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use niagara::NiagaraStage;
use particles::{ParticleStage, WorldScatter};
use pipelines::SkyEffectsPipelines;
use reflections::Reflections;
use transmission::Transmission;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct EffectsPush {
    camera_bda: u64,
    vis64_bda: u64,
    atmosphere_bda: u64,
    stylized_bda: u64,
    resolved_lighting_slot: u32,
    sky_view_slot: u32,
    sky_aerial_slot: u32,
    out_hdr_slot: u32,
    width: u32,
    height: u32,
}
engine_render_core::assert_push_abi!(EffectsPush =>
    pipelines::shaders::SKY_EFFECTS_COMP_PUSH_BYTES,
);

pub(crate) struct Atmosphere;

impl RenderSystem for Atmosphere {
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

        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let atmo_bda = fb.atmosphere_buf.device_address;
        let styl_bda = fb.stylized_buf.device_address;
        let w = env.gpu_scene.viewport.targets.width;
        let h = env.gpu_scene.viewport.targets.height;
        let pipes = SkyEffectsPipelines::get(env)?;

        let vis64_buf = rdg.track_buffer(env.gpu_scene.viewport.targets.vis64_buf.handle);
        let camera = rdg.track_buffer(fb.camera_buf.handle);
        let atmosphere = rdg.track_buffer(fb.atmosphere_buf.handle);
        let styl_buf = rdg.track_buffer(fb.stylized_buf.handle);
        let pc = EffectsPush {
            camera_bda: cam_bda,
            vis64_bda: env.gpu_scene.viewport.targets.vis64_buf.device_address,
            atmosphere_bda: atmo_bda,
            stylized_bda: styl_bda,
            resolved_lighting_slot: rdg.image_info(res_id).sampled_slot,
            sky_view_slot: rdg.image_info(sv_id).sampled_slot,
            sky_aerial_slot: rdg.image_info(aer_id).sampled_slot,
            out_hdr_slot: rdg.image_info(hdr_id).storage_slot,
            width: w,
            height: h,
        };

        let mut images = vec![
            RdgImageAccess::all(res_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(sv_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(hdr_id, RdgUsage::ComputeStorageWrite),
            RdgImageAccess::all(aer_id, RdgUsage::ShaderSampledRead),
        ];
        env.read_clouds(bb, &mut images);
        let sh = sky.sky_sh_id;
        rdg.add_system(
            "AtmosphereComposite",
            RdgQueue::Graphics,
            images,
            vec![
                (camera, RdgBufferUsage::ComputeStorageRead),
                (atmosphere, RdgBufferUsage::ComputeStorageRead),
                (vis64_buf, RdgBufferUsage::ComputeStorageRead),
                (sh, RdgBufferUsage::ComputeStorageRead),
                (styl_buf, RdgBufferUsage::ComputeStorageRead),
            ],
            GpuCommand::compute(pipes.sky_effects, &pc, [w.div_ceil(8), h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }
}
