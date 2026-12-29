//! HDR reconstruction, exposure metering, bloom, and final display mapping.
mod debug_view;
mod hud;
mod pipelines;
mod reconstruct;

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, GraphProduct, RdgBufferId, RdgBufferUsage, RdgImageAccess,
    RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem, RenderSystemGraph,
    SystemSpec as S, blackboard::MAX_BLOOM_MIPS, prod,
};
use reconstruct::ReconstructionGuides;

fn camera_read(env: &RenderContext, rdg: &mut GpuSystemGraph) -> (RdgBufferId, RdgBufferUsage) {
    (
        rdg.track_buffer(env.frame_buffers().camera_buf.handle),
        RdgBufferUsage::ComputeStorageRead,
    )
}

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
    guide_slot: u32,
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

impl PostPush {
    fn bind_penumbra(
        &mut self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        images: &mut Vec<RdgImageAccess>,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        if !env.config.stylized.penumbra_enabled() {
            return;
        }
        let styl_buf = &env.frame_buffers().stylized_buf;
        self.stylized_bda = styl_buf.device_address;
        buffers.push((
            rdg.track_buffer(styl_buf.handle),
            RdgBufferUsage::ComputeStorageRead,
        ));
        self.gbuf_albedo_slot = rdg.image_info(bb.gbuf_albedo).sampled_slot;
        images.push(RdgImageAccess::all(
            bb.gbuf_albedo,
            RdgUsage::ShaderSampledRead,
        ));
        if self.enable_taa == reconstruct::SPATIAL {
            // External reconstruction guarantees RGB only. Its recorded fallback
            // uses the same input-resolution sky sentinel for the entire pass.
            self.guide_slot = rdg.image_info(bb.gbuf_normal).sampled_slot;
            images.push(RdgImageAccess::all(
                bb.gbuf_normal,
                RdgUsage::ShaderSampledRead,
            ));
        }
    }
}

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
                prod::View::NAME,
                prod::Hdr::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
                prod::PreviousResolvedHdr::NAME,
                prod::ReconstructionInputs::NAME,
            ])
            .writes(&[prod::ResolvedHdr::NAME]),
        Reconstruct,
    );
    g.add(
        S::new("ExposureHistogram")
            .reads(&[prod::View::NAME, prod::ResolvedHdr::NAME])
            .writes(&[prod::Histogram::NAME]),
        Histogram,
    );
    g.add(
        S::new("ExposureAdapt")
            .reads(&[prod::View::NAME, prod::Histogram::NAME])
            .writes(&[prod::Exposure::NAME]),
        Adapt,
    );
    g.add(
        S::new(DOWN_NAMES[0])
            .reads(&[
                prod::View::NAME,
                prod::ResolvedHdr::NAME,
                prod::Exposure::NAME,
            ])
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
                prod::View::NAME,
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

struct PostFrameCtx<'a> {
    pipes: &'a pipelines::PostPipelines,
    taa: <engine_render_core::TaaHistorySlot as engine_render_core::BlackboardSlot>::Value,
    bloom: <engine_render_core::BloomSlot as engine_render_core::BlackboardSlot>::Value,
    bloom_levels: usize,
    bloom_m0_w: u32,
    bloom_m0_h: u32,
    post_taa_hdr_slot: u32,
    cam_bda: u64,
    w: u32,
    h: u32,
}

impl PostFrameCtx<'_> {
    #[inline]
    fn mip_extent(&self, lvl: usize) -> (u32, u32) {
        (
            (self.bloom_m0_w >> lvl).max(1),
            (self.bloom_m0_h >> lvl).max(1),
        )
    }
}

impl PostStage {
    fn record_reconstruct(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        ctx: &PostFrameCtx<'_>,
    ) -> Result<()> {
        let mut taa_pc = PostPush {
            camera_bda: ctx.cam_bda,
            exposure_bda: 0,
            stylized_bda: 0,
            hdr_slot: rdg.image_info(bb.hdr_color).sampled_slot,
            bloom_slot: 0,
            history_slot: rdg.image_info(ctx.taa.prev).sampled_slot,
            guide_slot: rdg.image_info(bb.motion_vectors).sampled_slot,
            out_history_slot: rdg.image_info(ctx.taa.next).storage_slot,
            out_ldr_slot: 0,
            gbuf_albedo_slot: 0,
            width: ctx.w,
            height: ctx.h,
            enable_taa: reconstruct::resolve_mode(env),
        };
        if reconstruct::uses_provider(env) {
            return reconstruct::resolve(env, rdg, bb, taa_pc, ctx.pipes.post_taa_aces);
        }
        let mut images = Vec::with_capacity(5);
        let mut buffers = vec![camera_read(env, rdg)];
        images.push(RdgImageAccess::all(
            bb.hdr_color,
            RdgUsage::ShaderSampledRead,
        ));
        images.push(RdgImageAccess::all(
            ctx.taa.next,
            RdgUsage::ComputeStorageWrite,
        ));
        // Native upscaling and history-disabled copies sample the current HDR only.
        if taa_pc.enable_taa == reconstruct::TEMPORAL {
            // Only current samples are graded. Never reapply color to history.
            taa_pc.bind_penumbra(env, rdg, bb, &mut images, &mut buffers);
            images.extend(
                [ctx.taa.prev, bb.motion_vectors]
                    .map(|id| RdgImageAccess::all(id, RdgUsage::ShaderSampledRead)),
            );
        }
        let pass = if taa_pc.enable_taa == reconstruct::SPATIAL {
            "SpatialResolve"
        } else {
            "TaaResolvePass"
        };
        rdg.add_system(
            pass,
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::compute(
                ctx.pipes.post_taa_aces,
                &taa_pc,
                [ctx.w.div_ceil(8), ctx.h.div_ceil(8), 1],
            ),
            false,
        );
        Ok(())
    }

    fn record_exposure(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        ctx: &PostFrameCtx<'_>,
        is_histogram: bool,
    ) -> Result<()> {
        let exp = engine_render_core::ExposureState::get(env.gpu_scene)?;
        let exp_buf = rdg.track_buffer(exp.buffer.handle);
        let exp_pc = ExposurePush {
            camera_bda: ctx.cam_bda,
            exposure_bda: exp.buffer.device_address,
            hdr_slot: ctx.post_taa_hdr_slot,
            width: ctx.w,
            height: ctx.h,
            delta_time: env.snapshot.time.input.dt(),
        };
        let (name, images, pipeline, groups) = if is_histogram {
            (
                "AutoExposureHistogramPass",
                vec![RdgImageAccess::all(
                    ctx.taa.next,
                    RdgUsage::ShaderSampledRead,
                )],
                ctx.pipes.auto_exposure_hist,
                [ctx.w.div_ceil(32), ctx.h.div_ceil(32), 1],
            )
        } else {
            (
                "AutoExposureAdaptPass",
                vec![],
                ctx.pipes.auto_exposure_adapt,
                [1, 1, 1],
            )
        };
        let camera = camera_read(env, rdg);
        rdg.add_system(
            name,
            RdgQueue::AsyncCompute,
            images,
            vec![camera, (exp_buf, RdgBufferUsage::ComputeStorageReadWrite)],
            GpuCommand::compute(pipeline, &exp_pc, groups),
            false,
        );
        if !is_histogram {
            rdg.mark_external_buffer_output(exp_buf);
        }
        Ok(())
    }

    fn record_bloom_down(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        ctx: &PostFrameCtx<'_>,
        lvl: usize,
    ) -> Result<()> {
        debug_assert!(lvl < ctx.bloom_levels, "bloom level {lvl} is not allocated");
        let mut buffers = Vec::new();
        let (dst_w, dst_h) = ctx.mip_extent(lvl);
        let mut pc = BloomPush {
            dst_slot: ctx.bloom.mip_slots_u[lvl],
            dst_w,
            dst_h,
            blend_weight: 1.0,
            firefly_cap: 16.0,
            ..BloomPush::zeroed()
        };
        let (src, pipeline, src_w, src_h) = if lvl == 0 {
            buffers.push(camera_read(env, rdg));
            pc.camera_bda = ctx.cam_bda;
            pc.exposure_bda = env.read_exposure(rdg, &mut buffers)?;
            pc.src_slot = ctx.post_taa_hdr_slot;
            pc.threshold = 1.15;
            pc.knee = 0.65;
            (
                RdgImageAccess::all(ctx.taa.next, RdgUsage::ShaderSampledRead),
                ctx.pipes.bloom_prefilter,
                ctx.w,
                ctx.h,
            )
        } else {
            let prev = lvl - 1;
            pc.src_slot = ctx.bloom.mip_slots_s[prev];
            let (w, h) = ctx.mip_extent(prev);
            (
                RdgImageAccess::mip(ctx.bloom.pyramid, prev as u32, RdgUsage::ShaderSampledRead),
                ctx.pipes.bloom_down,
                w,
                h,
            )
        };
        pc.inv_src_w = 1.0 / src_w as f32;
        pc.inv_src_h = 1.0 / src_h as f32;
        rdg.add_system(
            DOWN_NAMES[lvl],
            RdgQueue::Graphics,
            vec![
                src,
                RdgImageAccess::mip(ctx.bloom.pyramid, lvl as u32, RdgUsage::ComputeStorageWrite),
            ],
            buffers,
            GpuCommand::compute(pipeline, &pc, [dst_w.div_ceil(8), dst_h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }

    fn record_bloom_up(rdg: &mut GpuSystemGraph, ctx: &PostFrameCtx<'_>, src_lvl: usize) {
        const WEIGHTS: [f32; MAX_BLOOM_MIPS - 1] = [0.70, 0.75, 0.80, 0.85, 0.85];
        debug_assert!(
            (1..ctx.bloom_levels).contains(&src_lvl),
            "invalid bloom source level {src_lvl}"
        );
        let dst_lvl = src_lvl - 1;
        let (src_w, src_h) = ctx.mip_extent(src_lvl);
        let (dst_w, dst_h) = ctx.mip_extent(dst_lvl);
        let up_pc = BloomPush {
            camera_bda: 0,
            exposure_bda: 0,
            src_slot: ctx.bloom.mip_slots_s[src_lvl],
            dst_slot: ctx.bloom.mip_slots_u[dst_lvl],
            dst_w,
            dst_h,
            inv_src_w: 1.0 / src_w as f32,
            inv_src_h: 1.0 / src_h as f32,
            threshold: 0.0,
            knee: 0.0,
            blend_weight: WEIGHTS[dst_lvl],
            firefly_cap: 16.0,
        };
        rdg.add_system(
            UP_NAMES[dst_lvl],
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::mip(
                    ctx.bloom.pyramid,
                    src_lvl as u32,
                    RdgUsage::ShaderSampledRead,
                ),
                RdgImageAccess::mip(
                    ctx.bloom.pyramid,
                    dst_lvl as u32,
                    RdgUsage::ComputeStorageReadWrite,
                ),
            ],
            vec![],
            GpuCommand::compute(
                ctx.pipes.bloom_up,
                &up_pc,
                [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
            ),
            false,
        );
    }

    fn record_tonemap(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        ctx: &PostFrameCtx<'_>,
    ) -> Result<()> {
        let mut buffers = vec![camera_read(env, rdg)];
        let exposure_bda = env.read_exposure(rdg, &mut buffers)?;
        let mut images = vec![
            RdgImageAccess::all(ctx.taa.next, RdgUsage::ShaderSampledRead),
            RdgImageAccess::mip(ctx.bloom.pyramid, 0, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.ldr_output, RdgUsage::ComputeStorageWrite),
        ];
        let mut tm_pc = PostPush {
            camera_bda: ctx.cam_bda,
            exposure_bda,
            hdr_slot: ctx.post_taa_hdr_slot,
            bloom_slot: ctx.bloom.mip_slots_s[0],
            out_ldr_slot: rdg.image_info(bb.ldr_output).storage_slot,
            width: ctx.w,
            height: ctx.h,
            enable_taa: reconstruct::resolve_mode(env),
            ..PostPush::zeroed()
        };
        if tm_pc.enable_taa != reconstruct::TEMPORAL {
            tm_pc.bind_penumbra(env, rdg, bb, &mut images, &mut buffers);
        }
        rdg.add_system(
            "CasBloomAcesTonemapPass",
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::compute(
                ctx.pipes.post_tonemap,
                &tm_pc,
                [ctx.w.div_ceil(8), ctx.h.div_ceil(8), 1],
            ),
            false,
        );
        debug_view::record_if_active(env, rdg, bb, ctx.pipes, ctx.cam_bda, ctx.w, ctx.h);
        hud::record(env, rdg, bb, ctx.pipes, [ctx.w, ctx.h])
    }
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
        let taa = *bb.require_slot::<engine_render_core::TaaHistorySlot>()?;
        let bloom = *bb.require_slot::<engine_render_core::BloomSlot>()?;
        let bloom_info = rdg.image_info(bloom.pyramid);
        let bloom_levels = bloom_info.mip_levels as usize;
        debug_assert!(
            (1..=bloom.mip_slots_s.len()).contains(&bloom_levels),
            "invalid bloom mip count {bloom_levels}"
        );
        let pipes = pipelines::PostPipelines::get(env)?;
        let output = env.gpu_scene.viewport.targets.display_extent();
        let ctx = PostFrameCtx {
            pipes: &pipes,
            taa,
            bloom,
            bloom_levels,
            bloom_m0_w: bloom_info.extent.width,
            bloom_m0_h: bloom_info.extent.height,
            post_taa_hdr_slot: rdg.image_info(taa.next).sampled_slot,
            cam_bda: env.frame_buffers().camera_buf.device_address,
            w: output.width,
            h: output.height,
        };
        match *self {
            Self::Reconstruct => Self::record_reconstruct(env, rdg, bb, &ctx),
            Self::Histogram => Self::record_exposure(env, rdg, &ctx, true),
            Self::Adapt => Self::record_exposure(env, rdg, &ctx, false),
            Self::BloomDown(lvl) => Self::record_bloom_down(env, rdg, &ctx, lvl),
            Self::BloomUp(lvl) => {
                Self::record_bloom_up(rdg, &ctx, lvl);
                Ok(())
            }
            Self::Tonemap => Self::record_tonemap(env, rdg, bb, &ctx),
        }
    }
}
