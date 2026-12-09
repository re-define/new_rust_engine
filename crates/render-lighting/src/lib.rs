//! Modular Lighting Algorithm (`LightingAlgorithm`).
//! Consumes `RenderBlackboard` GBuffer + `ShadowMaskSlot` + 64B `GpuLight` entities (7 physical kinds)
//! and evaluates Direct PBR/Toon/Foliage/Water lighting + Indirect Sky/Ground GI + IBL.

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    LightingAlgorithm, RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard,
    modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightingPush {
    camera_bda: u64,
    lights_bda: u64,
    gbuf_albedo_slot: u32,
    gbuf_normal_slot: u32,
    gbuf_pos_slot: u32,
    shadow_mask_slot: u32,
    out_direct_slot: u32,
    out_indirect_slot: u32,
    width: u32,
    height: u32,
}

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
        let pos_id = bb.gbuf_pos.expect("gbuf_pos registered");
        let smask_id = bb.shadow_mask.expect("shadow_mask registered");
        let dir_id = bb.raw_direct.expect("raw_direct registered");
        let ind_id = bb.raw_indirect.expect("raw_indirect registered");

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let fb = &env.gpu_scene.frame_bufs[slot];
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        let pc = LightingPush {
            camera_bda: fb.camera_buf.device_address,
            lights_bda: fb.lights_buf.device_address,
            gbuf_albedo_slot: rdg.image_info(alb_id).sampled_slot,
            gbuf_normal_slot: rdg.image_info(nrm_id).sampled_slot,
            gbuf_pos_slot: rdg.image_info(pos_id).sampled_slot,
            shadow_mask_slot: rdg.image_info(smask_id).sampled_slot,
            out_direct_slot: rdg.image_info(dir_id).storage_slot,
            out_indirect_slot: rdg.image_info(ind_id).storage_slot,
            width: w,
            height: h,
        };

        rdg.add_pass(
            "PhysicalDirectAndIndirectLightingPass",
            vec![
                (alb_id, RdgUsage::ShaderSampledRead),
                (nrm_id, RdgUsage::ShaderSampledRead),
                (pos_id, RdgUsage::ShaderSampledRead),
                (smask_id, RdgUsage::ShaderSampledRead),
                (dir_id, RdgUsage::ComputeStorageWrite),
                (ind_id, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.lighting_direct,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
