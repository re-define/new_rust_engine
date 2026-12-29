//! RHI Thread execution loop: Dedicated Transfer DMA + Multi-Queue Async Compute Fork/Join submit.

use super::batch::{
    BatchMetrics, BatchQueue, BatchRecordArgs, FrameSyncState, PresentSubmit, record_batch,
    submit_transfer_batch,
};
use super::frame_slot::{FrameSlot, FrameTimelines};
use super::present::acquire_swapchain_image;
use super::{RhiMsg, RhiStats};
use crate::commands::{RhiFramePacket, RhiQueueKind};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice, create_timeline_semaphore};
use crate::profiler::GpuProfiler;
use crate::resources::{BindlessHeap, DeferredDeletionQueue};
use crate::swapchain::VulkanSwapchain;
use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Receiver, Sender};
use engine_rhi::ImageLayout;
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

struct RhiExecutor {
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    deletion_queue: Arc<DeferredDeletionQueue>,
    swapchain: Option<VulkanSwapchain>,
    last_stats: Arc<Mutex<RhiStats>>,
    desired_extent: Arc<AtomicU64>,
    slots: Vec<FrameSlot>,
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
        let done_tl = self.device.completed_graphics_timeline()?;
        self.deletion_queue.collect(done_tl);
        self.bindless.reclaim_completed(done_tl);
        Ok(())
    }

    fn submit_frame(
        &mut self,
        packet: RhiFramePacket,
        target_tl: u64,
        wait_completion: bool,
    ) -> Result<RhiStats> {
        let t0 = Instant::now();
        let frame_index = packet.frame_index;
        let tr = self.device.trace.frame(frame_index);
        let _submit = tr.span("RHI", "SubmitFrame");
        tr.mark("RHI", "Packet", &[("timeline", target_tl)]);
        let slot = &mut self.slots[(frame_index as usize) % MAX_FRAMES_IN_FLIGHT];

        if let Some(resources) = &packet.resources {
            resources
                .before_execute(target_tl)
                .inspect_err(|err| resources.record_rejection(err))?;
        }
        // Wait ONLY for this frame slot's previous execution (Frame N - MAX_FRAMES_IN_FLIGHT),
        // NEVER blocking on Frame N - 1 which is currently executing on the GPU!
        let wait = tr.span("RHI", "WaitSlot");
        slot.timelines.wait(&self.device)?;
        drop(wait);
        slot.profile.resolve();
        slot.profile.begin(&packet);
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
        let (xfer_img_copies, gfx_img_copies): (Vec<_>, Vec<_>) = packet
            .image_copies
            .iter()
            .partition(|ic| ic.old_layout == ImageLayout::Undefined);
        let transfer_copies = (packet.transfer_copies.len() + packet.image_copies.len()) as u32;
        let wait_transfer_val = submit_transfer_batch(
            &self.device,
            &mut slot.transfer,
            &mut slot.profile,
            &packet.transfer_copies,
            &xfer_img_copies,
            self.last_submitted_tl,
        )?;

        // 2a. Coalesced Swapchain resize + safe bounded-timeout acquire (never freezes on drag-resize!)
        let acquired_present =
            if let (Some(_), Some(sc)) = (packet.present_blit_src, self.swapchain.as_mut()) {
                acquire_swapchain_image(
                    sc,
                    &self.desired_extent,
                    &mut self.need_recreate,
                    slot.image_available,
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
        slot.graphics.reset()?;
        if self.device.queues.has_dedicated_compute
            && batches
                .iter()
                .any(|b| b.queue == RhiQueueKind::AsyncCompute)
        {
            slot.compute.reset()?;
        }
        // If RDG emitted in-graph Transfer batches AND no prologue DMA reset this slot yet, reset it now.
        if wait_transfer_val == 0
            && self.device.queues.has_dedicated_transfer
            && batches.iter().any(|b| b.queue == RhiQueueKind::Transfer)
        {
            slot.transfer.reset()?;
        }

        let mut metrics = BatchMetrics::default();
        let mut present_source = None;
        let mut sync = FrameSyncState {
            batch_signals: vec![None; batches.len()],
            last_submitted_tl: self.last_submitted_tl,
            wait_transfer_val,
            target_tl,
            first_gfx_idx,
            last_gfx_idx,
            last_frame_compute_tl: 0,
            last_frame_transfer_tl: wait_transfer_val,
            profile_enabled: slot.profile.enabled(),
            fork_timeline: self.fork_timeline,
            fork_tl_val: &mut self.fork_tl_val,
        };
        let mut present = PresentSubmit {
            swapchain: self.swapchain.as_ref(),
            image_available: slot.image_available,
            acquired: acquired_present,
            blit_src: packet.present_blit_src,
            need_recreate: &mut self.need_recreate,
            present_source: &mut present_source,
        };

        for (b_idx, batch) in batches.iter().enumerate() {
            let queue = BatchQueue::resolve(batch.queue, &self.device.queues);
            let _batch = tr.span("RHI", queue.span_name());
            tr.mark(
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
                    xfer_img_copies: &xfer_img_copies,
                    gfx_img_copies: &gfx_img_copies,
                    present_blit_src: packet.present_blit_src,
                    acquired_present,
                },
                &mut metrics,
            )?;
            sync.submit_batch(&self.device, b_idx, queue, batch, cmd, &mut present)?;
        }

        slot.timelines = FrameTimelines {
            graphics: target_tl,
            compute: sync.last_frame_compute_tl,
            transfer: sync.last_frame_transfer_tl,
        };
        self.last_submitted_tl = target_tl;
        self.total_submitted += 1;

        if wait_completion {
            slot.timelines.wait(&self.device)?;
            slot.profile.resolve();
        }

        let stats = RhiStats {
            frame_index,
            last_submit_ms: t0.elapsed().as_secs_f32() * 1000.0,
            total_frames_submitted: self.total_submitted,
            secondary_cmdbufs_executed: metrics.secondary_executed,
            parallel_secondary_cmds: metrics.parallel_secondary_cmds,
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
