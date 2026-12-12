//! Modular Post-Processing Stage (`PostProcessStage`, aligned to official UE 5.7 `PostProcessing.cpp` order):
//! 1. **Ping-Pong Catmull-Rom TAA** in UE 5.7 Perceptual GCS (`c/(c+0.17)`) with **Analytic Sky Camera-Rotation Motion Vectors**
//!    & **Thin-Geometry Stationary History Relaxation** -> writes temporally stable Post-TAA HDR (`taa_history_next`)!
//! 2. **64-Bin Log-Luminance Histogram Auto-Exposure** (`auto_exposure.slang` on Post-TAA HDR -> zero micro-exposure flicker!)
//! 3. **6-Level Dual-Kawase / Karis-Average HDR Bloom Pyramid** (`bloom_pass.slang` on Post-TAA HDR -> zero window/glint bloom pulse!)
//! 4. **Post-TAA Contrast Adaptive Sharpening (CAS) + Bloom Composite + ACES Filmic** -> sRGB LDR!

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    PostProcessStage, RdgBufferUsage, RdgBuilder, RdgImageAccess, RdgPassKind, RdgQueue, RdgUsage,
    RenderBlackboard, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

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
    dst_slot: u32,
    dst_w: u32,
    dst_h: u32,
    threshold: f32,
    knee: f32,
    blend_weight: f32,
}
const _: () = assert!(std::mem::size_of::<BloomPush>() == 28);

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
        let bloom_id = bb.bloom_pyramid.expect("bloom_pyramid registered");
        let bloom_mip_s = bb.bloom_mip_slots_s;
        let bloom_mip_u = bb.bloom_mip_slots_u;
        let bloom = rdg.image_info(bloom_id);
        let levels = bloom.mip_levels as usize;
        anyhow::ensure!(
            (1..=bloom_mip_s.len()).contains(&levels),
            "invalid bloom mip count {levels}"
        );
        let bloom_m0_ext = bloom.extent;
        let mip_extent = |lvl: usize| {
            (
                (bloom_m0_ext.width >> lvl).max(1),
                (bloom_m0_ext.height >> lvl).max(1),
            )
        };

        let slot = env.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let cam_bda = env.gpu_scene.frame_bufs[slot].camera_buf.device_address;
        let exp_bda = env.gpu_scene.exposure_buf.device_address;
        let exp_buf = rdg.track_buffer(env.gpu_scene.exposure_buf.handle);
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        // 1. Pre-Bloom TAA Resolve (`cs_taa`): writes temporally stable Post-TAA HDR into `taa_history_next`!
        let taa_pc = PostPush {
            camera_bda: cam_bda,
            exposure_bda: exp_bda,
            hdr_slot: rdg.image_info(hdr_id).sampled_slot,
            bloom_slot: 0,
            history_slot: rdg.image_info(hist_prev).sampled_slot,
            motion_slot: rdg.image_info(mot_id).sampled_slot,
            out_history_slot: rdg.image_info(hist_next).storage_slot,
            out_ldr_slot: 0,
            width: w,
            height: h,
            enable_taa: if env.config.enable_taa { 1 } else { 0 },
            _pad0: 0,
        };
        rdg.add_pass(
            "TaaResolvePass",
            vec![
                (hdr_id, RdgUsage::ShaderSampledRead),
                (hist_prev, RdgUsage::ShaderSampledRead),
                (mot_id, RdgUsage::ShaderSampledRead),
                (hist_next, RdgUsage::ComputeStorageWrite),
            ],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.post_taa_aces,
                push_constants: bytemuck::bytes_of(&taa_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );

        let post_taa_hdr_slot = rdg.image_info(hist_next).sampled_slot;

        // 2A. 64-Bin Log-Luminance Histogram Reduction on Post-TAA HDR (`hist_next`, automatic RDG buffer sync!)
        let exp_pc = ExposurePush {
            camera_bda: cam_bda,
            exposure_bda: exp_bda,
            hdr_slot: post_taa_hdr_slot,
            width: w,
            height: h,
            delta_time: env.snapshot.delta_time_s.clamp(1.0e-4, 0.1),
        };
        rdg.add_pass_full(
            "AutoExposureHistogramPass",
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead)],
            vec![(exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.auto_exposure_hist,
                push_constants: bytemuck::bytes_of(&exp_pc).to_vec(),
                groups: [w.div_ceil(32), h.div_ceil(32), 1],
            },
            false,
        );
        // 2B. Outlier-Trimmed Smooth Eye Adaptation (`cs_adapt`, 1 WG — kept live via `exp_buf` dependency!)
        rdg.add_pass_full(
            "AutoExposureAdaptPass",
            RdgQueue::Graphics,
            vec![],
            vec![(exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.auto_exposure_adapt,
                push_constants: bytemuck::bytes_of(&exp_pc).to_vec(),
                groups: [1, 1, 1],
            },
            false,
        );

        // 3A. Single 6-Mip Dual-Kawase Bloom Pyramid with Per-Mip RDG Subresource Tracking!
        let (m0_w, m0_h) = mip_extent(0);
        let pre_pc = BloomPush {
            src_slot: post_taa_hdr_slot,
            dst_slot: bloom_mip_u[0],
            dst_w: m0_w,
            dst_h: m0_h,
            threshold: 1.15,
            knee: 0.65,
            blend_weight: 1.0,
        };
        rdg.add_pass_full(
            "BloomPrefilterDownMip0",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead),
                RdgImageAccess::mip(bloom_id, 0, RdgUsage::ComputeStorageWrite),
            ],
            vec![],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.bloom_prefilter,
                push_constants: bytemuck::bytes_of(&pre_pc).to_vec(),
                groups: [m0_w.div_ceil(8), m0_h.div_ceil(8), 1],
            },
            false,
        );

        // The number of valid levels depends on the allocated image extent.
        const DOWN_NAMES: [&str; 5] = [
            "BloomDownMip1",
            "BloomDownMip2",
            "BloomDownMip3",
            "BloomDownMip4",
            "BloomDownMip5",
        ];
        for lvl in 1..levels {
            let (dst_w, dst_h) = mip_extent(lvl);
            let down_pc = BloomPush {
                src_slot: bloom_mip_s[lvl - 1],
                dst_slot: bloom_mip_u[lvl],
                dst_w,
                dst_h,
                threshold: 0.0,
                knee: 0.0,
                blend_weight: 1.0,
            };
            rdg.add_pass_full(
                DOWN_NAMES[lvl - 1],
                RdgQueue::Graphics,
                vec![
                    RdgImageAccess::mip(bloom_id, (lvl - 1) as u32, RdgUsage::ShaderSampledRead),
                    RdgImageAccess::mip(bloom_id, lvl as u32, RdgUsage::ComputeStorageWrite),
                ],
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.bloom_down,
                    push_constants: bytemuck::bytes_of(&down_pc).to_vec(),
                    groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                },
                false,
            );
        }

        // Match the upsample weights to the destination mip on short pyramids.
        const UP_NAMES: [&str; 5] = [
            "BloomUpMip4",
            "BloomUpMip3",
            "BloomUpMip2",
            "BloomUpMip1",
            "BloomUpMip0",
        ];
        const UP_WEIGHTS: [f32; 5] = [0.85, 0.85, 0.80, 0.75, 0.70];
        for src_lvl in (1..levels).rev() {
            let dst_lvl = src_lvl - 1;
            let step = UP_NAMES.len() - src_lvl;
            let (dst_w, dst_h) = mip_extent(dst_lvl);
            let up_pc = BloomPush {
                src_slot: bloom_mip_s[src_lvl],
                dst_slot: bloom_mip_u[dst_lvl],
                dst_w,
                dst_h,
                threshold: 0.0,
                knee: 0.0,
                blend_weight: UP_WEIGHTS[step],
            };
            rdg.add_pass_full(
                UP_NAMES[step],
                RdgQueue::Graphics,
                vec![
                    RdgImageAccess::mip(bloom_id, src_lvl as u32, RdgUsage::ShaderSampledRead),
                    RdgImageAccess::mip(
                        bloom_id,
                        dst_lvl as u32,
                        RdgUsage::ComputeStorageReadWrite,
                    ),
                ],
                vec![],
                RdgPassKind::Compute {
                    pipeline: env.gpu_scene.pipelines.bloom_up,
                    push_constants: bytemuck::bytes_of(&up_pc).to_vec(),
                    groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                },
                false,
            );
        }

        // 4. Final Post-TAA CAS + Dual-Kawase Bloom + Histogram Auto-Exposure + ACES Filmic -> sRGB LDR!
        let tm_pc = PostPush {
            camera_bda: cam_bda,
            exposure_bda: exp_bda,
            hdr_slot: post_taa_hdr_slot,
            bloom_slot: bloom_mip_s[0],
            history_slot: 0,
            motion_slot: 0,
            out_history_slot: 0,
            out_ldr_slot: rdg.image_info(ldr_id).storage_slot,
            width: w,
            height: h,
            enable_taa: if env.config.enable_taa { 1 } else { 0 },
            _pad0: 0,
        };
        rdg.add_pass_full(
            "CasBloomAcesTonemapPass",
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead),
                RdgImageAccess::mip(bloom_id, 0, RdgUsage::ShaderSampledRead),
                RdgImageAccess::all(ldr_id, RdgUsage::ComputeStorageWrite),
            ],
            vec![(exp_buf, RdgBufferUsage::ComputeStorageRead)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.post_tonemap,
                push_constants: bytemuck::bytes_of(&tm_pc).to_vec(),
                groups: [w.div_ceil(8), h.div_ceil(8), 1],
            },
            false,
        );
        rdg.mark_external_output(ldr_id);
        rdg.mark_external_output(hist_next);
        rdg.mark_external_buffer_output(exp_buf);
        Ok(())
    }
}
