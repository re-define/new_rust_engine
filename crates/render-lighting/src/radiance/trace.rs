//! 3-stage wavefront probe tracing:
//! 1) Primary RayQuery only (resolves ~30% sky misses & field backfaces immediately)
//! 2) Pure-compute hit decode + screen/WorldCache resolve (0 RayQuery VGPRs)
//! 3) Compacted uncached diffuse hit lighting + shadowRay (100% active lanes)
use super::{ProbePipelines, Push, Resources, pick};
use anyhow::Result;
use engine_render_core::layout::draw_flags::{RC_COST_BUDGET, RC_MAX_UPDATES};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DispatchSize, GpuSystemGraph, RdgBufferId, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard, RenderContext,
};

pub(super) struct WavefrontInput<const IRRADIANCE: bool> {
    pub(super) resources: Resources<IRRADIANCE>,
    pub(super) pipes: ProbePipelines,
    pub(super) pc: Push,
    pub(super) world: Option<ComputeBuffer>,
    pub(super) sky_sh_id: RdgBufferId,
}

pub(super) fn record_wavefront<const IRRADIANCE: bool>(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    mut input: WavefrontInput<IRRADIANCE>,
) -> Result<()> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    let Resources {
        data,
        work,
        tiles,
        scratch,
    } = input.resources;
    let f = env.frame_buffers();
    let t = &env.gpu_scene.viewport.targets;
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
    input.pc.probes = hits_queue.address;
    input.pc.brdf = shade_queue.address;
    input.pc.probe_count = u32::try_from(max_hits)?;

    env.reset_indirect_queues(
        rdg,
        pick::<IRRADIANCE>("ResetRadianceQueues", "ResetIrradianceQueues"),
        RdgQueue::Graphics,
        &[hits_queue, shade_queue],
    )?;

    // Stage 1: Trace primary rays.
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
    rdg.add_system(
        pick::<IRRADIANCE>("RadianceTrace", "IrradianceTrace"),
        RdgQueue::Graphics,
        Vec::new(),
        trace_bufs,
        DispatchSize::indirect(tiles.id).command(input.pipes.trace_rays, &input.pc, true),
        false,
    );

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
        (input.sky_sh_id, Read),
    ];
    input.pc.exitance = bb.read_exitance(&mut decode_bufs)?;
    for b in [&t.vis64_buf, &t.surface_buf] {
        decode_bufs.push((rdg.track_buffer(b.handle), Read));
    }
    if let Some(c) = input.world {
        decode_bufs.push((c.id, Read));
    }
    env.secondary_reads(rdg, &mut decode_bufs);
    rdg.add_system(
        pick::<IRRADIANCE>("RadianceDecodeHits", "IrradianceDecodeHits"),
        RdgQueue::Graphics,
        decode_imgs,
        decode_bufs,
        DispatchSize::indirect(hits_queue.id).command(input.pipes.decode_hits, &input.pc, false),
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
        (input.sky_sh_id, Read),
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
