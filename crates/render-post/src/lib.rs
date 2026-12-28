//! HDR reconstruction, exposure metering, bloom, and final display mapping.
mod pipelines;
mod reconstruct;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use reconstruct::ReconstructionGuides;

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
engine_render_core::assert_push_abi!(ExposurePush =>
    pipelines::shaders::AUTO_EXPOSURE_HIST_COMP_PUSH_BYTES,
    pipelines::shaders::AUTO_EXPOSURE_ADAPT_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BloomPush {
    camera_bda: u64,
    exposure_bda: u64,
    src_slot: u32,
    dst_slot: u32,
    dst_w: u32,
    dst_h: u32,
    inv_src_w: f32,
    inv_src_h: f32,
    threshold: f32,
    knee: f32,
    blend_weight: f32,
    firefly_cap: f32,
}
engine_render_core::assert_push_abi!(BloomPush =>
    pipelines::shaders::BLOOM_PREFILTER_COMP_PUSH_BYTES,
    pipelines::shaders::BLOOM_DOWN_COMP_PUSH_BYTES,
    pipelines::shaders::BLOOM_UP_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct PostPush {
    camera_bda: u64,
    exposure_bda: u64,
    stylized_bda: u64,
    hdr_slot: u32,
    bloom_slot: u32,
    history_slot: u32,
    motion_slot: u32,
    out_history_slot: u32,
    out_ldr_slot: u32,
    gbuf_albedo_slot: u32,
    width: u32,
    height: u32,
    enable_taa: u32,
}
engine_render_core::assert_push_abi!(PostPush =>
    pipelines::shaders::POST_TAA_ACES_COMP_PUSH_BYTES,
    pipelines::shaders::POST_TONEMAP_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DebugViewPush {
    camera_bda: u64,
    vis_frame_bda: u64,
    gbuf_normal_slot: u32,
    motion_slot: u32,
    ldr_slot: u32,
    width: u32,
    height: u32,
    mode: u32,
}
engine_render_core::assert_push_abi!(DebugViewPush =>
    pipelines::shaders::DEBUG_VIEW_COMP_PUSH_BYTES,
);

use engine_render_core::{
    GraphProduct, RenderSystemGraph, SystemSpec as S, blackboard::MAX_BLOOM_MIPS, prod,
};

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
    &[prod::Bloom0::NAME],
    &[prod::Bloom1::NAME],
    &[prod::Bloom2::NAME],
    &[prod::Bloom3::NAME],
    &[prod::Bloom4::NAME],
    &[prod::Bloom5::NAME],
];

#[derive(Clone, Copy)]
pub(crate) enum PostStage {
    Reconstruct,
    Histogram,
    Adapt,
    BloomDown(usize),
    BloomUp(usize),
    Tonemap,
}

/// Export surface and ray guides for the selected reconstruction backend.
pub fn add_reconstruction_guides(g: &mut RenderSystemGraph) {
    g.add(
        S::new("ReconstructionGuides")
            .reads(&[
                prod::View::NAME,
                prod::Visibility::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
                prod::Materials::NAME,
                prod::SpecularSignal::NAME,
                prod::DiffuseSignal::NAME,
            ])
            .writes(&[prod::ReconstructionInputs::NAME]),
        ReconstructionGuides,
    );
}

/// All mip systems are independently replaceable. An extent too small for a
/// level disables that level and its matching upsample.
pub fn add_post_systems(g: &mut RenderSystemGraph) {
    use PostStage::*;
    g.add(
        S::new("ImageReconstruction")
            .reads(&[
                prod::Hdr::NAME,
                prod::MotionVectors::NAME,
                prod::PreviousResolvedHdr::NAME,
                prod::ReconstructionInputs::NAME,
            ])
            .writes(&[prod::ResolvedHdr::NAME]),
        Reconstruct,
    );
    g.add(
        S::new("ExposureHistogram")
            .reads(&[prod::ResolvedHdr::NAME])
            .writes(&[prod::Histogram::NAME]),
        Histogram,
    );
    g.add(
        S::new("ExposureAdapt")
            .reads(&[prod::Histogram::NAME])
            .writes(&[prod::Exposure::NAME]),
        Adapt,
    );
    g.add(
        S::new(DOWN_NAMES[0])
            .reads(&[prod::ResolvedHdr::NAME, prod::Exposure::NAME])
            .writes(MIPS[0]),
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
            .reads(&[
                prod::ResolvedHdr::NAME,
                prod::Bloom0::NAME,
                prod::Exposure::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::MotionVectors::NAME,
            ])
            .writes(&[prod::Ldr::NAME]),
        Tonemap,
    );
}

impl RenderSystem for PostStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let levels = env.gpu_scene.viewport.targets.bloom_mip_levels() as usize;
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
        let taa = *bb.require_slot::<engine_render_core::TaaHistorySlot>()?;
        let hist_prev = taa.prev;
        let hist_next = taa.next;
        let mot_id = bb.motion_vectors;
        let ldr_id = bb.ldr_output;
        let bloom_targets = *bb.require_slot::<engine_render_core::BloomSlot>()?;
        let bloom_id = bloom_targets.pyramid;
        let bloom_mip_s = bloom_targets.mip_slots_s;
        let bloom_mip_u = bloom_targets.mip_slots_u;
        let bloom = rdg.image_info(bloom_id);
        let levels = bloom.mip_levels as usize;
        debug_assert!(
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

        let cam_bda = env.frame_buffers().camera_buf.device_address;
        let pipes = pipelines::PostPipelines::get(env)?;
        let output = env.gpu_scene.viewport.targets.display_extent();
        let (w, h) = (output.width, output.height);

        use PostStage::*;
        let post_taa_hdr_slot = rdg.image_info(hist_next).sampled_slot;
        match *self {
            Reconstruct => {
                let mut taa_pc = PostPush {
                    camera_bda: cam_bda,
                    exposure_bda: 0,
                    stylized_bda: 0,
                    hdr_slot: rdg.image_info(hdr_id).sampled_slot,
                    bloom_slot: 0,
                    history_slot: rdg.image_info(hist_prev).sampled_slot,
                    motion_slot: rdg.image_info(mot_id).sampled_slot,
                    out_history_slot: rdg.image_info(hist_next).storage_slot,
                    out_ldr_slot: 0,
                    gbuf_albedo_slot: 0,
                    width: w,
                    height: h,
                    enable_taa: if env.config.enable_taa { 1 } else { 0 },
                };
                if reconstruct::external_or_scaled(env) {
                    taa_pc.enable_taa = 2;
                    return reconstruct::resolve(env, rdg, bb, taa_pc, pipes.post_taa_aces);
                }
                rdg.add_image_system(
                    "TaaResolvePass",
                    vec![
                        (hdr_id, RdgUsage::ShaderSampledRead),
                        (hist_prev, RdgUsage::ShaderSampledRead),
                        (mot_id, RdgUsage::ShaderSampledRead),
                        (hist_next, RdgUsage::ComputeStorageWrite),
                    ],
                    GpuCommand::compute(
                        pipes.post_taa_aces,
                        &taa_pc,
                        [w.div_ceil(8), h.div_ceil(8), 1],
                    ),
                    false,
                );
            }
            Histogram | Adapt => {
                let exp = engine_render_core::ExposureState::get(env.gpu_scene)?;
                let exp_buf = rdg.track_buffer(exp.buffer.handle);
                let exp_pc = ExposurePush {
                    camera_bda: cam_bda,
                    exposure_bda: exp.buffer.device_address,
                    hdr_slot: post_taa_hdr_slot,
                    width: w,
                    height: h,
                    delta_time: env.snapshot.time.input.dt(),
                };

                if matches!(self, Histogram) {
                    rdg.add_system(
                        "AutoExposureHistogramPass",
                        RdgQueue::AsyncCompute,
                        vec![RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead)],
                        vec![(exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                        GpuCommand::compute(
                            pipes.auto_exposure_hist,
                            &exp_pc,
                            [w.div_ceil(32), h.div_ceil(32), 1],
                        ),
                        false,
                    );
                } else {
                    rdg.add_system(
                        "AutoExposureAdaptPass",
                        RdgQueue::AsyncCompute,
                        vec![],
                        vec![(exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
                        GpuCommand::compute(pipes.auto_exposure_adapt, &exp_pc, [1, 1, 1]),
                        false,
                    );

                    rdg.mark_external_buffer_output(exp_buf);
                }
            }
            BloomDown(0) => {
                let (m0_w, m0_h) = mip_extent(0);
                let mut buffers = Vec::new();
                let exposure_bda = env.read_exposure(rdg, &mut buffers)?;
                let pre_pc = BloomPush {
                    camera_bda: cam_bda,
                    exposure_bda,
                    src_slot: post_taa_hdr_slot,
                    dst_slot: bloom_mip_u[0],
                    dst_w: m0_w,
                    dst_h: m0_h,
                    inv_src_w: 1.0 / (w.max(1) as f32),
                    inv_src_h: 1.0 / (h.max(1) as f32),
                    threshold: 1.15,
                    knee: 0.65,
                    blend_weight: 1.0,
                    firefly_cap: 16.0,
                };
                rdg.add_system(
                    DOWN_NAMES[0],
                    RdgQueue::Graphics,
                    vec![
                        RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::mip(bloom_id, 0, RdgUsage::ComputeStorageWrite),
                    ],
                    buffers,
                    GpuCommand::compute(
                        pipes.bloom_prefilter,
                        &pre_pc,
                        [m0_w.div_ceil(8), m0_h.div_ceil(8), 1],
                    ),
                    false,
                );
            }
            BloomDown(lvl) => {
                debug_assert!(lvl < levels, "bloom level {lvl} is not allocated");
                let (src_w, src_h) = mip_extent(lvl - 1);
                let (dst_w, dst_h) = mip_extent(lvl);
                let down_pc = BloomPush {
                    camera_bda: 0,
                    exposure_bda: 0,
                    src_slot: bloom_mip_s[lvl - 1],
                    dst_slot: bloom_mip_u[lvl],
                    dst_w,
                    dst_h,
                    inv_src_w: 1.0 / (src_w.max(1) as f32),
                    inv_src_h: 1.0 / (src_h.max(1) as f32),
                    threshold: 0.0,
                    knee: 0.0,
                    blend_weight: 1.0,
                    firefly_cap: 16.0,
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
                    GpuCommand::compute(
                        pipes.bloom_down,
                        &down_pc,
                        [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                    ),
                    false,
                );
            }
            BloomUp(src_lvl) => {
                const WEIGHTS: [f32; MAX_BLOOM_MIPS - 1] = [0.70, 0.75, 0.80, 0.85, 0.85];
                debug_assert!(
                    (1..levels).contains(&src_lvl),
                    "invalid bloom source level {src_lvl}"
                );
                let dst_lvl = src_lvl - 1;
                let (src_w, src_h) = mip_extent(src_lvl);
                let (dst_w, dst_h) = mip_extent(dst_lvl);
                let up_pc = BloomPush {
                    camera_bda: 0,
                    exposure_bda: 0,
                    src_slot: bloom_mip_s[src_lvl],
                    dst_slot: bloom_mip_u[dst_lvl],
                    dst_w,
                    dst_h,
                    inv_src_w: 1.0 / (src_w.max(1) as f32),
                    inv_src_h: 1.0 / (src_h.max(1) as f32),
                    threshold: 0.0,
                    knee: 0.0,
                    blend_weight: WEIGHTS[dst_lvl],
                    firefly_cap: 16.0,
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
                    GpuCommand::compute(
                        pipes.bloom_up,
                        &up_pc,
                        [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
                    ),
                    false,
                );
            }
            Tonemap => {
                let mut buffers = Vec::new();
                let exposure_bda = env.read_exposure(rdg, &mut buffers)?;
                let styl_buf = &env.frame_buffers().stylized_buf;
                buffers.push((
                    rdg.track_buffer(styl_buf.handle),
                    RdgBufferUsage::ComputeStorageRead,
                ));
                let tm_pc = PostPush {
                    camera_bda: cam_bda,
                    exposure_bda,
                    stylized_bda: styl_buf.device_address,
                    hdr_slot: post_taa_hdr_slot,
                    bloom_slot: bloom_mip_s[0],
                    history_slot: 0,
                    motion_slot: 0,
                    out_history_slot: 0,
                    out_ldr_slot: rdg.image_info(ldr_id).storage_slot,
                    gbuf_albedo_slot: rdg.image_info(bb.gbuf_albedo).sampled_slot,
                    width: w,
                    height: h,
                    enable_taa: if reconstruct::external_or_scaled(env) {
                        2
                    } else {
                        env.config.enable_taa.into()
                    },
                };
                rdg.add_system(
                    "CasBloomAcesTonemapPass",
                    RdgQueue::Graphics,
                    vec![
                        RdgImageAccess::all(hist_next, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::mip(bloom_id, 0, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::all(bb.gbuf_albedo, RdgUsage::ShaderSampledRead),
                        RdgImageAccess::all(ldr_id, RdgUsage::ComputeStorageWrite),
                    ],
                    buffers,
                    GpuCommand::compute(
                        pipes.post_tonemap,
                        &tm_pc,
                        [w.div_ceil(8), h.div_ceil(8), 1],
                    ),
                    false,
                );
                let debug_mode = env.config.debug_view;
                if debug_mode != engine_telemetry::DebugViewId::LIT
                    && debug_mode.as_u32() <= engine_telemetry::DebugViewId::MOTION_VECTORS.as_u32()
                {
                    let fb = env.frame_buffers();
                    let t = &env.gpu_scene.viewport.targets;
                    let dv_pc = DebugViewPush {
                        camera_bda: cam_bda,
                        vis_frame_bda: fb.vis_frame_buf.device_address,
                        gbuf_normal_slot: rdg.image_info(bb.gbuf_normal).sampled_slot,
                        motion_slot: rdg.image_info(mot_id).sampled_slot,
                        ldr_slot: rdg.image_info(ldr_id).storage_slot,
                        width: w,
                        height: h,
                        mode: debug_mode.as_u32(),
                    };
                    let dv_buffers = vec![
                        (
                            rdg.track_buffer(t.vis64_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.vis_frame_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.cluster_vis_pass1_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.cluster_vis_pass2_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.cluster_soft_tri_pass1_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.cluster_soft_tri_pass2_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.brick_vis_pass1_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.brick_vis_pass2_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.brick_soft_pass1_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.brick_soft_pass2_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.visible_main_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                        (
                            rdg.track_buffer(fb.visible_pass2_buf.handle),
                            RdgBufferUsage::ComputeStorageRead,
                        ),
                    ];
                    rdg.add_system(
                        "DebugViewPass",
                        RdgQueue::Graphics,
                        vec![
                            RdgImageAccess::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead),
                            RdgImageAccess::all(mot_id, RdgUsage::ShaderSampledRead),
                            RdgImageAccess::all(ldr_id, RdgUsage::ComputeStorageReadWrite),
                        ],
                        dv_buffers,
                        GpuCommand::compute(
                            pipes.debug_view,
                            &dv_pc,
                            [w.div_ceil(8), h.div_ceil(8), 1],
                        ),
                        false,
                    );
                }
            }
        }
        Ok(())
    }
}
