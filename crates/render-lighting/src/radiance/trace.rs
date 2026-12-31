//! 3-stage wavefront probe tracing split across two independent `RenderSystem` stages:
//! - Stage 1 (`record_trace_rays`, `RdgQueue::AsyncCompute`): Primary RayQuery only (no WorldCache,
//!   DiffuseExitance, GBuffer, or SkySH dependency -> overlaps Graphics `DirectLighting`/`Denoise`!).
//! - Stages 2 & 3 (`record_decode_and_shade`, `RdgQueue::Graphics`): Pure-compute hit decode +
//!   Screen/WorldCache resolve (0 RayQuery VGPRs) followed by compacted uncached diffuse hit shading.
use super::{Push, Resources, WavefrontHits, pick};
use anyhow::Result;
use engine_render_core::buf::IndirectQueueLayout;
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    BufferKey, ComputeBuffer, DispatchSize, GpuSystemGraph, RdgBufferUsage as Buffer, RdgQueue,
    RenderBlackboard, RenderContext,
};

pub(super) struct WavefrontDecodeInput<const IRRADIANCE: bool> {
    pub(super) resources: Resources<IRRADIANCE>,
    pub(super) hits: WavefrontHits<IRRADIANCE>,
    pub(super) pc: Push,
    pub(super) world: Option<ComputeBuffer>,
}

pub(super) fn record_trace_rays<const IRRADIANCE: bool>(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    resources: Resources<IRRADIANCE>,
    mut pc: Push,
) -> Result<WavefrontHits<IRRADIANCE>> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    let Resources {
        pipes,
        data,
        work,
        tiles,
        scratch,
    } = resources;
    let f = env.frame_buffers();
    let vol = Resources::<IRRADIANCE>::VOLUME;
    // At most one pending hit per traced ray and one shade job per hit.
    let max_hits = vol.max_traced_rays();
    pc.probe_count = u32::try_from(max_hits)?;
    let hits_queue = env.transient_queue_bytes(
        rdg,
        BufferKey::<IndirectQueueLayout>::new(vol.names.pending_hits),
        16 + max_hits * lighting_stride::RC_PENDING_HIT,
    )?;
    pc.probes = hits_queue.address;
    pc.brdf = 0;

    env.reset_indirect_queues(
        rdg,
        pick::<IRRADIANCE>("ResetRadianceHits", "ResetIrradianceHits"),
        RdgQueue::AsyncCompute,
        &[hits_queue],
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
    let trace_pipe = env.gpu_scene.world.rays.select_traversal_pipeline(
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
        max_hits: pc.probe_count,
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
        pipes,
        data,
        work,
        scratch,
        ..
    } = input.resources;
    let WavefrontHits {
        hits_queue,
        max_hits,
    } = input.hits;
    // Decode is the first producer. Keep the entire queue on graphics so
    // other graphics passes can reuse the memory outside decode and shade.
    let shade_queue = env.transient_queue_bytes(
        rdg,
        BufferKey::<IndirectQueueLayout>::new(Resources::<IRRADIANCE>::VOLUME.names.shade_jobs),
        16 + u64::from(max_hits) * lighting_stride::RC_SHADE_JOB,
    )?;
    env.reset_indirect_queues(
        rdg,
        pick::<IRRADIANCE>("ResetRadianceShadeJobs", "ResetIrradianceShadeJobs"),
        RdgQueue::Graphics,
        &[shade_queue],
    )?;
    let f = env.frame_buffers();
    let t = &env.gpu_scene.viewport.targets;
    let sky = engine_render_core::SkyState::bind_frame(env.gpu_scene, rdg, bb)?;
    input.pc.probes = hits_queue.address;
    input.pc.brdf = shade_queue.address;
    input.pc.probe_count = max_hits;
    input.pc.sky_sh = sky.sky_sh_bda;

    // Stage 2: Pure-compute decode + Screen/WorldCache resolve.
    let mut decode_imgs = Vec::from(crate::gbuf_motion_reads(bb));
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
    env.secondary_surface_reads(rdg, &mut decode_imgs, &mut decode_bufs);
    let decode_pipe = if !env.gpu_scene.world.rays.has_interpreted_materials() {
        pipes.no_vm_decode_hits
    } else {
        pipes.decode_hits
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
        DispatchSize::indirect(shade_queue.id).command(pipes.shade_hits, &input.pc, true),
        false,
    );
    Ok(())
}
