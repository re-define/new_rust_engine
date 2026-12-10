//! Modular Post-Processing Stage (`PostProcessStage`):
//! 1. **64-Bin Log-Luminance Histogram Auto-Exposure** (`auto_exposure.slang`: outlier-trimmed smooth eye adaptation!)
//! 2. **6-Level Dual-Kawase / Karis-Average HDR Bloom Pyramid** (`bloom_pass.slang`: zero firefly artifacts!)
//! 3. **Ping-Pong Catmull-Rom TAA** (with **Analytic Sky Camera-Rotation Motion Vectors**!) + **CAS** + **ACES Filmic**!

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    PostProcessStage, RdgBuilder, RdgPassKind, RdgUsage, RenderBlackboard, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{BufferBarrierDesc, MAX_FRAMES_IN_FLIGHT, vk};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ExposurePush {
    camera_bda: u64,
    exposure_bda: u64,
    hdr_slot: u32,
    width: u32,
    height: u32,
    delta_time: f32,
}
const _: () = assert!(std::mem::size_of::<ExposurePush>() == 32);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BloomPush {
    src_slot: u32,
    add_slot: u32,
    dst_slot: u32,
    dst_w: u32,
    dst_h: u32,
    threshold: f32,
    knee: f32,
    blend_weight: f32,
}
const _: () = assert!(std::mem::size_of::<BloomPush>() == 32);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct PostPush {
    camera_bda: u64,
    exposure_bda: u64,
    hdr_slot: u32,
    bloom_slot: u32,
    history_slot: u32,
    motion_slot: u32,
    out_history_slot: u32,
    out_ldr_slot: u32,
    width: u32,
    height: u32,
    enable_taa: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<PostPush>() == 56);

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
        let bloom_ids = [
            bb.bloom_mips[0].expect("bloom_mip 0 registered"),
            bb.bloom_mips[1].expect("bloom_mip 1 registered"),
            bb.bloom_mips[2].expect("bloom_mip 2 registered"),
            bb.bloom_mips[3].expect("bloom_mip 3 registered"),
            bb.bloom_mips[4].expect("bloom_mip 4 registered"),
            bb.bloom_mips[5].expect("bloom_mip 5 registered"),
        ];

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let cam_bda = env.gpu_scene.frame_bufs[slot].camera_buf.device_address;
        let exp_bda = env.gpu_scene.exposure_buf.device_address;
        let exp_handle = env.gpu_scene.exposure_buf.handle;
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        // 1A. 64-Bin Log-Luminance Histogram Reduction (`hdr_color` at half-res stride -> ~0.015 ms!)
        rdg.add_pass(
            "PreAutoExposureBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: exp_handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                }],
            },
            true,
        );
        let exp_pc = ExposurePush {
            camera_bda: cam_bda,
            exposure_bda: exp_bda,
            hdr_slot: rdg.image_info(hdr_id).sampled_slot,
            width: w,
            height: h,
            delta_time: 1.0 / 60.0,
        };
        rdg.add_pass(
            "AutoExposureHistogramPass",
            vec![(hdr_id, RdgUsage::ShaderSampledRead)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.auto_exposure_hist,
                push_constants: bytemuck::bytes_of(&exp_pc).to_vec(),
                groups: [w.div_ceil(32), h.div_ceil(32), 1],
            },
            true,
        );
        rdg.add_pass(
            "AutoExposureHistToAdaptBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: exp_handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                }],
            },
            true,
        );
        // 1B. Outlier-Trimmed Smooth Eye Adaptation (`cs_adapt`, 1 WG!)
        rdg.add_pass(
            "AutoExposureAdaptPass",
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.auto_exposure_adapt,
                push_constants: bytemuck::bytes_of(&exp_pc).to_vec(),
                groups: [1, 1, 1],
            },
            true,
        );
        rdg.add_pass(
            "AutoExposureReadyBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![BufferBarrierDesc {
                    buffer: exp_handle,
                    offset: 0,
                    size: vk::WHOLE_SIZE,
                    src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                    dst_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_STORAGE_READ,
                }],
            },
            true,
        );

        // 2A. 6-Level Dual-Kawase Bloom Pyramid — Mip 0: 13-Tap Karis-Weighted Soft-Knee Prefilter
        let m0_ext = rdg.image_info(bloom_ids[0]).extent;
        let pre_pc = BloomPush {
            src_slot: rdg.image_info(hdr_id).sampled_slot,
            add_slot: u32::MAX,
            dst_slot: rdg.image_info(bloom_ids[0]).storage_slot,
            dst_w: m0_ext.width,
            dst_h: m0_ext.height,
            threshold: 1.15,
            knee: 0.65,
            blend_weight: 1.0,
        };
        rdg.add_pass(
            "BloomPrefilterDownMip0",
            vec![
                (hdr_id, RdgUsage::ShaderSampledRead),
                (bloom_ids[0], RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.bloom_prefilter,
                push_constants: bytemuck::bytes_of(&pre_pc).to_vec(),
                groups: [m0_ext.width.div_ceil(8), m0_ext.height.div_ceil(8), 1],
            },
            false,
        );

        // 2B. Downsample Chain: Mip 0 -> 1 -> 2 -> 3 -> 4 -> 5
        const DOWN_NAMES: [&str; 5] = [
            "BloomDownMip1",
            "BloomDownMip2",
            "BloomDownMip3",
            "BloomDownMip4",
            "BloomDownMip5",
        ];
        for lvl in 1..6usize {
            let dst_ext = rdg.image_info(bloom_ids[lvl]).extent;
            let down_pc = BloomPush {
                src_slot: rdg.image_info(bloom_ids[lvl - 1]).sampled_slot,
                add_slot: u32::MAX,
                dst_slot: rdg.image_info(bloom_ids[lvl]).storage_slot,
                dst_w: dst_ext.width,
                dst_h: dst_ext.height,
                threshold: 0.0,
                knee: 0.0,
                blend_weight: 1.0,
            };
            rdg.add_pass(
                DOWN_NAMES[lvl - 1],
                vec![
                    (bloom_ids[lvl - 1], RdgUsage::ShaderSampledRead),
                    (bloom_ids[lvl], RdgUsage::ComputeStorageWrite),
                ],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.bloom_down,
                    push_constants: bytemuck::bytes_of(&down_pc).to_vec(),
                    groups: [dst_ext.width.div_ceil(8), dst_ext.height.div_ceil(8), 1],
                },
                false,
            );
        }

        // 2C. Dual-Kawase 9-Tap Additive Upsample Chain: Mip 5 -> 4 -> 3 -> 2 -> 1 -> 0
        const UP_NAMES: [&str; 5] = [
            "BloomUpMip4",
            "BloomUpMip3",
            "BloomUpMip2",
            "BloomUpMip1",
            "BloomUpMip0",
        ];
        const UP_WEIGHTS: [f32; 5] = [0.85, 0.85, 0.80, 0.75, 0.70];
        for step in 0..5usize {
            let src_lvl = 5 - step;
            let dst_lvl = 4 - step;
            let dst_ext = rdg.image_info(bloom_ids[dst_lvl]).extent;
            let up_pc = BloomPush {
                src_slot: rdg.image_info(bloom_ids[src_lvl]).sampled_slot,
                add_slot: u32::MAX,
                dst_slot: rdg.image_info(bloom_ids[dst_lvl]).storage_slot,
                dst_w: dst_ext.width,
                dst_h: dst_ext.height,
                threshold: 0.0,
                knee: 0.0,
                blend_weight: UP_WEIGHTS[step],
            };
            rdg.add_pass(
                UP_NAMES[step],
                vec![
                    (bloom_ids[src_lvl], RdgUsage::ShaderSampledRead),
                    (bloom_ids[dst_lvl], RdgUsage::ComputeStorageReadWrite),
                ],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.bloom_up,
                    push_constants: bytemuck::bytes_of(&up_pc).to_vec(),
                    groups: [dst_ext.width.div_ceil(8), dst_ext.height.div_ceil(8), 1],
                },
                false,
            );
        }

        // 3. Final TAA (Analytic Sky Motion Vectors) + Dual-Kawase Bloom + Auto-Exposure + CAS + ACES!
        let pc = PostPush {
            camera_bda: cam_bda,
            exposure_bda: exp_bda,
            hdr_slot: rdg.image_info(hdr_id).sampled_slot,
            bloom_slot: rdg.image_info(bloom_ids[0]).sampled_slot,
            history_slot: rdg.image_info(hist_prev).sampled_slot,
            motion_slot: rdg.image_info(mot_id).sampled_slot,
            out_history_slot: rdg.image_info(hist_next).storage_slot,
            out_ldr_slot: rdg.image_info(ldr_id).storage_slot,
            width: w,
            height: h,
            enable_taa: if env.config.enable_taa { 1 } else { 0 },
            _pad0: 0,
        };

        rdg.add_pass(
            "TaaBloomAcesPostPass",
            vec![
                (hdr_id, RdgUsage::ShaderSampledRead),
                (bloom_ids[0], RdgUsage::ShaderSampledRead),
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
