//! Modular Physical SkyAtmosphere, 3D Aerial Perspective, Reflections, Transmission & Particles (`RenderSystem`).

mod niagara;
mod particles;
mod pipelines;
mod reflections;
mod schedule;
mod transmission;

pub use schedule::{
    add_atmosphere, add_particle_systems, add_reflection_trace, add_surface_composition,
};

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem, SurfaceMode,
};
use pipelines::SkyEffectsPipelines;

/// Common surface-query receiver buffers (`camera`, `vis64`, `surface`) shared by
/// reflection and transmission compute kernels.
pub(crate) fn surface_read_buffers(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
) -> [(RdgBufferId, RdgBufferUsage); 3] {
    let targets = &env.gpu_scene.viewport.targets;
    [
        env.frame_buffers().camera_buf.handle,
        targets.vis64_buf.handle,
        targets.surface_buf.handle,
    ]
    .map(|handle| (rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead))
}

/// Active hardware ray-tracing TLAS address when `mode` selects hybrid surface queries.
pub(crate) fn hybrid_tlas(env: &RenderContext, mode: SurfaceMode) -> u64 {
    if mode == SurfaceMode::Hybrid {
        env.gpu_scene.world.rays.surface()
    } else {
        0
    }
}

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
        let fb = env.frame_buffers();
        let targets = &env.gpu_scene.viewport.targets;
        let (w, h) = (targets.width, targets.height);
        let pipes = SkyEffectsPipelines::get(env)?;

        let pc = EffectsPush {
            camera_bda: fb.camera_buf.device_address,
            vis64_bda: targets.vis64_buf.device_address,
            atmosphere_bda: fb.atmosphere_buf.device_address,
            stylized_bda: fb.stylized_buf.device_address,
            resolved_lighting_slot: rdg.image_info(res_id).sampled_slot,
            sky_view_slot: rdg.image_info(sky.view).sampled_slot,
            sky_aerial_slot: rdg.image_info(sky.aerial).sampled_slot,
            out_hdr_slot: rdg.image_info(hdr_id).storage_slot,
            width: w,
            height: h,
        };

        let mut images = Vec::with_capacity(5);
        images.extend([
            RdgImageAccess::all(res_id, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(sky.view, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(hdr_id, RdgUsage::ComputeStorageWrite),
            RdgImageAccess::all(sky.aerial, RdgUsage::ShaderSampledRead),
        ]);
        env.read_clouds(bb, &mut images);
        let mut buffers = Vec::with_capacity(5);
        buffers.extend(
            [
                fb.camera_buf.handle,
                fb.atmosphere_buf.handle,
                targets.vis64_buf.handle,
                fb.stylized_buf.handle,
            ]
            .map(|handle| (rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead)),
        );
        buffers.push((sky.sky_sh_id, RdgBufferUsage::ComputeStorageRead));
        rdg.add_system(
            "AtmosphereComposite",
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::compute(pipes.sky_effects, &pc, [w.div_ceil(8), h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }
}
