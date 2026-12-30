//! RHI Thread execution loop: Dedicated Transfer DMA + Multi-Queue Async Compute Fork/Join submit.

use super::batch::{
    BatchMetrics, BatchQueue, BatchRecordArgs, FrameSyncState, PresentSubmit, SubmitScratch,
    record_batch, submit_transfer_batch,
};
use super::frame_slot::{FrameSlot, FrameTimelines};
use super::present::acquire_swapchain_image;
use super::{RhiMsg, RhiStats};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice, create_timeline_semaphore};
use crate::profiler::GpuProfiler;
use crate::resources::{BindlessHeap, DeferredDeletionQueue};
use crate::swapchain::{SwapchainImage, VulkanSwapchain};
use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Receiver, Sender};
use engine_rhi::{
    Extent2D, ImageHandle, ImageLayout, RhiFramePacket, RhiQueueKind, RhiSubmitBatch,
    StagingImageCopyCmd,
};
use std::sync::{Arc, Mutex, atomic::AtomicU64};
use std::time::Instant;

pub(super) struct RhiLoopArgs {
    pub device: Arc<VulkanDevice>,
    pub bindless: Arc<BindlessHeap>,
    pub deletion_queue: Arc<DeferredDeletionQueue>,
    pub swapchain: Option<VulkanSwapchain>,
    pub last_stats: Arc<Mutex<RhiStats>>,
    pub desired_extent: Arc<AtomicU64>,
    pub output: GpuProfiler,
}

struct BatchExecPlan<'a> {
    slot_idx: usize,
    tr: engine_core::trace::TraceFrame<'a>,
    batches: &'a [RhiSubmitBatch],
    xfer_img_copies: &'a [&'a StagingImageCopyCmd],
    gfx_img_copies: &'a [&'a StagingImageCopyCmd],
    wait_transfer_val: u64,
    target_tl: u64,
    present_blit_src: Option<(ImageHandle, Extent2D)>,
    acquired_present: Option<SwapchainImage>,
}

struct RhiExecutor {
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    deletion_queue: Arc<DeferredDeletionQueue>,
    swapchain: Option<VulkanSwapchain>,
    last_stats: Arc<Mutex<RhiStats>>,
    desired_extent: Arc<AtomicU64>,
    slots: Vec<FrameSlot>,
    scratch: SubmitScratch,
    // Dedicated Graphics -> AsyncCompute Fork timeline semaphore (preserves monotonic `graphics_timeline`!)
    fork_timeline: vk::Semaphore,
    fork_tl_val: u64,
    total_submitted: u64,
    last_submitted_tl: u64,
    need_recreate: bool,
}

impl RhiExecutor {
    fn new(args: RhiLoopArgs) -> Result<Self> {
        let slots = (0..MAX_FRAMES_IN_FLIGHT)
            .map(|_| FrameSlot::new(&args.device, &args.output))
            .collect::<Result<Vec<_>>>()?;
        let fork_timeline = create_timeline_semaphore(&args.device.device)?;
        Ok(Self {
            device: args.device,
            bindless: args.bindless,
            deletion_queue: args.deletion_queue,
            swapchain: args.swapchain,
            last_stats: args.last_stats,
            desired_extent: args.desired_extent,
            slots,
            scratch: SubmitScratch::default(),
            fork_timeline,
            fork_tl_val: 0,
            total_submitted: 0,
            last_submitted_tl: 0,
            need_recreate: false,
        })
    }

    fn flush(&mut self) -> Result<()> {
        // Resolve in submission order so latest() sees the newest sample.
        let mut order = std::array::from_fn::<_, MAX_FRAMES_IN_FLIGHT, _>(|i| i);
        order.sort_unstable_by_key(|&i| self.slots[i].timelines.graphics);
        let mut targets = FrameTimelines::default();
        for slot in &self.slots {
            targets.graphics = targets.graphics.max(slot.timelines.graphics);
            targets.compute = targets.compute.max(slot.timelines.compute);
            targets.transfer = targets.transfer.max(slot.timelines.transfer);
        }
        targets.wait(&self.device)?;
        for i in order {
            self.slots[i].profile.resolve();
        }
        if let Some(sc) = self.swapchain.as_mut() {
            sc.reap_completed();
        }
        let done_tl = self.device.completed_graphics_timeline()?;
        self.deletion_queue.collect(done_tl);
        self.bindless.reclaim_completed(done_tl);
        Ok(())
    }

    fn execute_batches(
        &mut self,
        plan: &BatchExecPlan<'_>,
    ) -> Result<(BatchMetrics, Option<[u32; 2]>, FrameTimelines)> {
        let slot = &mut self.slots[plan.slot_idx];
        let first_gfx_idx = plan
            .batches
            .iter()
            .position(|b| b.queue == RhiQueueKind::Graphics)
            .unwrap();
        let last_gfx_idx = plan
            .batches
            .iter()
            .rposition(|b| b.queue == RhiQueueKind::Graphics)
            .unwrap();
        slot.graphics.reset()?;
        if let Some(compute) = slot.compute.as_mut()
            && plan
                .batches
                .iter()
                .any(|b| b.queue == RhiQueueKind::AsyncCompute)
        {
            compute.reset()?;
        }
        // If RDG emitted in-graph Transfer batches AND no prologue DMA reset this slot yet, reset it now.
        if plan.wait_transfer_val == 0
            && self.device.queues.has_dedicated_transfer
            && plan
                .batches
                .iter()
                .any(|b| b.queue == RhiQueueKind::Transfer)
        {
            slot.transfer.reset()?;
        }

        let mut metrics = BatchMetrics::default();
        let mut present_source = None;
        self.scratch.batch_signals.clear();
        self.scratch.batch_signals.resize(plan.batches.len(), None);
        let mut sync = FrameSyncState {
            scratch: &mut self.scratch,
            last_submitted_tl: self.last_submitted_tl,
            wait_transfer_val: plan.wait_transfer_val,
            target_tl: plan.target_tl,
            first_gfx_idx,
            last_gfx_idx,
            last_frame_compute_tl: 0,
            last_frame_transfer_tl: plan.wait_transfer_val,
            profile_enabled: slot.profile.enabled(),
            fork_timeline: self.fork_timeline,
            fork_tl_val: &mut self.fork_tl_val,
        };
        let mut present = PresentSubmit {
            swapchain: self.swapchain.as_mut(),
            image_available: slot.image_available,
            acquired: plan.acquired_present,
            blit_src: plan.present_blit_src,
            need_recreate: &mut self.need_recreate,
            present_source: &mut present_source,
            presented: false,
        };

        let submit_result = (|| -> Result<()> {
            for (b_idx, batch) in plan.batches.iter().enumerate() {
                let queue = BatchQueue::resolve(batch.queue, &self.device.queues);
                let _batch = plan.tr.span("RHI", queue.span_name());
                plan.tr.mark(
                    "RHI",
                    "Batch",
                    &[
                        ("index", b_idx as u64),
                        ("waits", batch.wait_batches.len() as u64),
                        ("passes", batch.passes.len() as u64),
                    ],
                );
                let cmd = record_batch(
                    &self.device,
                    &self.bindless,
                    slot,
                    &BatchRecordArgs {
                        batch_idx: b_idx,
                        queue,
                        batch,
                        is_first_gfx: b_idx == first_gfx_idx,
                        is_last_gfx: b_idx == last_gfx_idx,
                        xfer_img_copies: plan.xfer_img_copies,
                        gfx_img_copies: plan.gfx_img_copies,
                        present_blit_src: plan.present_blit_src,
                        acquired_present: plan.acquired_present,
                    },
                    &mut sync.scratch.rec_state,
                    &mut metrics,
                )?;
                sync.submit_batch(&self.device, b_idx, queue, batch, cmd, &mut present)?;
            }
            Ok(())
        })();
        if let Err(err) = submit_result {
            if !present.presented
                && let (Some(dst), Some(sc)) = (present.acquired, present.swapchain)
            {
                sc.release_image(dst);
            }
            return Err(err);
        }

        let timelines = FrameTimelines {
            graphics: plan.target_tl,
            compute: sync.last_frame_compute_tl,
            transfer: sync.last_frame_transfer_tl,
        };
        Ok((metrics, present_source, timelines))
    }

    fn submit_frame(
        &mut self,
        packet: RhiFramePacket,
        target_tl: u64,
        wait_completion: bool,
    ) -> Result<RhiStats> {
        let t0 = Instant::now();
        let frame_index = packet.frame_index;
        let trace = self.device.trace.clone();
        let tr = trace.frame(frame_index);
        let _submit = tr.span("RHI", "SubmitFrame");
        tr.mark("RHI", "Packet", &[("timeline", target_tl)]);
        // Index by monotonic submission sequence (matching `RenderWorker::submission_seq`) so
        // repeated `frame_index` packets (e.g. multi-viewport) never alias an active FrameSlot.
        let slot_idx = (self.total_submitted as usize) % MAX_FRAMES_IN_FLIGHT;

        if let Some(resources) = &packet.resources {
            resources
                .before_execute(target_tl)
                .inspect_err(|err| resources.record_rejection(err))?;
        }
        // Wait ONLY for this frame slot's previous execution (Frame N - MAX_FRAMES_IN_FLIGHT),
        // NEVER blocking on Frame N - 1 which is currently executing on the GPU!
        let wait = tr.span("RHI", "WaitSlot");
        self.slots[slot_idx].timelines.wait(&self.device)?;
        drop(wait);
        self.slots[slot_idx].profile.resolve();
        self.slots[slot_idx].profile.begin(&packet);
        let completed_tl = self.device.completed_graphics_timeline()?;
        self.deletion_queue.collect(completed_tl);
        self.bindless.reclaim_completed(completed_tl);

        // 1. Optional Dedicated Transfer Queue DMA batch for buffers & fresh (`UNDEFINED`) images!
        // Vulkan 1.3 spec forbids `SHADER_READ_ONLY_OPTIMAL` transitions on a transfer-only
        // queue family:
        // - Fresh `UNDEFINED` images copy on `transfer_queue` in `TRANSFER_DST_OPTIMAL`,
        //   then transition `TRANSFER_DST_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` at the prologue
        //   of `first_gfx_idx` (after waiting on `transfer_timeline`)!
        // - In-place tile patches (`old_layout != UNDEFINED`, e.g. SVT Physical Tile Atlases)
        //   record directly at the prologue of `first_gfx_idx` (ordered cleanly after Frame N-1).
        let (xfer_img_copies, gfx_img_copies): (Vec<_>, Vec<_>) = if packet.image_copies.is_empty()
        {
            (Vec::new(), Vec::new())
        } else {
            packet
                .image_copies
                .iter()
                .partition(|ic| ic.old_layout == ImageLayout::Undefined)
        };
        let transfer_copies = (packet.transfer_copies.len() + packet.image_copies.len()) as u32;
        let wait_transfer_val = {
            let slot = &mut self.slots[slot_idx];
            submit_transfer_batch(
                &self.device,
                &mut slot.transfer,
                &mut slot.profile,
                &packet.transfer_copies,
                &xfer_img_copies,
                self.last_submitted_tl,
            )?
        };

        // 2a. Coalesced Swapchain resize + safe bounded-timeout acquire (never freezes on drag-resize!)
        let acquired_present =
            if let (Some(_), Some(sc)) = (packet.present_blit_src, self.swapchain.as_mut()) {
                acquire_swapchain_image(
                    sc,
                    &self.desired_extent,
                    &mut self.need_recreate,
                    self.slots[slot_idx].image_available,
                )?
            } else {
                None
            };

        // 2. Multi-Queue Primary Command Buffer Assembly + Async Compute Fork/Join Submission!
        let (metrics, present_source, timelines) = self.execute_batches(&BatchExecPlan {
            slot_idx,
            tr,
            batches: &packet.batches,
            xfer_img_copies: &xfer_img_copies,
            gfx_img_copies: &gfx_img_copies,
            wait_transfer_val,
            target_tl,
            present_blit_src: packet.present_blit_src,
            acquired_present,
        })?;

        self.slots[slot_idx].timelines = timelines;
        self.last_submitted_tl = target_tl;
        self.total_submitted += 1;

        if wait_completion {
            self.slots[slot_idx].timelines.wait(&self.device)?;
            self.slots[slot_idx].profile.resolve();
        }

        let stats = RhiStats {
            frame_index,
            last_submit_ms: t0.elapsed().as_secs_f32() * 1000.0,
            total_frames_submitted: self.total_submitted,
            secondary_cmdbufs_executed: metrics.secondary_executed,
            transfer_copies_executed: transfer_copies,
            barriers_input: metrics.barriers_input,
            barriers_submitted: metrics.barriers_submitted,
            bind_calls_saved: metrics.bind_calls_saved,
            present_source,
        };
        *self.last_stats.lock().unwrap() = stats;
        Ok(stats)
    }

    fn shutdown(mut self, return_swapchain: Option<Sender<Option<VulkanSwapchain>>>) -> Result<()> {
        let idle = self.device.wait_idle();
        self.deletion_queue.collect(u64::MAX);
        self.bindless.reclaim_completed(u64::MAX);
        unsafe {
            self.device
                .device
                .destroy_semaphore(self.fork_timeline, None)
        };
        idle?;
        if let Some(done) = return_swapchain {
            let _ = done.send(self.swapchain.take());
        }
        Ok(())
    }
}

pub(super) fn rhi_thread_loop(
    args: RhiLoopArgs,
    rx: Receiver<RhiMsg>,
    worker: &mut super::replies::Worker,
) -> Result<()> {
    let mut executor = RhiExecutor::new(args)?;
    let mut return_swapchain: Option<Sender<Option<VulkanSwapchain>>> = None;

    while let Ok(msg) = rx.recv() {
        match msg {
            RhiMsg::Shutdown => break,
            RhiMsg::ShutdownTakeSwapchain { done } => {
                return_swapchain = Some(done);
                break;
            }
            RhiMsg::Flush { done } => {
                let _ = done.send(executor.flush());
            }
            RhiMsg::SubmitFrame {
                packet,
                target_tl,
                completion,
            } => {
                let frame_index = packet.frame_index;
                let res = executor.submit_frame(packet, target_tl, completion.is_some());
                let reply = |result| {
                    if let Some(done) = completion {
                        // The caller may already have abandoned its reply.
                        let _ = done.send(result);
                    }
                };
                if let Err(error) = res {
                    worker.fail_with_reply(format!("frame {frame_index}: {error:#}"), || {
                        eprintln!("[RHI] frame submission failed: {error:#}");
                        reply(Err(error));
                    });
                    break;
                }
                reply(res);
            }
        }
    }

    // Reject blocked or racing producers as soon as the worker stops reading.
    drop(rx);
    executor.shutdown(return_swapchain)
}
