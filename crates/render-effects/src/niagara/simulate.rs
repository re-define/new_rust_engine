//! Niagara AsyncCompute particle simulation, indirect arg finalization, and 256-bucket depth sort.

use super::state::{
    ALPHA_DEPTH_BUCKETS, ALPHA_SCATTER_DISPATCH_OFFSET, NiagaraFrameInfo, NiagaraGpuState,
    NiagaraSimPush, SIM_DISPATCH_OFFSET,
};
use crate::pipelines::NiagaraPipelines;
use anyhow::Result;
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue,
    RenderBlackboard, RenderContext,
};
use engine_vfx::{GPU_VFX_MAX_PARTICLES, VfxFramePacket};

#[derive(Clone, Copy)]
struct SimBuffers {
    particles: RdgBufferId,
    table: RdgBufferId,
    state: RdgBufferId,
    alive_in: RdgBufferId,
    alive_out: RdgBufferId,
    emitters: RdgBufferId,
    spawns: RdgBufferId,
    buckets: RdgBufferId,
    alpha_unsorted: RdgBufferId,
    alpha_sorted: RdgBufferId,
    alive_add: RdgBufferId,
}

fn add_compute(
    rdg: &mut GpuSystemGraph,
    name: &'static str,
    buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
    cmd: GpuCommand,
) {
    rdg.add_system(name, RdgQueue::AsyncCompute, vec![], buffers, cmd, false);
}

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    vfx: &VfxFramePacket,
    state: &NiagaraGpuState,
    pipes: &NiagaraPipelines,
) -> Result<()> {
    let max_particles = u64::from(GPU_VFX_MAX_PARTICLES);
    let alive_alpha = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ALPHA,
        max_particles,
    )?;
    let alive_alpha_unsorted = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ALPHA_UNSORTED,
        max_particles,
    )?;
    let alpha_buckets = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALPHA_BUCKETS,
        ALPHA_DEPTH_BUCKETS * 2,
    )?;
    let alive_add = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ADD,
        max_particles,
    )?;
    let uploads = state.uploads.lock().unwrap().prepare(env, vfx)?;
    debug_assert!(uploads.ribbon_add_count <= uploads.ribbons.count);
    let in_idx = uploads.step.alive_index;
    let alive_in_buf = &state.alive_ping_pong[in_idx];
    let alive_out_buf = &state.alive_ping_pong[in_idx ^ 1];
    let buf = SimBuffers {
        particles: rdg.track_buffer(state.particles_buf.handle),
        table: rdg.track_buffer(state.emitter_table_buf.handle),
        state: rdg.track_buffer(state.state_buf.handle),
        alive_in: rdg.track_buffer(alive_in_buf.handle),
        alive_out: rdg.track_buffer(alive_out_buf.handle),
        emitters: rdg.track_buffer(uploads.emitters.handle),
        spawns: rdg.track_buffer(uploads.spawns.handle),
        buckets: alpha_buckets.id,
        alpha_unsorted: alive_alpha_unsorted.id,
        alpha_sorted: alive_alpha.id,
        alive_add: alive_add.id,
    };
    let pc = NiagaraSimPush {
        particles_bda: state.particles_buf.device_address,
        state_bda: state.state_buf.device_address,
        emitter_table_bda: state.emitter_table_buf.device_address,
        frame_emitters_bda: uploads.emitters.address,
        spawns_bda: uploads.spawns.address,
        alive_in_bda: alive_in_buf.device_address,
        alive_out_bda: alive_out_buf.device_address,
        alive_alpha_bda: alive_alpha.address,
        alive_add_bda: alive_add.address,
        alive_alpha_unsorted_bda: alive_alpha_unsorted.address,
        alpha_buckets_bda: alpha_buckets.address,
        cam_shift: uploads.step.camera_shift,
        dt: vfx.dt.clamp(0.0, 0.05),
        time_s: vfx.time_s,
        spawn_count: uploads.spawns.count,
        emitter_count: uploads.emitters.count,
        pad0: 0,
    };

    record_sim_passes(rdg, pipes, &pc, buf, uploads.step.reset);
    record_sort(rdg, pipes, &pc, buf);

    for id in [buf.particles, buf.table, buf.state, buf.alive_out] {
        rdg.mark_external_buffer_output(id);
    }

    bb.insert_slot::<NiagaraFrameInfo>(NiagaraFrameInfo {
        ribbon_add_count: uploads.ribbon_add_count,
        ribbon_alpha_count: uploads.ribbons.count - uploads.ribbon_add_count,
        time_s: vfx.time_s,
        ribbons_handle: uploads.ribbons.handle,
        ribbons_bda: uploads.ribbons.address,
        alive_alpha,
        alive_add,
    });
    Ok(())
}

fn record_sim_passes(
    rdg: &mut GpuSystemGraph,
    pipes: &NiagaraPipelines,
    pc: &NiagaraSimPush,
    buf: SimBuffers,
    reset: bool,
) {
    if reset {
        add_compute(
            rdg,
            "NiagaraResetPool",
            vec![
                (buf.particles, RdgBufferUsage::ComputeStorageWrite),
                (buf.table, RdgBufferUsage::ComputeStorageWrite),
                (buf.state, RdgBufferUsage::ComputeStorageWrite),
            ],
            GpuCommand::compute(
                pipes.niagara_reset,
                pc,
                [GPU_VFX_MAX_PARTICLES.div_ceil(64), 1, 1],
            ),
        );
    }

    add_compute(
        rdg,
        "NiagaraClearIndirect",
        vec![
            (buf.emitters, RdgBufferUsage::ComputeStorageRead),
            (buf.table, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.state, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.buckets, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(pipes.niagara_clear_indirect, pc, [1, 1, 1]),
    );

    if pc.spawn_count > 0 {
        add_compute(
            rdg,
            "NiagaraSpawn",
            vec![
                (buf.table, RdgBufferUsage::ComputeStorageRead),
                (buf.spawns, RdgBufferUsage::ComputeStorageRead),
                (buf.particles, RdgBufferUsage::ComputeStorageReadWrite),
                (buf.alive_in, RdgBufferUsage::ComputeStorageReadWrite),
                (buf.state, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::compute(pipes.niagara_spawn, pc, [pc.spawn_count, 1, 1]),
        );
    }

    add_compute(
        rdg,
        "NiagaraFinalizeSimArgs",
        vec![(buf.state, RdgBufferUsage::ComputeStorageReadWrite)],
        GpuCommand::compute(pipes.niagara_finalize_sim_args, pc, [1, 1, 1]),
    );

    add_compute(
        rdg,
        "NiagaraSimulate",
        vec![
            (buf.table, RdgBufferUsage::ComputeStorageRead),
            (buf.alive_in, RdgBufferUsage::ComputeStorageRead),
            (buf.alive_out, RdgBufferUsage::ComputeStorageWrite),
            (buf.particles, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.state, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.buckets, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.alpha_unsorted, RdgBufferUsage::ComputeStorageWrite),
            (buf.alive_add, RdgBufferUsage::ComputeStorageWrite),
        ],
        DispatchSize::Indirect {
            args_buffer: buf.state,
            args_offset: SIM_DISPATCH_OFFSET,
        }
        .command(pipes.niagara_simulate, pc, false),
    );
}

fn record_sort(
    rdg: &mut GpuSystemGraph,
    pipes: &NiagaraPipelines,
    pc: &NiagaraSimPush,
    buf: SimBuffers,
) {
    add_compute(
        rdg,
        "NiagaraAlphaPrefix",
        vec![
            (buf.state, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.buckets, RdgBufferUsage::ComputeStorageReadWrite),
        ],
        GpuCommand::compute(pipes.niagara_alpha_prefix, pc, [1, 1, 1]),
    );

    add_compute(
        rdg,
        "NiagaraAlphaScatter",
        vec![
            (buf.state, RdgBufferUsage::ComputeStorageRead),
            (buf.alpha_unsorted, RdgBufferUsage::ComputeStorageRead),
            (buf.buckets, RdgBufferUsage::ComputeStorageReadWrite),
            (buf.alpha_sorted, RdgBufferUsage::ComputeStorageWrite),
        ],
        DispatchSize::Indirect {
            args_buffer: buf.state,
            args_offset: ALPHA_SCATTER_DISPATCH_OFFSET,
        }
        .command(pipes.niagara_alpha_scatter, pc, false),
    );
}
