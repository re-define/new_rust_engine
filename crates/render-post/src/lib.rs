//! Modular Post-Processing Stage (`RenderSystem`, aligned to official UE 5.7 `PostProcessing.cpp` order):
//! 1. **Ping-Pong Catmull-Rom TAA** in UE 5.7 Perceptual GCS (`c/(c+0.17)`) with **Analytic Sky Camera-Rotation Motion Vectors**
//!    & **Thin-Geometry Stationary History Relaxation** -> writes temporally stable Post-TAA HDR (`taa_history_next`)!
//! 2. **64-Bin Log-Luminance Histogram Auto-Exposure** (`auto_exposure.slang` on Post-TAA HDR -> zero micro-exposure flicker!)
//! 3. **6-Level Dual-Kawase / Karis-Average HDR Bloom Pyramid** (`bloom_pass.slang` on Post-TAA HDR -> zero window/glint bloom pulse!)
//! 4. **Post-TAA Contrast Adaptive Sharpening (CAS) + Bloom Composite + ACES Filmic** -> sRGB LDR!

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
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

use engine_render_core::{RenderSystemGraph, SystemSpec as S, blackboard::MAX_BLOOM_MIPS};

const DOWN_NAMES: [&str; MAX_BLOOM_MIPS] = [
    "BloomPrefilterDownMip0",
    "BloomDownMip1",
    "BloomDownMip2",
    "BloomDownMip3",
    "BloomDownMip4",
    "BloomDownMip5",
];
const UP_NAMES: [&str; MAX_BLOOM_MIPS - 1] = [
    "BloomUpMip0",
    "BloomUpMip1",
    "BloomUpMip2",
    "BloomUpMip3",
    "BloomUpMip4",
];
const MIPS: [&[&str]; MAX_BLOOM_MIPS] = [
    &["Bloom0"],
    &["Bloom1"],
    &["Bloom2"],
    &["Bloom3"],
    &["Bloom4"],
    &["Bloom5"],
];

#[derive(Clone, Copy)]
pub enum PostStage {
    Taa,
    Histogram,
    Adapt,
    BloomDown(usize),
    BloomUp(usize),
    Tonemap,
}

/// All mip systems are independently replaceable. An extent too small for a
/// level disables that level and its matching upsample.
pub fn add_post_systems(g: &mut RenderSystemGraph) {
    use PostStage::*;
    g.add(
        S::new("TaaResolve")
            .reads(&["Hdr", "MotionVectors", "PreviousTaa"])
            .writes(&["TaaHistory"]),
        Taa,
    );
    g.add(
        S::new("ExposureHistogram")
            .reads(&["TaaHistory"])
            .writes(&["Histogram"]),
        Histogram,
    );
    g.add(
        S::new("ExposureAdapt")
            .reads(&["Histogram"])
            .writes(&["Exposure"]),
        Adapt,
    );
    g.add(
        S::new(DOWN_NAMES[0]).reads(&["TaaHistory"]).writes(MIPS[0]),
        BloomDown(0),
    );
    for lvl in 1..MAX_BLOOM_MIPS {
        g.add(
            S::new(DOWN_NAMES[lvl])
                .reads(MIPS[lvl - 1])
                .writes(MIPS[lvl]),
            BloomDown(lvl),
        );
    }
    for lvl in (1..MAX_BLOOM_MIPS).rev() {
        g.add(
            S::new(UP_NAMES[lvl - 1])
                .reads(MIPS[lvl])
                .writes(MIPS[lvl - 1]),
            BloomUp(lvl),
        );
    }
    g.add(
        S::new("Tonemap")
            .reads(&["TaaHistory", "Bloom0", "Exposure"])
            .writes(&["Ldr"]),
        Tonemap,
    );
}

impl RenderSystem for PostStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let levels = env.gpu_scene.targets.bloom_pyramid.mip_levels as usize;
        match *self {
            Self::Adapt | Self::Histogram => env.config.options.exposure.automatic(),
            Self::BloomDown(i) => i < levels,
            Self::BloomUp(i) => (1..levels).contains(&i),
            _ => true,
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let hdr_id = bb.hdr_color;
        let hist_prev = bb.taa_history_prev;
        let hist_next = bb.taa_history_next;
        let mot_id = bb.motion_vectors;
        let ldr_id = bb.ldr_output;
        let bloom_id = bb.bloom_pyramid;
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
        let exp_bda = if env.config.options.exposure.automatic() {
            env.gpu_scene.exposure_buf.device_address
        } else {
            0
        };
        let w = env.gpu_scene.targets.width;
        let h = env.gpu_scene.targets.height;

        use PostStage::*;
        let post_taa_hdr_slot = rdg.image_info(hist_next).sampled_slot;
        match *self {
            Taa => {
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
                rdg.add_image_system(
                    "TaaResolvePass",
                    vec![
                        (hdr_id, RdgUsage::ShaderSampledRead),
                        (hist_prev, RdgUsage::ShaderSampledRead),
                        (mot_id, RdgUsage::ShaderSampledRead),
                        (hist_next, RdgUsage::ComputeStorageWrite),
                    ],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.post_taa_aces,
                        push_constants: bytemuck::bytes_of(&taa_pc).to_vec(),
                        groups: [w.div_ceil(8), h.div_ceil(8), 1],
                    },
                    false,
                );
            }
            Histogram | Adapt => {
                let exp_buf = rdg.track_buffer(env.gpu_scene.exposure_buf.handle);
                let exp_pc = ExposurePush {
                    camera_bda: cam_bda,
                    exposure_bda: exp_bda,
                    hdr_slot: post_taa_hdr_slot,
                    width: w,
                    height: h,
                    delta_time: env.snapshot.time.input.dt(),
                };

                if matches!(self, Histogram) {
                    rdg.add_system(
                        "AutoExposureHistogramPass",
                        RdgQueue::Graphics,
                        vec![RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead)],
                        vec![(exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                        GpuCommand::Compute {
                            pipeline: env.gpu_scene.pipelines.auto_exposure_hist,
                            push_constants: bytemuck::bytes_of(&exp_pc).to_vec(),
                            groups: [w.div_ceil(32), h.div_ceil(32), 1],
                        },
                        false,
                    );
                } else {
                    rdg.add_system(
                        "AutoExposureAdaptPass",
                        RdgQueue::Graphics,
                        vec![],
                        vec![(exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                        GpuCommand::Compute {
                            pipeline: env.gpu_scene.pipelines.auto_exposure_adapt,
                            push_constants: bytemuck::bytes_of(&exp_pc).to_vec(),
                            groups: [1, 1, 1],
                        },
                        false,
                    );

                    rdg.mark_external_buffer_output(exp_buf);
                }
            }
            BloomDown(0) => {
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
                rdg.add_system(
                    DOWN_NAMES[0],
                    RdgQueue::Graphics,
                    vec![
                        RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::mip(bloom_id, 0, RdgUsage::ComputeStorageWrite),
                    ],
                    vec![],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.bloom_prefilter,
                        push_constants: bytemuck::bytes_of(&pre_pc).to_vec(),
                        groups: [m0_w.div_ceil(8), m0_h.div_ceil(8), 1],
                    },
                    false,
                );
            }
            BloomDown(lvl) => {
                anyhow::ensure!(lvl < levels, "bloom level {lvl} is not allocated");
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
                rdg.add_system(
                    DOWN_NAMES[lvl],
                    RdgQueue::Graphics,
                    vec![
                        RdgImageAccess::mip(
                            bloom_id,
                            (lvl - 1) as u32,
                            RdgUsage::ShaderSampledRead,
                        ),
                        RdgImageAccess::mip(bloom_id, lvl as u32, RdgUsage::ComputeStorageWrite),
                    ],
                    vec![],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.bloom_down,
                        push_constants: bytemuck::bytes_of(&down_pc).to_vec(),
                        groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                    },
                    false,
                );
            }
            BloomUp(src_lvl) => {
                const WEIGHTS: [f32; MAX_BLOOM_MIPS - 1] = [0.70, 0.75, 0.80, 0.85, 0.85];
                anyhow::ensure!(
                    (1..levels).contains(&src_lvl),
                    "invalid bloom source level {src_lvl}"
                );
                let dst_lvl = src_lvl - 1;
                let (dst_w, dst_h) = mip_extent(dst_lvl);
                let up_pc = BloomPush {
                    src_slot: bloom_mip_s[src_lvl],
                    dst_slot: bloom_mip_u[dst_lvl],
                    dst_w,
                    dst_h,
                    threshold: 0.0,
                    knee: 0.0,
                    blend_weight: WEIGHTS[dst_lvl],
                };
                rdg.add_system(
                    UP_NAMES[dst_lvl],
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
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.bloom_up,
                        push_constants: bytemuck::bytes_of(&up_pc).to_vec(),
                        groups: [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                    },
                    false,
                );
            }
            Tonemap => {
                let exposure = if exp_bda != 0 {
                    vec![(
                        rdg.track_buffer(env.gpu_scene.exposure_buf.handle),
                        RdgBufferUsage::ComputeStorageRead,
                    )]
                } else {
                    Vec::new()
                };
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
                rdg.add_system(
                    "CasBloomAcesTonemapPass",
                    RdgQueue::Graphics,
                    vec![
                        RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::mip(bloom_id, 0, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::all(ldr_id, RdgUsage::ComputeStorageWrite),
                    ],
                    exposure,
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.post_tonemap,
                        push_constants: bytemuck::bytes_of(&tm_pc).to_vec(),
                        groups: [w.div_ceil(8), h.div_ceil(8), 1],
                    },
                    false,
                );
            }
        }
        Ok(())
    }
}
