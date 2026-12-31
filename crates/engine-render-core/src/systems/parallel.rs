//! Worker-parallel secondary command buffer recording and diagnostic RDG resource labeling.

use crate::{GpuSceneCache, GpuSystemGraph, RdgCompileReport, RenderBlackboard};
use anyhow::Result;
use engine_jobs::WorkerPool;
use engine_rhi::{BarrierPlan, CompiledPassSubmit, RhiFramePacket, RhiQueueKind};
use engine_rhi_vulkan::{BindlessHeap, VulkanDevice, WorkerCommandPools};

/// Minimum contiguous compute/transfer/barrier run length worth splitting across worker threads.
const MIN_PARALLEL_COMPUTE_RUN: usize = 8;

#[inline]
fn is_parallel_secondary_eligible(pass: &CompiledPassSubmit) -> bool {
    matches!(
        pass,
        CompiledPassSubmit::ComputeDispatch { .. }
            | CompiledPassSubmit::ComputeDispatchIndirect { .. }
            | CompiledPassSubmit::BarrierOnly { .. }
            | CompiledPassSubmit::FillBuffer { .. }
            | CompiledPassSubmit::CopyBuffer { .. }
    )
}

/// Record long contiguous runs of compute/transfer passes inside Graphics batches concurrently
/// across `WorkerPool` into Vulkan Secondary Command Buffers (`CompiledPassSubmit::ParallelSecondary`).
pub(super) fn parallel_record_compute_batches(
    packet: &mut RhiFramePacket,
    report: &mut RdgCompileReport,
    device: &VulkanDevice,
    bindless: &BindlessHeap,
    workers: &WorkerPool,
    cmd_pools: &WorkerCommandPools,
    frame_slot: usize,
) -> Result<()> {
    let resources = &mut packet.resources;
    for batch in &mut packet.batches {
        if batch.queue != RhiQueueKind::Graphics || batch.passes.len() < MIN_PARALLEL_COMPUTE_RUN {
            continue;
        }
        let queue = batch.queue;
        let old_passes = std::mem::take(&mut batch.passes);
        let mut new_passes = Vec::with_capacity(old_passes.len());
        let mut run_buf: Vec<CompiledPassSubmit> = Vec::new();

        let mut flush_run = |run: &mut Vec<CompiledPassSubmit>,
                             out: &mut Vec<CompiledPassSubmit>,
                             report: &mut RdgCompileReport|
         -> Result<()> {
            if run.len() < MIN_PARALLEL_COMPUTE_RUN {
                out.append(run);
                return Ok(());
            }
            // Audit every folded pass BEFORE replacing the run with `ParallelSecondary`,
            // so indirect args buffers, CopyBuffer, and FillBuffer never bypass validation.
            if let Some(audit) = resources.as_deref_mut() {
                for pass in run.iter() {
                    if let Err(err) = audit.audit_pass(queue, pass) {
                        audit.record_rejection(&err);
                        return Err(err);
                    }
                }
            }
            let recorded = workers.try_map_chunks_with_priority(
                engine_jobs::JobPriority::High,
                run,
                |chunk, ctx| {
                    let sec = cmd_pools.acquire_secondary(ctx.worker_index, frame_slot)?;
                    engine_rhi_vulkan::record_parallel_secondary_slice(device, bindless, sec, chunk)
                },
            )?;
            let pass_count = run.len() as u32;
            let mut secondary_cmds = Vec::with_capacity(recorded.len());
            let mut bind_calls_saved = 0u32;
            let mut barriers_input = 0u32;
            let mut barriers_submitted = 0u32;
            for (cmd, saved, b_in, b_out) in recorded {
                secondary_cmds.push(cmd);
                bind_calls_saved += saved;
                barriers_input += b_in;
                barriers_submitted += b_out;
            }
            report.parallel_recorded_passes += pass_count as usize;
            report.parallel_secondary_cmds += secondary_cmds.len();
            out.push(CompiledPassSubmit::ParallelSecondary {
                name: format!("ParallelCompute({pass_count} passes)").into(),
                barriers: BarrierPlan::default(),
                barriers_input,
                barriers_submitted,
                bind_calls_saved,
                secondary_cmds,
            });
            run.clear();
            Ok(())
        };

        for pass in old_passes {
            if is_parallel_secondary_eligible(&pass) {
                run_buf.push(pass);
            } else {
                flush_run(&mut run_buf, &mut new_passes, report)?;
                new_passes.push(pass);
            }
        }
        flush_run(&mut run_buf, &mut new_passes, report)?;
        batch.passes = new_passes;
    }
    Ok(())
}

/// Resolve diagnostic names for all frame targets and scene buffers only when capturing an RDG graph.
pub(super) fn label_rdg_resources(
    gpu: &mut GpuSystemGraph,
    board: &RenderBlackboard,
    scene: &GpuSceneCache,
    slot: usize,
) {
    let targets = &scene.viewport.targets;
    let world = &scene.world;
    let frame = &scene.slots.frame_bufs[slot];
    macro_rules! images { ($($name:ident),*) => {$(gpu.name_image(board.$name, stringify!($name));)*} }
    macro_rules! buffers { ($obj:ident,$($name:ident),*) => {$(gpu.name_buffer($obj.$name.handle, stringify!($name));)*} }
    images!(gbuf_normal, depth_reverse_z, motion_vectors);
    if let Some(taa) = board.slot::<crate::TaaHistorySlot>() {
        gpu.name_image(taa.prev, "taa_history_prev");
        gpu.name_image(taa.next, "taa_history_next");
    }
    buffers!(
        targets,
        readback_rgba8,
        vis64_buf,
        shading_mask_buf,
        mat_pixel_list_buf,
        hiz_pyramid_buf
    );
    buffers!(
        world,
        mesh_table_buf,
        assembly_transforms_buf,
        instances_gpu_buf,
        material_table_buf
    );
    buffers!(
        frame,
        camera_buf,
        dirty_patches_buf,
        prev_models_buf,
        skins_gpu_buf,
        lights_buf,
        light_grid_buf,
        world_lights,
        world_light_grid,
        world_surface_buf,
        cluster_args_buf,
        cluster_vis_pass1_buf,
        cluster_vis_pass2_buf,
        cluster_soft_tri_pass1_buf,
        cluster_soft_tri_pass2_buf,
        brick_vis_pass1_buf,
        brick_vis_pass2_buf,
        brick_soft_pass1_buf,
        brick_soft_pass2_buf,
        brick_depth_buckets_buf,
        visible_main_buf,
        visible_pass2_buf,
        indirect_template_buf,
        indirect_main_buf,
        indirect_pass2_buf,
        indirect_near_buf,
        indirect_far_buf,
        vis_frame_buf,
        vsm_frame_buf,
        atmosphere_buf,
        stylized_buf,
        feedback_buf,
        geom_page_used_bits_buf,
        geom_page_used_bits_readback_buf,
        rvt_table_buf,
        feedback_readback_buf
    );
    for (&name, entry) in targets.compute_buffers.lock().unwrap().iter() {
        gpu.name_buffer(entry.buffer.handle, name);
    }
    if let Some(buf) = &targets.readback_visibility {
        gpu.name_buffer(buf.handle, "visibility_readback");
    }
}
