//! Modular Post-Processing Stage (`PostProcessStage`):
//! Ping-Pong Temporal Anti-Aliasing (3×3 Reinhard variance clamping + motion vector reprojection),
//! HDR Emissive Bloom, and ACES Filmic Tone Mapping -> sRGB LDR output.

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    PostProcessStage, RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct PostPush {
    camera_bda: u64,
    hdr_slot: u32,
    history_slot: u32,
    motion_slot: u32,
    out_history_slot: u32,
    out_ldr_slot: u32,
    width: u32,
    height: u32,
    enable_taa: u32,
}

pub struct TaaAndAcesPostStage;

impl PostProcessStage for TaaAndAcesPostStage {
    fn name(&self) -> &'static str {
        "render-post::TaaAndAcesPostStage"
    }

    fn order(&self) -> u32 {
        100
    }

    fn build_post_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let hdr_id = bb.hdr_color.expect("hdr_color registered");
        let hist_prev = bb.taa_history_prev.expect("taa_history_prev registered");
        let hist_next = bb.taa_history_next.expect("taa_history_next registered");
        let mot_id = bb.motion_vectors.expect("motion_vectors registered");
        let ldr_id = bb.ldr_output.expect("ldr_output registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        let pc = PostPush {
            camera_bda: env.gpu_scene.frame_bufs[slot].camera_buf.device_address,
            hdr_slot: rdg.image_info(hdr_id).sampled_slot,
            history_slot: rdg.image_info(hist_prev).sampled_slot,
            motion_slot: rdg.image_info(mot_id).sampled_slot,
            out_history_slot: rdg.image_info(hist_next).storage_slot,
            out_ldr_slot: rdg.image_info(ldr_id).storage_slot,
            width: w,
            height: h,
            enable_taa: if env.config.enable_taa { 1 } else { 0 },
        };

        rdg.add_pass(
            "TaaBloomAcesPostPass",
            vec![
                (hdr_id, RdgUsage::ShaderSampledRead),
                (hist_prev, RdgUsage::ShaderSampledRead),
                (mot_id, RdgUsage::ShaderSampledRead),
                (hist_next, RdgUsage::ComputeStorageWrite),
                (ldr_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.post_taa_aces,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        rdg.mark_external_output(ldr_id);
        rdg.mark_external_output(hist_next);
        Ok(())
    }
}
