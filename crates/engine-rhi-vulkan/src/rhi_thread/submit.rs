//! RHI Thread execution loop: Dedicated Transfer DMA + Multi-Queue Async Compute Fork/Join submit.

use super::present::{acquire_swapchain_image, record_swapchain_blit};
use super::{RhiMsg, RhiStats, record, uploads};
use crate::batch_pool::BatchPool;
use crate::commands::{RhiQueueKind, StagingCopyCmd, StagingImageCopyCmd};
use crate::convert::{vk_buffer, vk_stage_flags};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use crate::profiler::{GpuPassKind, GpuProfiler, GpuQueue, TimestampSlot};
use crate::resources::{BindlessHeap, DeferredDeletionQueue};
use crate::swapchain::VulkanSwapchain;
use anyhow::Result;
use ash::vk;
use crossbeam_channel::Receiver;
use engine_rhi::ImageLayout;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

#[allow(clippy::too_many_arguments)]
fn submit_transfer_batch(
    device: &VulkanDevice,
    xfer_pool: &mut BatchPool,
    profile: &mut TimestampSlot,
    transfer_copies: &[StagingCopyCmd],
    xfer_img_copies: &[&StagingImageCopyCmd],
    last_submitted_tl: u64,
) -> Result<u64> {
    if transfer_copies.is_empty() && xfer_img_copies.is_empty() {
        return Ok(0);
    }
    xfer_pool.reset()?;
    let (xfer_cmd, _) = xfer_pool.next(0)?;
    unsafe {
        device.device.begin_command_buffer(
            xfer_cmd,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )?;
        let dma_queue = if device.queues.has_dedicated_transfer {
            GpuQueue::Transfer
        } else {
            GpuQueue::Graphics
        };
        profile.begin_batch(xfer_cmd, None, dma_queue, &[]);
        for cp in transfer_copies {
            let region = [vk::BufferCopy2::default()
                .src_offset(cp.src_offset)
                .dst_offset(cp.dst_offset)
                .size(cp.size)];
            let copy_info = vk::CopyBufferInfo2::default()
                .src_buffer(vk_buffer(cp.src_buffer))
                .dst_buffer(vk_buffer(cp.dst_buffer))
                .regions(&region);
            device.device.cmd_copy_buffer2(xfer_cmd, &copy_info);
        }
        if !transfer_copies.is_empty() {
            profile.mark(xfer_cmd, "UploadBuffers", GpuPassKind::Copy);
        }
        if !xfer_img_copies.is_empty() {
            uploads::copy(&device.device, xfer_cmd, xfer_img_copies);
            profile.mark(xfer_cmd, "UploadImages", GpuPassKind::Copy);
        }
        device.device.end_command_buffer(xfer_cmd)?;
    }
    let wait_transfer_val = device
        .transfer_timeline_value
        .fetch_add(1, Ordering::AcqRel)
        + 1;
    let cb_info = [vk::CommandBufferSubmitInfo::default().command_buffer(xfer_cmd)];
    let mut xfer_waits = Vec::new();
    // Synchronize shared GPU-buffer overwrites (e.g. material/mesh tables) against Frame N-1!
    if !transfer_copies.is_empty() && last_submitted_tl > 0 {
        xfer_waits.push(
            vk::SemaphoreSubmitInfo::default()
                .semaphore(device.graphics_timeline)
                .value(last_submitted_tl)
                .stage_mask(vk::PipelineStageFlags2::COPY),
        );
    }
    let sig_info = [vk::SemaphoreSubmitInfo::default()
        .semaphore(device.transfer_timeline)
        .value(wait_transfer_val)
        .stage_mask(if profile.enabled() {
            vk::PipelineStageFlags2::ALL_COMMANDS
        } else {
            vk::PipelineStageFlags2::COPY
        })];
    let submit = [vk::SubmitInfo2::default()
        .wait_semaphore_infos(&xfer_waits)
        .command_buffer_infos(&cb_info)
        .signal_semaphore_infos(&sig_info)];
    let _lock = device.transfer_lock().lock().unwrap();
    unsafe {
        device
            .device
            .queue_submit2(device.transfer_queue, &submit, vk::Fence::null())?;
    }
    Ok(wait_transfer_val)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rhi_thread_loop(
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    deletion_queue: Arc<DeferredDeletionQueue>,
    mut swapchain: Option<VulkanSwapchain>,
    rx: Receiver<RhiMsg>,
    last_stats: Arc<std::sync::Mutex<RhiStats>>,
    desired_extent: Arc<AtomicU64>,
    output: GpuProfiler,
    fault: &std::sync::OnceLock<String>,
) -> Result<()> {
    let mut gfx_pools = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
    let mut comp_pools = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
    let mut xfer_pools = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
    let mut img_avail_sems = [vk::Semaphore::null(); MAX_FRAMES_IN_FLIGHT];
    // Per-swapchain-image render-finished semaphores (avoids reuse hazards under MAILBOX pipelining)
    let mut render_done_sems: Vec<vk::Semaphore> = Vec::new();
    let mut slot_timelines = [0u64; MAX_FRAMES_IN_FLIGHT];
    let mut slot_compute_timelines = [0u64; MAX_FRAMES_IN_FLIGHT];
    let mut slot_transfer_timelines = [0u64; MAX_FRAMES_IN_FLIGHT];

    // Dedicated Graphics -> AsyncCompute Fork timeline semaphore (preserves monotonic `graphics_timeline`!)
    let mut fork_tl_type = vk::SemaphoreTypeCreateInfo::default()
        .semaphore_type(vk::SemaphoreType::TIMELINE)
        .initial_value(0);
    let fork_timeline = unsafe {
        device.device.create_semaphore(
            &vk::SemaphoreCreateInfo::default().push_next(&mut fork_tl_type),
            None,
        )
    }?;
    let mut fork_tl_val: u64 = 0;

    for sem in &mut img_avail_sems {
        *sem = unsafe {
            device
                .device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        }?;
        gfx_pools.push(BatchPool::new(device.clone(), device.queues.graphics)?);
        comp_pools.push(BatchPool::new(device.clone(), device.queues.compute)?);
        xfer_pools.push(BatchPool::new(device.clone(), device.queues.transfer)?);
    }

    let mut timings: [TimestampSlot; MAX_FRAMES_IN_FLIGHT] =
        std::array::from_fn(|_| TimestampSlot::new(device.clone(), output.clone()));
    let mut total_submitted = 0u64;
    let mut last_submitted_tl = 0u64;
    let mut need_recreate = false;

    let mut return_swapchain: Option<crossbeam_channel::Sender<Option<VulkanSwapchain>>> = None;
    while let Ok(msg) = rx.recv() {
        match msg {
            RhiMsg::Shutdown => break,
            RhiMsg::ShutdownTakeSwapchain { done } => {
                return_swapchain = Some(done);
                break;
            }
            RhiMsg::Flush { done } => {
                let res = (|| -> Result<()> {
                    if last_submitted_tl > 0 {
                        device.wait_timeline(device.graphics_timeline, last_submitted_tl)?;
                    }
                    // Flush also retires the last two frames which won't have a slot reuse.
                    let mut order = std::array::from_fn::<_, MAX_FRAMES_IN_FLIGHT, _>(|i| i);
                    order.sort_unstable_by_key(|&i| slot_timelines[i]);
                    for i in order {
                        if timings[i].enabled() {
                            if slot_compute_timelines[i] > 0 {
                                device.wait_timeline(
                                    device.compute_timeline,
                                    slot_compute_timelines[i],
                                )?;
                            }
                            if slot_transfer_timelines[i] > 0 {
                                device.wait_timeline(
                                    device.transfer_timeline,
                                    slot_transfer_timelines[i],
                                )?;
                            }
                            timings[i].resolve();
                        }
                    }
                    Ok(())
                })();
                if res.is_ok()
                    && let Ok(done_tl) = device.completed_graphics_timeline()
                {
                    deletion_queue.collect(done_tl);
                    bindless.reclaim_completed(done_tl);
                }
                let _ = done.send(res);
            }
            RhiMsg::SubmitFrame {
                packet,
                target_tl,
                completion,
            } => {
                let t0 = Instant::now();
                let frame_index = packet.frame_index;
                let tr = device.trace.frame(frame_index);
                let _submit = tr.span("RHI", "SubmitFrame");
                tr.mark("RHI", "Packet", &[("timeline", target_tl)]);
                let slot = (frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
                let res = (|| -> Result<RhiStats> {
                    if let Some(resources) = &packet.resources {
                        resources
                            .before_execute(target_tl)
                            .inspect_err(|err| resources.record_rejection(err))?;
                    }
                    // Wait ONLY for this frame slot's previous execution (Frame N - MAX_FRAMES_IN_FLIGHT),
                    // NEVER blocking on Frame N - 1 which is currently executing on the GPU!
                    let wait = tr.span("RHI", "WaitSlot");
                    if slot_timelines[slot] > 0 {
                        device.wait_timeline(device.graphics_timeline, slot_timelines[slot])?;
                    }
                    if slot_compute_timelines[slot] > 0 {
                        device
                            .wait_timeline(device.compute_timeline, slot_compute_timelines[slot])?;
                    }
                    if slot_transfer_timelines[slot] > 0 {
                        device.wait_timeline(
                            device.transfer_timeline,
                            slot_transfer_timelines[slot],
                        )?;
                    }
                    drop(wait);
                    let profile = &mut timings[slot];
                    profile.resolve();
                    profile.begin(&packet);
                    let completed_tl = device.completed_graphics_timeline()?;
                    deletion_queue.collect(completed_tl);
                    bindless.reclaim_completed(completed_tl);

                    // 1. Optional Dedicated Transfer Queue DMA batch for buffers & fresh (`UNDEFINED`) images!
                    // Vulkan 1.3 spec forbids `SHADER_READ_ONLY_OPTIMAL` transitions on a transfer-only
                    // queue family:
                    // - Fresh `UNDEFINED` images copy on `transfer_queue` in `TRANSFER_DST_OPTIMAL`,
                    //   then transition `TRANSFER_DST_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` at the prologue
                    //   of `first_gfx_idx` (after waiting on `transfer_timeline`)!
                    // - In-place tile patches (`old_layout != UNDEFINED`, e.g. SVT Physical Tile Atlases)
                    //   record directly at the prologue of `first_gfx_idx` (ordered cleanly after Frame N-1).
                    let (xfer_img_copies, gfx_img_copies): (Vec<_>, Vec<_>) = packet
                        .image_copies
                        .iter()
                        .partition(|ic| ic.old_layout == ImageLayout::Undefined);
                    let transfer_copies =
                        (packet.transfer_copies.len() + packet.image_copies.len()) as u32;
                    let wait_transfer_val = submit_transfer_batch(
                        &device,
                        &mut xfer_pools[slot],
                        profile,
                        &packet.transfer_copies,
                        &xfer_img_copies,
                        last_submitted_tl,
                    )?;

                    // 2a. Coalesced Swapchain resize + safe bounded-timeout acquire (never freezes on drag-resize!)
                    let acquired_present = if let (Some(_), Some(sc)) =
                        (packet.present_blit_src, swapchain.as_mut())
                    {
                        acquire_swapchain_image(
                            sc,
                            &desired_extent,
                            &mut need_recreate,
                            img_avail_sems[slot],
                        )?
                    } else {
                        None
                    };

                    // 2. Multi-Queue Primary Command Buffer Assembly + Async Compute Fork/Join Submission!
                    let batches = packet.batches;
                    let first_gfx_idx = batches
                        .iter()
                        .position(|b| b.queue == RhiQueueKind::Graphics)
                        .unwrap();
                    let last_gfx_idx = batches
                        .iter()
                        .rposition(|b| b.queue == RhiQueueKind::Graphics)
                        .unwrap();
                    gfx_pools[slot].reset()?;
                    if device.queues.has_dedicated_compute
                        && batches
                            .iter()
                            .any(|b| b.queue == RhiQueueKind::AsyncCompute)
                    {
                        comp_pools[slot].reset()?;
                    }
                    // If RDG emitted in-graph Transfer batches AND no prologue DMA reset xfer_pools yet, reset it now.
                    if wait_transfer_val == 0
                        && device.queues.has_dedicated_transfer
                        && batches.iter().any(|b| b.queue == RhiQueueKind::Transfer)
                    {
                        xfer_pools[slot].reset()?;
                    }
                    let present_sem = if let Some((img_idx, _, _)) = acquired_present {
                        let need = (img_idx as usize) + 1;
                        while render_done_sems.len() < need {
                            render_done_sems.push(unsafe {
                                device
                                    .device
                                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                            }?);
                        }
                        Some(render_done_sems[img_idx as usize])
                    } else {
                        None
                    };

                    let mut secondary_executed = 0u32;
                    let mut parallel_secondary_cmds = 0u32;
                    let mut barriers_input = 0u32;
                    let mut barriers_submitted = 0u32;
                    let mut bind_calls_saved = 0u32;
                    let mut present_source = None;
                    let mut batch_signals: Vec<Option<(vk::Semaphore, u64)>> =
                        vec![None; batches.len()];
                    let mut last_frame_compute_tl: u64 = 0;
                    let mut last_frame_transfer_tl: u64 = wait_transfer_val;

                    for (b_idx, batch) in batches.iter().enumerate() {
                        let is_async = batch.queue == RhiQueueKind::AsyncCompute
                            && device.queues.has_dedicated_compute;
                        let is_transfer = batch.queue == RhiQueueKind::Transfer
                            && device.queues.has_dedicated_transfer;
                        let _batch = tr.span(
                            "RHI",
                            if is_async {
                                "ComputeBatch"
                            } else if is_transfer {
                                "TransferBatch"
                            } else {
                                "GraphicsBatch"
                            },
                        );
                        tr.mark(
                            "RHI",
                            "Batch",
                            &[
                                ("index", b_idx as u64),
                                ("waits", batch.wait_batches.len() as u64),
                                ("passes", batch.passes.len() as u64),
                            ],
                        );
                        let pool = if is_async {
                            &mut comp_pools[slot]
                        } else if is_transfer {
                            &mut xfer_pools[slot]
                        } else {
                            &mut gfx_pools[slot]
                        };
                        let (cmd, ev_bank) = pool.next(batch.used_split_events)?;
                        unsafe {
                            device.device.begin_command_buffer(
                                cmd,
                                &vk::CommandBufferBeginInfo::default()
                                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                            )?;

                            let queue = if is_async {
                                GpuQueue::AsyncCompute
                            } else if is_transfer {
                                GpuQueue::Transfer
                            } else {
                                GpuQueue::Graphics
                            };
                            profile.begin_batch(cmd, Some(b_idx), queue, &batch.wait_batches);
                            // Fresh image DMA has completed. Patch resident atlases on graphics
                            // after the preceding frame's shader reads.
                            if b_idx == first_gfx_idx {
                                if !xfer_img_copies.is_empty() {
                                    uploads::make_sampled(&device.device, cmd, &xfer_img_copies);
                                    profile.mark(
                                        cmd,
                                        "TransitionUploadedImages",
                                        GpuPassKind::Barrier,
                                    );
                                }
                                if !gfx_img_copies.is_empty() {
                                    uploads::copy(&device.device, cmd, &gfx_img_copies);
                                    uploads::make_sampled(&device.device, cmd, &gfx_img_copies);
                                    profile.mark(cmd, "PatchResidentImages", GpuPassKind::Copy);
                                }
                            }

                            let mut rec_state = record::RecordState::default();
                            for pass in &batch.passes {
                                let (sec, par_sec, fold) = record::record_pass(
                                    &device,
                                    &bindless,
                                    cmd,
                                    ev_bank,
                                    pass,
                                    &mut rec_state,
                                );
                                secondary_executed += sec;
                                parallel_secondary_cmds += par_sec;
                                barriers_input += fold.input_barriers as u32;
                                barriers_submitted += fold.output_barriers as u32;
                                profile.end_pass(cmd, pass);
                            }
                            bind_calls_saved += rec_state.bind_calls_saved;

                            // Optional Swapchain Blit on the final Graphics batch
                            if b_idx == last_gfx_idx
                                && let (Some((src_img, src_ext)), Some((_, dst_img, dst_ext))) =
                                    (packet.present_blit_src, acquired_present)
                            {
                                record_swapchain_blit(
                                    &device.device,
                                    cmd,
                                    src_img,
                                    src_ext,
                                    dst_img,
                                    dst_ext,
                                );
                                profile.mark(cmd, "SwapchainBlit", GpuPassKind::Blit);
                            }

                            // Reset used Split Barrier Events at batch epilogue (after all WaitSplitEvent
                            // consumers finished — synchronized with next frame slot reuse via timeline wait!)
                            if !ev_bank.is_empty() {
                                let reset_stage = if is_async {
                                    vk::PipelineStageFlags2::COMPUTE_SHADER
                                } else if is_transfer {
                                    vk::PipelineStageFlags2::ALL_TRANSFER
                                } else {
                                    vk::PipelineStageFlags2::ALL_COMMANDS
                                };
                                for &event in ev_bank {
                                    device.device.cmd_reset_event2(cmd, event, reset_stage);
                                }
                                profile.mark(cmd, "ResetSplitEvents", GpuPassKind::ResetEvent);
                            }

                            device.device.end_command_buffer(cmd)?;
                        }

                        // Build exact Vulkan 1.3 Timeline Semaphore wait/signal lists for this batch
                        let mut wait_infos = Vec::new();
                        let starts_frame = b_idx == first_gfx_idx
                            || ((is_async || is_transfer) && batch.wait_batches.is_empty());
                        let async_stages = vk::PipelineStageFlags2::COMPUTE_SHADER
                            | vk::PipelineStageFlags2::TRANSFER
                            | if device.rt_khr.is_some() {
                                vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR
                            } else {
                                vk::PipelineStageFlags2::NONE
                            };
                        if starts_frame {
                            let start_stage = if is_async {
                                async_stages
                            } else if is_transfer {
                                vk::PipelineStageFlags2::ALL_TRANSFER
                            } else {
                                vk::PipelineStageFlags2::ALL_COMMANDS
                            };
                            if last_submitted_tl > 0 {
                                wait_infos.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(device.graphics_timeline)
                                        .value(last_submitted_tl)
                                        .stage_mask(start_stage),
                                );
                            }
                            if wait_transfer_val > 0 {
                                wait_infos.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(device.transfer_timeline)
                                        .value(wait_transfer_val)
                                        .stage_mask(start_stage),
                                );
                            }
                        }
                        for &(dep_idx, wait_stage) in &batch.wait_batches {
                            if let Some((sem, val)) = batch_signals.get(dep_idx).copied().flatten()
                            {
                                wait_infos.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(sem)
                                        .value(val)
                                        .stage_mask(vk_stage_flags(wait_stage)),
                                );
                            }
                        }
                        if b_idx == last_gfx_idx && acquired_present.is_some() {
                            wait_infos.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(img_avail_sems[slot])
                                    .stage_mask(
                                        vk::PipelineStageFlags2::BLIT
                                            | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                                    ),
                            );
                        }

                        let mut sig_infos = Vec::new();
                        if is_async {
                            let c_val =
                                device.compute_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
                            sig_infos.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(device.compute_timeline)
                                    .value(c_val)
                                    .stage_mask(if profile.enabled() {
                                        vk::PipelineStageFlags2::ALL_COMMANDS
                                    } else {
                                        async_stages
                                    }),
                            );
                            batch_signals[b_idx] = Some((device.compute_timeline, c_val));
                            last_frame_compute_tl = c_val;
                        } else if is_transfer {
                            let t_val = device
                                .transfer_timeline_value
                                .fetch_add(1, Ordering::AcqRel)
                                + 1;
                            sig_infos.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(device.transfer_timeline)
                                    .value(t_val)
                                    .stage_mask(if profile.enabled() {
                                        vk::PipelineStageFlags2::ALL_COMMANDS
                                    } else {
                                        vk::PipelineStageFlags2::ALL_TRANSFER
                                    }),
                            );
                            batch_signals[b_idx] = Some((device.transfer_timeline, t_val));
                            last_frame_transfer_tl = t_val;
                        } else {
                            if batch.needs_signal {
                                fork_tl_val += 1;
                                sig_infos.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(fork_timeline)
                                        .value(fork_tl_val)
                                        .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                                );
                                batch_signals[b_idx] = Some((fork_timeline, fork_tl_val));
                            }
                            if b_idx == last_gfx_idx {
                                sig_infos.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(device.graphics_timeline)
                                        .value(target_tl)
                                        .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                                );
                                if let Some(psem) = present_sem {
                                    sig_infos.push(
                                        vk::SemaphoreSubmitInfo::default()
                                            .semaphore(psem)
                                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                                    );
                                }
                            }
                        }

                        let cb_info = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
                        let submit = [vk::SubmitInfo2::default()
                            .wait_semaphore_infos(&wait_infos)
                            .command_buffer_infos(&cb_info)
                            .signal_semaphore_infos(&sig_infos)];

                        if is_async {
                            let _lock = device.compute_queue_lock.lock().unwrap();
                            unsafe {
                                device.device.queue_submit2(
                                    device.compute_queue,
                                    &submit,
                                    vk::Fence::null(),
                                )?;
                            }
                        } else if is_transfer {
                            let _lock = device.transfer_lock().lock().unwrap();
                            unsafe {
                                device.device.queue_submit2(
                                    device.transfer_queue,
                                    &submit,
                                    vk::Fence::null(),
                                )?;
                            }
                        } else {
                            let _lock = device.graphics_queue_lock.lock().unwrap();
                            unsafe {
                                device.device.queue_submit2(
                                    device.graphics_queue,
                                    &submit,
                                    vk::Fence::null(),
                                )?;
                            }
                            if b_idx == last_gfx_idx
                                && let (Some((img_idx, _, _)), Some(psem), Some(sc)) =
                                    (acquired_present, present_sem, swapchain.as_mut())
                            {
                                match sc.present(device.graphics_queue, psem, img_idx) {
                                    Ok(suboptimal) => {
                                        present_source = packet
                                            .present_blit_src
                                            .map(|(_, size)| [size.width, size.height]);
                                        need_recreate |= suboptimal;
                                    }
                                    Err(err) => {
                                        if matches!(
                                            err.downcast_ref::<vk::Result>().copied(),
                                            Some(
                                                vk::Result::ERROR_OUT_OF_DATE_KHR
                                                    | vk::Result::ERROR_SURFACE_LOST_KHR
                                            )
                                        ) {
                                            // Defer recreation until outside the queue lock.
                                            need_recreate = true;
                                        } else {
                                            return Err(err);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let next_tl = target_tl;
                    slot_timelines[slot] = next_tl;
                    slot_compute_timelines[slot] = last_frame_compute_tl;
                    slot_transfer_timelines[slot] = last_frame_transfer_tl;
                    last_submitted_tl = next_tl;
                    total_submitted += 1;

                    if completion.is_some() {
                        device.wait_timeline(device.graphics_timeline, next_tl)?;
                        if profile.enabled() {
                            if last_frame_compute_tl > 0 {
                                device.wait_timeline(
                                    device.compute_timeline,
                                    last_frame_compute_tl,
                                )?;
                            }
                            if last_frame_transfer_tl > 0 {
                                device.wait_timeline(
                                    device.transfer_timeline,
                                    last_frame_transfer_tl,
                                )?;
                            }
                        }
                        profile.resolve();
                    }

                    let stats = RhiStats {
                        frame_index,
                        last_submit_ms: t0.elapsed().as_secs_f32() * 1000.0,
                        total_frames_submitted: total_submitted,
                        secondary_cmdbufs_executed: secondary_executed,
                        parallel_secondary_cmds,
                        transfer_copies_executed: transfer_copies,
                        barriers_input,
                        barriers_submitted,
                        bind_calls_saved,
                        present_source,
                    };
                    *last_stats.lock().unwrap() = stats;
                    Ok(stats)
                })();

                if let Err(e) = &res {
                    let _ = fault.set(format!("frame {frame_index}: {e:#}"));
                    eprintln!("[RHI] frame submission failed: {e:#}");
                }
                if let Some(reply) = completion {
                    let _ = reply.send(res);
                }
                if fault.get().is_some() {
                    break;
                }
            }
        }
    }

    let _ = device.wait_idle();
    deletion_queue.collect(u64::MAX);
    bindless.reclaim_completed(u64::MAX);
    unsafe { device.device.destroy_semaphore(fork_timeline, None) };
    for sem in img_avail_sems {
        unsafe { device.device.destroy_semaphore(sem, None) };
    }
    for sem in render_done_sems {
        unsafe { device.device.destroy_semaphore(sem, None) };
    }
    if let Some(done) = return_swapchain {
        let _ = done.send(swapchain.take());
    }
    Ok(())
}
