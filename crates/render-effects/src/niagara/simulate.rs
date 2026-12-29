//! Niagara AsyncCompute particle simulation, indirect arg finalization, and 256-bucket depth sort.

use super::state::{NiagaraFrameInfo, NiagaraGpuState, NiagaraSimPush};
use crate::pipelines::NiagaraPipelines;
use anyhow::Result;
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue,
    RenderBlackboard, RenderContext,
};
use engine_vfx::{GPU_VFX_MAX_PARTICLES, VfxFramePacket};

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    vfx: &VfxFramePacket,
    state: &NiagaraGpuState,
    pipes: &NiagaraPipelines,
) -> Result<()> {
    let alive_alpha = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ALPHA,
        u64::from(GPU_VFX_MAX_PARTICLES),
    )?;
    let alive_alpha_unsorted = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ALPHA_UNSORTED,
        u64::from(GPU_VFX_MAX_PARTICLES),
    )?;
    let alpha_buckets =
        env.transient_buffer_typed(rdg, engine_render_core::buf::NIAGARA_ALPHA_BUCKETS, 256 * 2)?;
    let alive_add = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ADD,
        u64::from(GPU_VFX_MAX_PARTICLES),
    )?;
    let uploads = state.uploads.lock().unwrap().prepare(env, vfx)?;
    let in_idx = uploads.step.alive_index;
    let alive_in_buf = &state.alive_ping_pong[in_idx];
    let alive_out_buf = &state.alive_ping_pong[in_idx ^ 1];
    let particles_id = rdg.track_buffer(state.particles_buf.handle);
    let table_id = rdg.track_buffer(state.emitter_table_buf.handle);
    let state_id = rdg.track_buffer(state.state_buf.handle);
    let input_id = rdg.track_buffer(alive_in_buf.handle);
    let output_id = rdg.track_buffer(alive_out_buf.handle);
    let emitters_id = rdg.track_buffer(uploads.emitters.handle);
    let spawns_id = rdg.track_buffer(uploads.spawns.handle);
    let buckets_id = alpha_buckets.id;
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

    if uploads.step.reset {
        rdg.add_system(
            "NiagaraResetPool",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (particles_id, RdgBufferUsage::ComputeStorageWrite),
                (table_id, RdgBufferUsage::ComputeStorageWrite),
                (state_id, RdgBufferUsage::ComputeStorageWrite),
            ],
            GpuCommand::compute(
                pipes.niagara_reset,
                &pc,
                [GPU_VFX_MAX_PARTICLES.div_ceil(64), 1, 1],
            ),
            false,
        );
    }

    rdg.add_system(
        "NiagaraClearIndirect",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (emitters_id, RdgBufferUsage::ComputeStorageRead),
            (table_id, RdgBufferUsage::ComputeStorageReadWrite),
            (state_id, RdgBufferUsage::ComputeStorageReadWrite),
            (buckets_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(pipes.niagara_clear_indirect, &pc, [1, 1, 1]),
        false,
    );

    if pc.spawn_count > 0 {
        rdg.add_system(
            "NiagaraSpawn",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (table_id, RdgBufferUsage::ComputeStorageRead),
                (spawns_id, RdgBufferUsage::ComputeStorageRead),
                (particles_id, RdgBufferUsage::ComputeStorageReadWrite),
                (input_id, RdgBufferUsage::ComputeStorageReadWrite),
                (state_id, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::compute(pipes.niagara_spawn, &pc, [pc.spawn_count, 1, 1]),
            false,
        );
    }

    rdg.add_system(
        "NiagaraFinalizeSimArgs",
        RdgQueue::AsyncCompute,
        vec![],
        vec![(state_id, RdgBufferUsage::ComputeStorageReadWrite)],
        GpuCommand::compute(pipes.niagara_finalize_sim_args, &pc, [1, 1, 1]),
        false,
    );

    rdg.add_system(
        "NiagaraSimulate",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (table_id, RdgBufferUsage::ComputeStorageRead),
            (input_id, RdgBufferUsage::ComputeStorageRead),
            (output_id, RdgBufferUsage::ComputeStorageWrite),
            (particles_id, RdgBufferUsage::ComputeStorageReadWrite),
            (state_id, RdgBufferUsage::ComputeStorageReadWrite),
            (buckets_id, RdgBufferUsage::ComputeStorageReadWrite),
            (alive_alpha_unsorted.id, RdgBufferUsage::ComputeStorageWrite),
            (alive_add.id, RdgBufferUsage::ComputeStorageWrite),
        ],
        DispatchSize::Indirect {
            args_buffer: state_id,
            args_offset: 64,
        }
        .command(pipes.niagara_simulate, &pc, false),
        false,
    );

    record_sort(
        rdg,
        pipes,
        &pc,
        state_id,
        buckets_id,
        alive_alpha_unsorted.id,
        alive_alpha.id,
    );

    rdg.mark_external_buffer_output(particles_id);
    rdg.mark_external_buffer_output(table_id);
    rdg.mark_external_buffer_output(state_id);
    rdg.mark_external_buffer_output(output_id);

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

fn record_sort(
    rdg: &mut GpuSystemGraph,
    pipes: &NiagaraPipelines,
    pc: &NiagaraSimPush,
    state_id: RdgBufferId,
    buckets_id: RdgBufferId,
    unsorted_id: RdgBufferId,
    sorted_id: RdgBufferId,
) {
    rdg.add_system(
        "NiagaraAlphaPrefix",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (state_id, RdgBufferUsage::ComputeStorageReadWrite),
            (buckets_id, RdgBufferUsage::ComputeStorageReadWrite),
        ],
        GpuCommand::compute(pipes.niagara_alpha_prefix, pc, [1, 1, 1]),
        false,
    );

    rdg.add_system(
        "NiagaraAlphaScatter",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (state_id, RdgBufferUsage::ComputeStorageRead),
            (unsorted_id, RdgBufferUsage::ComputeStorageRead),
            (buckets_id, RdgBufferUsage::ComputeStorageReadWrite),
            (sorted_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        DispatchSize::Indirect {
            args_buffer: state_id,
            args_offset: 48,
        }
        .command(pipes.niagara_alpha_scatter, pc, false),
        false,
    );
}
