//! HDR reconstruction, exposure metering, bloom, and final display mapping.
mod bloom;
mod debug_view;
mod hud;
mod pipelines;
mod reconstruct;
#[cfg(test)]
mod tests;

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BloomSlot, ExposureState, GpuCommand, GpuSystemGraph, GraphProduct, RdgBufferId,
    RdgBufferUsage, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, RenderSystem, RenderSystemGraph, SystemSpec as S, TaaHistorySlot,
    TaaHistoryTargets, prod,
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
    fn bind_history(
        &mut self,
        rdg: &GpuSystemGraph,
        images: &mut Vec<RdgImageAccess>,
        previous: RdgImageId,
        motion: RdgImageId,
        reset: bool,
    ) {
        // Mirror cs_taa's doTaa guard. Reset frames still grade the current
        // sample, but never fetch history or motion.
        if self.enable_taa != reconstruct::TEMPORAL || reset {
            return;
        }
        self.history_slot = rdg.image_info(previous).sampled_slot;
        self.guide_slot = rdg.image_info(motion).sampled_slot;
        images.extend(
            [previous, motion].map(|id| RdgImageAccess::all(id, RdgUsage::ShaderSampledRead)),
        );
    }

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

#[derive(Clone, Copy)]
enum PostStage {
    Reconstruct,
    Histogram,
    Adapt,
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
    bloom::add_systems(g);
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
    taa: TaaHistoryTargets,
    post_taa_hdr_slot: u32,
    cam_bda: u64,
    w: u32,
    h: u32,
}

impl PostStage {
    fn record_reconstruct(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        ctx: &PostFrameCtx<'_>,
    ) -> Result<()> {
        let mut taa_pc = PostPush {
            camera_bda: ctx.cam_bda,
            hdr_slot: rdg.image_info(bb.hdr_color).sampled_slot,
            out_history_slot: rdg.image_info(ctx.taa.next).storage_slot,
            width: ctx.w,
            height: ctx.h,
            enable_taa: reconstruct::resolve_mode(env),
            ..PostPush::zeroed()
        };
        if reconstruct::uses_provider(env) {
            return reconstruct::resolve(env, rdg, bb, taa_pc, ctx.pipes.post_taa_aces);
        }
        let mut images = Vec::with_capacity(5);
        let mut buffers = Vec::with_capacity(2);
        buffers.push(camera_read(env, rdg));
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
        }
        taa_pc.bind_history(
            rdg,
            &mut images,
            ctx.taa.prev,
            bb.motion_vectors,
            env.gpu_scene.viewport.reset_reconstruction,
        );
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
        let exp = ExposureState::get(env.gpu_scene)?;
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

    fn record_tonemap(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        ctx: &PostFrameCtx<'_>,
    ) -> Result<()> {
        let bloom = *bb.require_slot::<BloomSlot>()?;
        let mut buffers = Vec::with_capacity(3);
        buffers.push(camera_read(env, rdg));
        let exposure_bda = env.read_exposure(rdg, &mut buffers)?;
        let mut images = Vec::with_capacity(5);
        images.extend([
            RdgImageAccess::all(ctx.taa.next, RdgUsage::ShaderSampledRead),
            RdgImageAccess::mip(bloom.pyramid, 0, RdgUsage::ShaderSampledRead),
            RdgImageAccess::all(bb.ldr_output, RdgUsage::ComputeStorageWrite),
        ]);
        let mut tm_pc = PostPush {
            camera_bda: ctx.cam_bda,
            exposure_bda,
            hdr_slot: ctx.post_taa_hdr_slot,
            bloom_slot: bloom.mip_slots_s[0],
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
        debug_view::record_if_active(env, rdg, bb, ctx.pipes, [ctx.w, ctx.h]);
        hud::record(env, rdg, bb, ctx.pipes, [ctx.w, ctx.h])
    }
}

impl RenderSystem for PostStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        match *self {
            Self::Adapt | Self::Histogram => env.config.options.exposure.automatic(),
            Self::Reconstruct | Self::Tonemap => true,
        }
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let taa = *bb.require_slot::<TaaHistorySlot>()?;
        let pipes = pipelines::PostPipelines::get(env)?;
        let output = env.gpu_scene.viewport.targets.display_extent();
        let ctx = PostFrameCtx {
            pipes: &pipes,
            taa,
            post_taa_hdr_slot: rdg.image_info(taa.next).sampled_slot,
            cam_bda: env.frame_buffers().camera_buf.device_address,
            w: output.width,
            h: output.height,
        };
        match *self {
            Self::Reconstruct => Self::record_reconstruct(env, rdg, bb, &ctx),
            Self::Histogram => Self::record_exposure(env, rdg, &ctx, true),
            Self::Adapt => Self::record_exposure(env, rdg, &ctx, false),
            Self::Tonemap => Self::record_tonemap(env, rdg, bb, &ctx),
        }
    }
}
