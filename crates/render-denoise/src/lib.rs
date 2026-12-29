//! Spatial and temporal filters. The diffuse stage also composites HDR lighting
//! when a reconstruction provider owns denoising.

mod pipelines;
mod schedule;
pub use schedule::{add_diffuse_filter, add_reflection_filter, add_shadow_filter};
mod temporal;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DenoiseMode, GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgQueue,
    RdgUsage, RenderBlackboard, RenderContext, RenderSystem, SkySpecular,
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

/// Both temporal kernels and the spatial filter reconstruct receivers via BDA.
fn receiver_buffers(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
) -> [(RdgBufferId, RdgBufferUsage); 2] {
    [
        env.frame_buffers().camera_buf.handle,
        env.gpu_scene.viewport.targets.vis64_buf.handle,
    ]
    .map(|handle| (rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead))
}

impl RenderSystem for RelaxAtrousDenoiser {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let targets = &env.gpu_scene.viewport.targets;
        let (w, h) = (targets.width, targets.height);
        let mode = env.config.denoiser();
        let specular = bb.slot::<SkySpecular>();
        let mut images = Vec::with_capacity(5);
        images.extend(
            [bb.raw_direct, bb.raw_indirect, bb.gbuf_albedo]
                .map(|id| RdgImageAccess::all(id, RdgUsage::ShaderSampledRead)),
        );
        let mut buffers = Vec::with_capacity(3);
        // The uniform pass-through branch does not touch any geometric guides.
        if mode != DenoiseMode::Off {
            images.push(RdgImageAccess::all(
                bb.gbuf_normal,
                RdgUsage::ShaderSampledRead,
            ));
            buffers.extend(receiver_buffers(env, rdg));
        }
        if let Some(b) = specular {
            buffers.push((b.0.id, RdgBufferUsage::ComputeStorageRead));
        }
        images.push(RdgImageAccess::all(
            bb.resolved_lighting,
            RdgUsage::ComputeStorageWrite,
        ));
        let pc = DenoisePush {
            environment: specular.map_or(0, |b| b.0.address),
            camera_bda: env.frame_buffers().camera_buf.device_address,
            vis64_bda: targets.vis64_buf.device_address,
            in_direct_slot: rdg.image_info(bb.raw_direct).sampled_slot,
            in_indirect_slot: rdg.image_info(bb.raw_indirect).sampled_slot,
            gbuf_normal_slot: rdg.image_info(bb.gbuf_normal).sampled_slot,
            out_resolved_slot: rdg.image_info(bb.resolved_lighting).storage_slot,
            width: w,
            height: h,
            mode: mode as u32,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
        };

        let pipes = pipelines::DenoisePipelines::get(env)?;
        rdg.add_system(
            "DenoiseAtrousPass",
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::compute(pipes.denoise_atrous, &pc, [w.div_ceil(8), h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }
}
