//! Modular Hot-Switchable Denoiser (`DenoiserBackend`).
//! Supports edge-stopping 3×3 À-trous indirect filtering (`RelaxAtrous`) and zero-overhead
//! `Off` pass-through, consuming slim 16 B/px Octahedral Normal + canonical `vis64_buf` depth!

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DenoiserBackend, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue,
    RdgUsage, RenderBlackboard, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DenoisePush {
    camera_bda: u64,
    vis64_bda: u64,
    in_direct_slot: u32,
    in_indirect_slot: u32,
    gbuf_normal_slot: u32,
    out_resolved_slot: u32,
    width: u32,
    height: u32,
    mode: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<DenoisePush>() == 48);

pub struct RelaxAtrousDenoiser;

impl DenoiserBackend for RelaxAtrousDenoiser {
    fn name(&self) -> &'static str {
        "render-denoise::RelaxAtrousDenoiser"
    }

    fn build_denoise_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let dir_id = bb.raw_direct.expect("raw_direct registered");
        let ind_id = bb.raw_indirect.expect("raw_indirect registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");
        let out_id = bb.resolved_lighting.expect("resolved_lighting registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        let pc = DenoisePush {
            camera_bda: env.gpu_scene.frame_bufs[slot].camera_buf.device_address,
            vis64_bda: env.gpu_scene.targets.vis64_buf.device_address,
            in_direct_slot: rdg.image_info(dir_id).sampled_slot,
            in_indirect_slot: rdg.image_info(ind_id).sampled_slot,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            out_resolved_slot: rdg.image_info(out_id).storage_slot,
            width: w,
            height: h,
            mode: env.config.denoise_mode as u32,
            _pad0: 0,
        };

        let vis64_buf = rdg.track_buffer(env.gpu_scene.targets.vis64_buf.handle);
        rdg.add_system(
            "DenoiseAtrousPass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(dir_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(ind_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(nrm_id, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(out_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![(vis64_buf, RdgBufferUsage::ComputeStorageRead)],
            GpuCommand::Compute {
                pipeline: env.gpu_scene.pipelines.denoise_atrous,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
