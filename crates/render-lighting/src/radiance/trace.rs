//! 3-stage wavefront probe tracing split across two independent `RenderSystem` stages:
//! - Stage 1 (`record_trace_rays`, `RdgQueue::AsyncCompute`): Primary RayQuery only (no WorldCache,
//!   DiffuseExitance, GBuffer, or SkySH dependency -> overlaps Graphics `DirectLighting`/`Denoise`!).
//! - Stages 2 & 3 (`record_decode_and_shade`, `RdgQueue::Graphics`): Pure-compute hit decode +
//!   Screen/WorldCache resolve (0 RayQuery VGPRs) followed by compacted uncached diffuse hit shading.
use super::{ProbePipelines, Push, Resources, WavefrontHits, pick};
use crate::pipelines::select_ray_traversal_pipeline;
use anyhow::Result;
use engine_render_core::layout::draw_flags::{RC_COST_BUDGET, RC_MAX_UPDATES};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DispatchSize, GpuSystemGraph, RdgBufferUsage as Buffer, RdgImageAccess as Image,
    RdgQueue, RdgUsage, RenderBlackboard, RenderContext,
};

pub(super) struct WavefrontDecodeInput<const IRRADIANCE: bool> {
    pub(super) resources: Resources<IRRADIANCE>,
    pub(super) hits: WavefrontHits<IRRADIANCE>,
    pub(super) pipes: ProbePipelines,
    pub(super) pc: Push,
    pub(super) world: Option<ComputeBuffer>,
}

pub(super) fn record_trace_rays<const IRRADIANCE: bool>(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    resources: Resources<IRRADIANCE>,
    pipes: ProbePipelines,
    mut pc: Push,
) -> Result<WavefrontHits<IRRADIANCE>> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    let Resources {
        data,
        work,
        tiles,
        scratch,
    } = resources;
    let f = env.frame_buffers();
    let vol = Resources::<IRRADIANCE>::VOLUME;
    let max_hits = u64::from(RC_MAX_UPDATES) * vol.base_rays
        + u64::from(RC_COST_BUDGET / 3 + 1) * (vol.rays - vol.base_rays);
    let hits_queue = env.transient_queue_bytes(
        rdg,
        engine_render_core::BufferKey::<engine_render_core::buf::IndirectQueueLayout>::new(
            vol.prefix[5],
        ),
        16 + max_hits * lighting_stride::RC_PENDING_HIT,
    )?;
    let shade_queue = env.transient_queue_bytes(
        rdg,
        engine_render_core::BufferKey::<engine_render_core::buf::IndirectQueueLayout>::new(
            vol.prefix[6],
        ),
        16 + max_hits * lighting_stride::RC_SHADE_JOB,
    )?;
    let max_hits_u32 = u32::try_from(max_hits)?;
    pc.probes = hits_queue.address;
    pc.brdf = shade_queue.address;
    pc.probe_count = max_hits_u32;

    env.reset_indirect_queues(
        rdg,
        pick::<IRRADIANCE>("ResetRadianceQueues", "ResetIrradianceQueues"),
        RdgQueue::AsyncCompute,
        &[hits_queue, shade_queue],
    )?;

    // Stage 1: Primary rays on AsyncCompute (zero WorldCache / DiffuseExitance / GBuffer reads!).
    let mut trace_bufs = vec![
        (rdg.track_buffer(f.camera_buf.handle), Read),
        (work.id, Read),
        (data.id, Read),
        (tiles.id, Read),
        (scratch.id, Write),
        (hits_queue.id, Both),
        (
            rdg.track_buffer(f.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ),
    ];
    env.secondary_reads(rdg, &mut trace_bufs);
    let trace_pipe = select_ray_traversal_pipeline(
        &env.gpu_scene.world.rays,
        pipes.fixed_trace_rays,
        pipes.no_vm_trace_rays,
        pipes.trace_rays,
    );
    rdg.add_system(
        pick::<IRRADIANCE>("RadianceTrace", "IrradianceTrace"),
        RdgQueue::AsyncCompute,
        Vec::new(),
        trace_bufs,
        DispatchSize::indirect(tiles.id).command(trace_pipe, &pc, true),
        false,
    );

    Ok(WavefrontHits {
        hits_queue,
        shade_queue,
        max_hits: max_hits_u32,
    })
}

pub(super) fn record_decode_and_shade<const IRRADIANCE: bool>(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    mut input: WavefrontDecodeInput<IRRADIANCE>,
) -> Result<()> {
    use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
    let Resources {
        data,
        work,
        scratch,
        ..
    } = input.resources;
    let WavefrontHits {
        hits_queue,
        shade_queue,
        max_hits,
    } = input.hits;
    let f = env.frame_buffers();
    let t = &env.gpu_scene.viewport.targets;
    let sky = engine_render_core::SkyState::bind_frame(env.gpu_scene, rdg, bb)?;
    input.pc.probes = hits_queue.address;
    input.pc.brdf = shade_queue.address;
    input.pc.probe_count = max_hits;
    input.pc.sky_sh = sky.sky_sh_bda;

    // Stage 2: Pure-compute decode + Screen/WorldCache resolve.
    let decode_imgs = [bb.gbuf_normal, bb.gbuf_albedo, bb.motion_vectors]
        .into_iter()
        .map(|i| Image::all(i, RdgUsage::ShaderSampledRead))
        .collect();
    let mut decode_bufs = vec![
        (rdg.track_buffer(f.camera_buf.handle), Read),
        (work.id, Read),
        (data.id, Read),
        (hits_queue.id, Read),
        (shade_queue.id, Both),
        (scratch.id, Both),
        (
            rdg.track_buffer(f.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ),
        (sky.sky_sh_id, Read),
    ];
    input.pc.exitance = bb.read_exitance(&mut decode_bufs)?;
    for b in [&t.vis64_buf, &t.surface_buf] {
        decode_bufs.push((rdg.track_buffer(b.handle), Read));
    }
    if let Some(c) = input.world {
        decode_bufs.push((c.id, Read));
    }
    env.secondary_reads(rdg, &mut decode_bufs);
    let decode_pipe = if !env.gpu_scene.world.rays.has_interpreted_materials() {
        input.pipes.no_vm_decode_hits
    } else {
        input.pipes.decode_hits
    };
    rdg.add_system(
        pick::<IRRADIANCE>("RadianceDecodeHits", "IrradianceDecodeHits"),
        RdgQueue::Graphics,
        decode_imgs,
        decode_bufs,
        DispatchSize::indirect(hits_queue.id).command(decode_pipe, &input.pc, false),
        false,
    );

    // Stage 3: Compacted uncached diffuse hit shading + shadowRay.
    let mut shade_imgs = Vec::new();
    env.read_clouds(bb, &mut shade_imgs);
    let mut shade_bufs = vec![
        (rdg.track_buffer(f.camera_buf.handle), Read),
        (rdg.track_buffer(f.atmosphere_buf.handle), Read),
        (work.id, Read),
        (shade_queue.id, Read),
        (scratch.id, Both),
        (
            rdg.track_buffer(f.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ),
        (sky.sky_sh_id, Read),
    ];
    env.secondary_reads(rdg, &mut shade_bufs);
    rdg.add_system(
        pick::<IRRADIANCE>("RadianceShadeHits", "IrradianceShadeHits"),
        RdgQueue::Graphics,
        shade_imgs,
        shade_bufs,
        DispatchSize::indirect(shade_queue.id).command(input.pipes.shade_hits, &input.pc, true),
        false,
    );
    Ok(())
}
