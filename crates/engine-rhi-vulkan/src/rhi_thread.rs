mod batch;
mod frame_slot;
mod present;
mod record;
mod replies;
mod submit;
#[cfg(test)]
mod tests;
mod uploads;

use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use crate::profiler::GpuProfiler;
use crate::resources::{BindlessHeap, DeferredDeletionQueue};
use crate::swapchain::VulkanSwapchain;
use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Sender, bounded};
use engine_rhi::RhiFramePacket;
use present::pack_extent;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::thread::{self, JoinHandle};

pub use record::record_parallel_secondary_slice;

#[derive(Clone, Copy, Debug, Default)]
pub struct RhiStats {
    /// Packet associated with this sample. Valid after the first submission.
    pub frame_index: u64,
    pub last_submit_ms: f32,
    pub total_frames_submitted: u64,
    pub secondary_cmdbufs_executed: u32,
    pub transfer_copies_executed: u32,
    /// Logical Sync2 barriers before global memory barrier folding.
    pub barriers_input: u32,
    /// Physical Vulkan Sync2 barriers actually submitted after folding.
    pub barriers_submitted: u32,
    /// Redundant `vkCmdBindDescriptorSets` / `vkCmdBindPipeline` calls elided by bind-state caching.
    pub bind_calls_saved: u32,
    /// Source extent of a blit accepted by vkQueuePresentKHR. No value for
    /// offscreen work, a skipped acquisition or an unsuccessful present.
    pub present_source: Option<[u32; 2]>,
}

enum RhiMsg {
    SubmitFrame {
        packet: RhiFramePacket,
        target_tl: u64,
        completion: Option<Sender<Result<RhiStats>>>,
    },
    Flush {
        done: Sender<Result<()>>,
    },
    ShutdownTakeSwapchain {
        done: Sender<Option<VulkanSwapchain>>,
    },
    Shutdown,
}

/// Dedicated RHI Thread owning Vulkan Primary Command Buffers, Queue Submission (`vkQueueSubmit2`),
/// Dedicated Transfer DMA submission, Swapchain Present, and Timeline-gated Deferred Deletion.
pub struct RhiThread {
    pub gpu_profiler: GpuProfiler,
    replies: replies::Replies,
    device: Arc<VulkanDevice>,
    tx: Sender<RhiMsg>,
    submit_order: std::sync::Mutex<()>,
    last_stats: Arc<std::sync::Mutex<RhiStats>>,
    /// Wait-free coalesced desired viewport extent `(width << 32) | height` (eliminates resize deadlock!).
    desired_extent: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

impl RhiThread {
    pub fn spawn(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletion_queue: Arc<DeferredDeletionQueue>,
        swapchain: Option<VulkanSwapchain>,
    ) -> Result<Self> {
        let (tx, rx) = bounded::<RhiMsg>(MAX_FRAMES_IN_FLIGHT + 4);
        let last_stats = Arc::new(std::sync::Mutex::new(RhiStats::default()));
        let stats_clone = Arc::clone(&last_stats);
        let init_ext = swapchain
            .as_ref()
            .map(|sc| pack_extent([sc.extent.width, sc.extent.height]))
            .unwrap_or(0);
        let desired_extent = Arc::new(AtomicU64::new(init_ext));
        let extent_clone = Arc::clone(&desired_extent);
        let dev_clone = Arc::clone(&device);
        let gpu_profiler = GpuProfiler::default();
        let output = gpu_profiler.clone();

        let (replies, mut worker) = replies::channel();
        let loop_args = submit::RhiLoopArgs {
            device: dev_clone,
            bindless,
            deletion_queue,
            swapchain,
            last_stats: stats_clone,
            desired_extent: extent_clone,
            output,
        };
        let join = thread::Builder::new()
            .name("engine-rhi-thread".into())
            .spawn(move || {
                if let Err(e) = submit::rhi_thread_loop(loop_args, rx, &mut worker) {
                    worker.fail(format!("{e:#}"));
                    eprintln!("[RHI Thread] fatal error: {e:#}");
                }
            })?;

        Ok(Self {
            gpu_profiler,
            submit_order: std::sync::Mutex::new(()),
            replies,
            device,
            tx,
            last_stats,
            desired_extent,
            join: Some(join),
        })
    }

    fn check_health(&self) -> Result<()> {
        self.replies.check_failure()?;
        anyhow::ensure!(
            !self.join.as_ref().is_some_and(JoinHandle::is_finished),
            "RHI thread stopped"
        );
        Ok(())
    }

    /// A failed asynchronous submission will never signal its reserved timeline value.
    pub fn wait_frame(&self, value: u64) -> Result<()> {
        self.check_health()?;
        if self.device.completed_graphics_timeline()? >= value {
            return Ok(());
        }
        let sems = [self.device.graphics_timeline];
        let vals = [value];
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&sems)
            .values(&vals);
        loop {
            self.check_health()?;
            match unsafe { self.device.device.wait_semaphores(&info, 100_000_000) } {
                Err(vk::Result::TIMEOUT) => continue,
                result => return Ok(result?),
            }
        }
    }

    fn enqueue(
        &self,
        mut packet: RhiFramePacket,
        completion: Option<Sender<Result<RhiStats>>>,
    ) -> Result<u64> {
        let tr = self.device.trace.frame(packet.frame_index);
        let _submit = tr.span("RHI", "Enqueue");
        packet.prepare_submission()?;
        // Concurrent producers must enqueue timeline values in reservation order.
        let _submission = self.submit_order.lock().unwrap();
        self.check_health()?;
        let target_tl = self
            .device
            .validation
            .reserve(&mut packet, &self.device.graphics_timeline_value)?;
        tr.mark("RHI", "Reserve", &[("timeline", target_tl)]);
        if tr.enabled() && self.device.validation.enabled() {
            let stats = self.device.validation.stats();
            tr.mark(
                "Resources",
                "Validate",
                &[
                    ("live", stats.live as u64),
                    ("checked_total", stats.checked_references),
                    ("timeline", target_tl),
                ],
            );
        }
        self.tx.send(RhiMsg::SubmitFrame {
            packet,
            target_tl,
            completion,
        })?;
        Ok(target_tl)
    }

    /// Return the graphics timeline value protecting this frame slot.
    pub fn submit_async(&self, packet: RhiFramePacket) -> Result<u64> {
        self.enqueue(packet, None)
    }

    pub fn submit_and_wait(&self, packet: RhiFramePacket) -> Result<RhiStats> {
        self.submit_and_wait_notified(packet, |_| {})
    }

    /// Report packet ownership immediately after enqueue. A later wait error
    /// must not cause the producer to roll back resources the RHI can still use.
    pub fn submit_and_wait_notified(
        &self,
        packet: RhiFramePacket,
        enqueued: impl FnOnce(u64),
    ) -> Result<RhiStats> {
        let (tx, rx) = bounded(1);
        let target = self.enqueue(packet, Some(tx))?;
        enqueued(target);
        self.replies.wait(rx, "synchronous frame submission")?
    }

    /// Drain all queued async packets and wait until the GPU completes the latest submitted frame.
    pub fn flush(&self) -> Result<()> {
        self.check_health()?;
        let (done_tx, done_rx) = bounded(1);
        self.tx.send(RhiMsg::Flush { done: done_tx })?;
        self.replies.wait(done_rx, "flush")?
    }

    /// Latest RHI submission stats (non-blocking snapshot for pipelined telemetry).
    pub fn latest_stats(&self) -> RhiStats {
        *self.last_stats.lock().unwrap()
    }

    /// Lock-free, coalesced swapchain resize hint (never blocks UI or Game Thread during drag-resize).
    pub fn resize_swapchain(&self, extent: [u32; 2]) {
        self.desired_extent
            .store(pack_extent(extent), Ordering::Release);
    }

    /// Gracefully flush and shut down the RHI thread, returning the live `VulkanSwapchain`
    /// so a newly loaded scene can reuse the same presentation surface without recreating windows.
    pub fn into_swapchain(mut self) -> Result<Option<VulkanSwapchain>> {
        self.flush()?;
        let (done_tx, done_rx) = bounded(1);
        self.tx
            .send(RhiMsg::ShutdownTakeSwapchain { done: done_tx })
            .map_err(|_| anyhow::anyhow!("RHI thread stopped before swapchain handoff"))?;
        let sc = self.replies.wait(done_rx, "swapchain handoff");
        if let Some(j) = self.join.take() {
            j.join()
                .map_err(|_| anyhow::anyhow!("RHI thread panicked during swapchain handoff"))?;
        }
        // A failed device drain can drop the handoff sender just before the
        // worker publishes its error. Joining makes the original cause visible.
        self.replies.check_failure()?;
        sc
    }
}

impl Drop for RhiThread {
    fn drop(&mut self) {
        if self.join.is_some() {
            let _ = self.tx.send(RhiMsg::Shutdown);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }
}
