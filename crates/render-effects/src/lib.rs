//! Modular Atmosphere, 24-Hour Celestial Sky Dome & Aerial Perspective Effects (`RenderModule`).

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard, RenderModule, RenderStage,
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct EffectsPush {
    camera_bda: u64,
    resolved_lighting_slot: u32,
    gbuf_pos_slot: u32,
    gbuf_normal_slot: u32,
    out_hdr_slot: u32,
    width: u32,
    height: u32,
    enable_aerial_fog: u32,
    _pad0: u32,
}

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
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let res_id = bb.resolved_lighting.expect("resolved_lighting registered");
        let pos_id = bb.gbuf_pos.expect("gbuf_pos registered");
        let nrm_id = bb.gbuf_normal.expect("gbuf_normal registered");
        let hdr_id = bb.hdr_color.expect("hdr_color registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        let pc = EffectsPush {
            camera_bda: env.gpu_scene.frame_bufs[slot].camera_buf.device_address,
            resolved_lighting_slot: rdg.image_info(res_id).sampled_slot,
            gbuf_pos_slot: rdg.image_info(pos_id).sampled_slot,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            out_hdr_slot: rdg.image_info(hdr_id).storage_slot,
            width: w,
            height: h,
            enable_aerial_fog: if !env.config.enable_aerial_fog {
                0
            } else if env.config.alpine_atmosphere {
                2
            } else {
                1
            },
            _pad0: 0,
        };

        rdg.add_pass(
            "CelestialSkyAndAerialFogPass",
            vec![
                (res_id, RdgUsage::ShaderSampledRead),
                (pos_id, RdgUsage::ShaderSampledRead),
                (nrm_id, RdgUsage::ShaderSampledRead),
                (hdr_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.sky_effects,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
