//! Niagara AsyncCompute particle simulation, indirect arg finalization, and 256-bucket depth sort.

use super::state::{NiagaraFrameInfo, NiagaraGpuState, NiagaraSimPush};
use crate::pipelines::NiagaraPipelines;
use anyhow::Result;
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderBlackboard,
    RenderContext,
};
use engine_vfx::{
    GPU_VFX_MAX_EMITTERS, GPU_VFX_MAX_PARTICLES, GPU_VFX_MAX_RIBBON_QUADS,
    GPU_VFX_MAX_SPAWN_BATCHES, VfxFramePacket,
};
use std::sync::atomic::Ordering;

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    vfx: &VfxFramePacket,
    state: &NiagaraGpuState,
    pipes: &NiagaraPipelines,
) -> Result<()> {
    let slot = env.frame_slot() & 1;
    let emitter_count = vfx.emitters.len().min(GPU_VFX_MAX_EMITTERS as usize);
    let spawn_count = vfx.spawns.len().min(GPU_VFX_MAX_SPAWN_BATCHES as usize);
    let ribbon_count = vfx.ribbon_quads.len().min(GPU_VFX_MAX_RIBBON_QUADS as usize);

    let (
        emitters_handle,
        emitters_bda,
        spawns_handle,
        spawns_bda,
        ribbons_handle,
        ribbons_bda,
        ribbon_add_count,
        ribbon_alpha_count,
    ) = {
        let mut uploads_guard = state.uploads.lock().unwrap();
        let uploads = &mut *uploads_guard;
        if emitter_count > 0 {
            uploads.emitters_buf[slot]
                .write_mapped(0, bytemuck::cast_slice(&vfx.emitters[..emitter_count]))?;
        }
        if spawn_count > 0 {
            uploads.spawns_buf[slot]
                .write_mapped(0, bytemuck::cast_slice(&vfx.spawns[..spawn_count]))?;
        }
        let (mut add_cnt, mut alpha_cnt) = (0u32, 0u32);
        if ribbon_count > 0 {
            const SMOKE_STYLE: u32 = engine_vfx::VfxRibbonStyle::SmokeTrail as u32;
            uploads.ribbon_scratch.clear();
            for q in &vfx.ribbon_quads[..ribbon_count] {
                if (q.params[0].round() as u32) != SMOKE_STYLE {
                    uploads.ribbon_scratch.push(*q);
                    add_cnt += 1;
                }
            }
            for q in &vfx.ribbon_quads[..ribbon_count] {
                if (q.params[0].round() as u32) == SMOKE_STYLE {
                    uploads.ribbon_scratch.push(*q);
                    alpha_cnt += 1;
                }
            }
            let scratch_bytes = bytemuck::cast_slice(&uploads.ribbon_scratch);
            uploads.ribbons_buf[slot].write_mapped(0, scratch_bytes)?;
        }
        (
            uploads.emitters_buf[slot].handle,
            uploads.emitters_buf[slot].device_address,
            uploads.spawns_buf[slot].handle,
            uploads.spawns_buf[slot].device_address,
            uploads.ribbons_buf[slot].handle,
            uploads.ribbons_buf[slot].device_address,
            add_cnt,
            alpha_cnt,
        )
    };

    let cur_cam = env.snapshot.camera.world_pos;
    let reset = vfx.reset_pool
        || env.snapshot.time.resets_history()
        || !state.initialized.swap(true, Ordering::AcqRel);
    let cam_shift = {
        let mut guard = state.prev_cam_pos.lock().unwrap();
        let shift = match *guard {
            Some(prev) if !reset => (prev - cur_cam).as_vec3(),
            _ => glam::Vec3::ZERO,
        };
        *guard = Some(cur_cam);
        shift
    };

    let in_idx = (state.ping_parity.fetch_xor(1, Ordering::AcqRel) & 1) as usize;
    let out_idx = in_idx ^ 1;
    let alive_in_buf = &state.alive_ping_pong[in_idx];
    let alive_out_buf = &state.alive_ping_pong[out_idx];

    let p_id = rdg.track_buffer(state.particles_buf.handle);
    let et_id = rdg.track_buffer(state.emitter_table_buf.handle);
    let s_id = rdg.track_buffer(state.state_buf.handle);
    let ain_id = rdg.track_buffer(alive_in_buf.handle);
    let aout_id = rdg.track_buffer(alive_out_buf.handle);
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
    let alpha_buckets = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALPHA_BUCKETS,
        256 * 2,
    )?;
    let alive_add = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::NIAGARA_ALIVE_ADD,
        u64::from(GPU_VFX_MAX_PARTICLES),
    )?;
    let a_id = alive_alpha.id;
    let au_id = alive_alpha_unsorted.id;
    let b_id = alpha_buckets.id;
    let add_id = alive_add.id;
    let em_id = rdg.track_buffer(emitters_handle);
    let sp_id = rdg.track_buffer(spawns_handle);

    let pc = NiagaraSimPush {
        particles_bda: state.particles_buf.device_address,
        state_bda: state.state_buf.device_address,
        emitter_table_bda: state.emitter_table_buf.device_address,
        frame_emitters_bda: emitters_bda,
        spawns_bda,
        alive_in_bda: alive_in_buf.device_address,
        alive_out_bda: alive_out_buf.device_address,
        alive_alpha_bda: alive_alpha.address,
        alive_add_bda: alive_add.address,
        alive_alpha_unsorted_bda: alive_alpha_unsorted.address,
        alpha_buckets_bda: alpha_buckets.address,
        cam_shift: cam_shift.to_array(),
        dt: vfx.dt.clamp(0.0, 0.05),
        time_s: vfx.time_s,
        spawn_count: spawn_count as u32,
        emitter_count: emitter_count as u32,
        pad0: 0,
    };

    if reset {
        rdg.add_system(
            "NiagaraResetPool",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (p_id, RdgBufferUsage::ComputeStorageWrite),
                (et_id, RdgBufferUsage::ComputeStorageWrite),
                (s_id, RdgBufferUsage::ComputeStorageWrite),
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
            (em_id, RdgBufferUsage::ComputeStorageRead),
            (et_id, RdgBufferUsage::ComputeStorageReadWrite),
            (s_id, RdgBufferUsage::ComputeStorageReadWrite),
            (b_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(pipes.niagara_clear_indirect, &pc, [1, 1, 1]),
        false,
    );

    if spawn_count > 0 {
        rdg.add_system(
            "NiagaraSpawn",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (et_id, RdgBufferUsage::ComputeStorageRead),
                (sp_id, RdgBufferUsage::ComputeStorageRead),
                (p_id, RdgBufferUsage::ComputeStorageReadWrite),
                (ain_id, RdgBufferUsage::ComputeStorageReadWrite),
                (s_id, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::compute(pipes.niagara_spawn, &pc, [spawn_count as u32, 1, 1]),
            false,
        );
    }

    rdg.add_system(
        "NiagaraFinalizeSimArgs",
        RdgQueue::AsyncCompute,
        vec![],
        vec![(s_id, RdgBufferUsage::ComputeStorageReadWrite)],
        GpuCommand::compute(pipes.niagara_finalize_sim_args, &pc, [1, 1, 1]),
        false,
    );

    rdg.add_system(
        "NiagaraSimulate",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (et_id, RdgBufferUsage::ComputeStorageRead),
            (ain_id, RdgBufferUsage::ComputeStorageRead),
            (aout_id, RdgBufferUsage::ComputeStorageWrite),
            (p_id, RdgBufferUsage::ComputeStorageReadWrite),
            (s_id, RdgBufferUsage::ComputeStorageReadWrite),
            (b_id, RdgBufferUsage::ComputeStorageReadWrite),
            (au_id, RdgBufferUsage::ComputeStorageWrite),
            (add_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        DispatchSize::Indirect {
            args_buffer: s_id,
            args_offset: 64,
        }
        .command(pipes.niagara_simulate, &pc, false),
        false,
    );

    rdg.add_system(
        "NiagaraAlphaPrefix",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (s_id, RdgBufferUsage::ComputeStorageReadWrite),
            (b_id, RdgBufferUsage::ComputeStorageReadWrite),
        ],
        GpuCommand::compute(pipes.niagara_alpha_prefix, &pc, [1, 1, 1]),
        false,
    );

    rdg.add_system(
        "NiagaraAlphaScatter",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (s_id, RdgBufferUsage::ComputeStorageRead),
            (au_id, RdgBufferUsage::ComputeStorageRead),
            (b_id, RdgBufferUsage::ComputeStorageReadWrite),
            (a_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        DispatchSize::Indirect {
            args_buffer: s_id,
            args_offset: 48,
        }
        .command(pipes.niagara_alpha_scatter, &pc, false),
        false,
    );

    rdg.mark_external_buffer_output(p_id);
    rdg.mark_external_buffer_output(et_id);
    rdg.mark_external_buffer_output(s_id);
    rdg.mark_external_buffer_output(aout_id);

    bb.insert_custom(NiagaraFrameInfo {
        ribbon_add_count,
        ribbon_alpha_count,
        time_s: vfx.time_s,
        ribbons_handle,
        ribbons_bda,
        alive_alpha,
        alive_add,
    });
    Ok(())
}
