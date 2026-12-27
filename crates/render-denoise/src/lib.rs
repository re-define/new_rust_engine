//! Modular Hot-Switchable Denoiser (`RenderSystem`).
//! Supports edge-stopping 3×3 À-trous indirect filtering (`RelaxAtrous`) and zero-overhead
//! `Off` pass-through, consuming slim 16 B/px Octahedral Normal + canonical `vis64_buf` depth!

mod pipelines;
mod schedule;
pub use schedule::{add_diffuse_filter, add_reflection_filter, add_shadow_filter};
mod temporal;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use temporal::Temporal;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DenoisePush {
    camera_bda: u64,
    vis64_bda: u64,
    environment: u64,
    in_direct_slot: u32,
    in_indirect_slot: u32,
    gbuf_normal_slot: u32,
    out_resolved_slot: u32,
    width: u32,
    height: u32,
    mode: u32,
    albedo: u32,
}
engine_render_core::assert_push_abi!(DenoisePush => pipelines::shaders::DENOISE_ATROUS_COMP_PUSH_BYTES);

pub(crate) struct RelaxAtrousDenoiser;

impl RenderSystem for RelaxAtrousDenoiser {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let dir_id = bb.raw_direct;
        let ind_id = bb.raw_indirect;
        let nrm_id = bb.gbuf_normal;
        let out_id = bb.resolved_lighting;

        let w = env.gpu_scene.viewport.targets.width;
        let h = env.gpu_scene.viewport.targets.height;

        let specular = bb.slot::<engine_render_core::SkySpecular>();
        let pc = DenoisePush {
            environment: specular.map_or(0, |b| b.0.address),
            camera_bda: env.frame_buffers().camera_buf.device_address,
            vis64_bda: env.gpu_scene.viewport.targets.vis64_buf.device_address,
            in_direct_slot: rdg.image_info(dir_id).sampled_slot,
            in_indirect_slot: rdg.image_info(ind_id).sampled_slot,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            out_resolved_slot: rdg.image_info(out_id).storage_slot,
            width: w,
            height: h,
            mode: env.config.denoiser() as u32,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
        };

        let vis64_buf = rdg.track_buffer(env.gpu_scene.viewport.targets.vis64_buf.handle);
        let mut buffers = vec![(vis64_buf, RdgBufferUsage::ComputeStorageRead)];
        if let Some(b) = specular {
            buffers.push((b.0.id, RdgBufferUsage::ComputeStorageRead));
        }
        let pipes = pipelines::DenoisePipelines::get(env)?;
        rdg.add_system(
            "DenoiseAtrousPass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(dir_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(ind_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(nrm_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_albedo, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(out_id, RdgUsage::ComputeStorageWrite),
            ],
            buffers,
            GpuCommand::compute(pipes.denoise_atrous, &pc, [w.div_ceil(8), h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }
}
