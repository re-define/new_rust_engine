use crate::batch_pool::BatchPool;
use crate::commands::{RhiFramePacket, RhiQueueKind};
mod record;
mod uploads;
use crate::convert::{vk_buffer, vk_extent2d, vk_image, vk_stage_flags};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use crate::profiler::{GpuPassKind, GpuProfiler, GpuQueue, TimestampSlot};
use crate::resources::{BindlessHeap, DeferredDeletionQueue};
use crate::swapchain::VulkanSwapchain;
use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_rhi::AcquireStatus;
use engine_rhi::ImageLayout;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Instant;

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
    /// Source extent of a blit accepted by vkQueuePresentKHR. No value for
    /// offscreen work, a skipped acquisition or an unsuccessful present.
    pub present_source: Option<[u32; 2]>,
}

impl RhiStats {
    #[inline]
    pub const fn barriers_folded(self) -> u32 {
        self.barriers_input.saturating_sub(self.barriers_submitted)
    }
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
    Shutdown,
}

#[inline]
fn pack_extent(ext: [u32; 2]) -> u64 {
    ((ext[0] as u64) << 32) | (ext[1] as u64)
}

#[inline]
fn unpack_extent(packed: u64) -> [u32; 2] {
    [(packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32]
}

/// Dedicated RHI Thread owning Vulkan Primary Command Buffers, Queue Submission (`vkQueueSubmit2`),
/// Dedicated Transfer DMA submission, Swapchain Present, and Timeline-gated Deferred Deletion.
pub struct RhiThread {
    pub gpu_profiler: GpuProfiler,
    failure: Arc<std::sync::OnceLock<String>>,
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

        let failure = Arc::new(std::sync::OnceLock::new());
        let fault = failure.clone();
        let join = thread::Builder::new()
            .name("engine-rhi-thread".into())
            .spawn(move || {
                if let Err(e) = rhi_thread_loop(
                    dev_clone,
                    bindless,
                    deletion_queue,
                    swapchain,
                    rx,
                    stats_clone,
                    extent_clone,
                    output,
                    &fault,
                ) {
                    let _ = fault.set(format!("{e:#}"));
                    eprintln!("[RHI Thread] fatal error: {e:#}");
                }
            })?;

        Ok(Self {
            gpu_profiler,
            submit_order: std::sync::Mutex::new(()),
            failure,
            device,
            tx,
            last_stats,
            desired_extent,
            join: Some(join),
        })
    }

    fn check_health(&self) -> Result<()> {
        if let Some(error) = self.failure.get() {
            anyhow::bail!("RHI failed: {error}");
        }
        anyhow::ensure!(
            !self.join.as_ref().is_some_and(JoinHandle::is_finished),
            "RHI thread stopped"
        );
        Ok(())
    }

    /// A failed asynchronous submission will never signal its reserved timeline value.
    pub fn wait_frame(&self, value: u64) -> Result<()> {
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
        let (tx, rx) = bounded(1);
        self.enqueue(packet, Some(tx))?;
        rx.recv()?
    }

    /// Drain all queued async packets and wait until the GPU completes the latest submitted frame.
    pub fn flush(&self) -> Result<()> {
        self.check_health()?;
        let (done_tx, done_rx) = bounded(1);
        self.tx.send(RhiMsg::Flush { done: done_tx })?;
        done_rx.recv()?
    }

    /// Latest RHI submission stats (non-blocking snapshot for pipelined telemetry).
    pub fn latest_stats(&self) -> RhiStats {
        *self.last_stats.lock().unwrap()
    }

    /// Lock-free, coalesced swapchain resize hint (never blocks UI or Game Thread during drag-resize).
    pub fn resize_swapchain(&self, extent: [u32; 2]) -> Result<()> {
        self.desired_extent
            .store(pack_extent(extent), Ordering::Release);
        Ok(())
    }
}

impl Drop for RhiThread {
    fn drop(&mut self) {
        let _ = self.tx.send(RhiMsg::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rhi_thread_loop(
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

    while let Ok(msg) = rx.recv() {
        match msg {
            RhiMsg::Shutdown => break,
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
                    let mut wait_transfer_val = 0u64;
                    let (xfer_img_copies, gfx_img_copies): (Vec<_>, Vec<_>) = packet
                        .image_copies
                        .iter()
                        .partition(|ic| ic.old_layout == ImageLayout::Undefined);
                    let transfer_copies =
                        (packet.transfer_copies.len() + packet.image_copies.len()) as u32;
                    if !packet.transfer_copies.is_empty() || !xfer_img_copies.is_empty() {
                        xfer_pools[slot].reset()?;
                        let (xfer_cmd, _) = xfer_pools[slot].next(0)?;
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
                            for cp in &packet.transfer_copies {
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
                            if !packet.transfer_copies.is_empty() {
                                profile.mark(xfer_cmd, "UploadBuffers", GpuPassKind::Copy);
                            }
                            if !xfer_img_copies.is_empty() {
                                uploads::copy(&device.device, xfer_cmd, &xfer_img_copies);
                                profile.mark(xfer_cmd, "UploadImages", GpuPassKind::Copy);
                            }
                            device.device.end_command_buffer(xfer_cmd)?;
                        }
                        wait_transfer_val = device
                            .transfer_timeline_value
                            .fetch_add(1, Ordering::AcqRel)
                            + 1;
                        let cb_info =
                            [vk::CommandBufferSubmitInfo::default().command_buffer(xfer_cmd)];
                        let mut xfer_waits = Vec::new();
                        // Synchronize shared GPU-buffer overwrites (e.g. material/mesh tables) against Frame N-1!
                        if !packet.transfer_copies.is_empty() && last_submitted_tl > 0 {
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
                            device.device.queue_submit2(
                                device.transfer_queue,
                                &submit,
                                vk::Fence::null(),
                            )?;
                        }
                    }

                    // 2a. Coalesced Swapchain resize + safe bounded-timeout acquire (never freezes on drag-resize!)
                    let mut acquired_present: Option<(u32, vk::Image, vk::Extent2D)> = None;
                    if let (Some(_), Some(sc)) = (packet.present_blit_src, swapchain.as_mut()) {
                        let wanted = unpack_extent(desired_extent.load(Ordering::Acquire));
                        let want_valid = wanted[0] > 0 && wanted[1] > 0;
                        let ext_changed = want_valid
                            && (wanted[0] != sc.extent.width || wanted[1] != sc.extent.height);
                        if need_recreate || ext_changed || sc.swapchain == vk::SwapchainKHR::null()
                        {
                            let target = if want_valid {
                                wanted
                            } else {
                                [sc.extent.width.max(1), sc.extent.height.max(1)]
                            };
                            match sc.recreate(target) {
                                Ok(true) => need_recreate = false,
                                Ok(false) => {
                                    // Window minimized (0x0) -> skip presenting cleanly until restored
                                    need_recreate = true;
                                }
                                Err(_) => {
                                    // Transient mid-drag Win32 surface mismatch -> retry cleanly next frame
                                    need_recreate = true;
                                }
                            }
                        }

                        if !need_recreate
                            && sc.swapchain != vk::SwapchainKHR::null()
                            && sc.extent.width > 0
                            && sc.extent.height > 0
                        {
                            match sc.acquire_next_image(img_avail_sems[slot]) {
                                AcquireStatus::Image { index, suboptimal } => {
                                    if suboptimal {
                                        need_recreate = true;
                                    }
                                    acquired_present = Some((
                                        index,
                                        sc.vk_images[index as usize],
                                        vk_extent2d(sc.extent),
                                    ));
                                }
                                AcquireStatus::OutOfDate => {
                                    let target = if want_valid {
                                        wanted
                                    } else {
                                        [sc.extent.width.max(1), sc.extent.height.max(1)]
                                    };
                                    if matches!(sc.recreate(target), Ok(true)) {
                                        if let AcquireStatus::Image { index, .. } =
                                            sc.acquire_next_image(img_avail_sems[slot])
                                        {
                                            acquired_present = Some((
                                                index,
                                                sc.vk_images[index as usize],
                                                vk_extent2d(sc.extent),
                                            ));
                                        }
                                    } else {
                                        need_recreate = true;
                                    }
                                }
                                AcquireStatus::Timeout => {
                                    // Mid-drag timeout: skip this frame's present cleanly without hanging!
                                }
                            }
                        }
                    }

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
                    let mut barriers_input = 0u32;
                    let mut barriers_submitted = 0u32;
                    let mut present_source = None;
                    let mut batch_signals: Vec<Option<(vk::Semaphore, u64)>> =
                        vec![None; batches.len()];
                    let mut last_frame_compute_tl: u64 = 0;

                    for (b_idx, batch) in batches.iter().enumerate() {
                        let is_async = batch.queue == RhiQueueKind::AsyncCompute
                            && device.queues.has_dedicated_compute;
                        let _batch = tr.span(
                            "RHI",
                            if is_async {
                                "ComputeBatch"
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

                            for pass in &batch.passes {
                                let (sec, fold) =
                                    record::record_pass(&device, &bindless, cmd, ev_bank, pass);
                                secondary_executed += sec;
                                barriers_input += fold.input_barriers as u32;
                                barriers_submitted += fold.output_barriers as u32;
                                profile.end_pass(cmd, pass);
                            }

                            // Optional Swapchain Blit on the final Graphics batch
                            if b_idx == last_gfx_idx
                                && let (Some((src_img, src_ext)), Some((_, dst_img, dst_ext))) =
                                    (packet.present_blit_src, acquired_present)
                            {
                                let to_dst = [vk::ImageMemoryBarrier2::default()
                                    .src_stage_mask(
                                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                                            | vk::PipelineStageFlags2::BLIT,
                                    )
                                    .src_access_mask(vk::AccessFlags2::NONE)
                                    .dst_stage_mask(vk::PipelineStageFlags2::BLIT)
                                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                                    .old_layout(vk::ImageLayout::UNDEFINED)
                                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                                    .image(dst_img)
                                    .subresource_range(vk::ImageSubresourceRange {
                                        aspect_mask: vk::ImageAspectFlags::COLOR,
                                        base_mip_level: 0,
                                        level_count: 1,
                                        base_array_layer: 0,
                                        layer_count: 1,
                                    })];
                                let dep_dst =
                                    vk::DependencyInfo::default().image_memory_barriers(&to_dst);
                                device.device.cmd_pipeline_barrier2(cmd, &dep_dst);

                                let blit = [vk::ImageBlit::default()
                                    .src_subresource(vk::ImageSubresourceLayers {
                                        aspect_mask: vk::ImageAspectFlags::COLOR,
                                        mip_level: 0,
                                        base_array_layer: 0,
                                        layer_count: 1,
                                    })
                                    .src_offsets([
                                        vk::Offset3D { x: 0, y: 0, z: 0 },
                                        vk::Offset3D {
                                            x: src_ext.width as i32,
                                            y: src_ext.height as i32,
                                            z: 1,
                                        },
                                    ])
                                    .dst_subresource(vk::ImageSubresourceLayers {
                                        aspect_mask: vk::ImageAspectFlags::COLOR,
                                        mip_level: 0,
                                        base_array_layer: 0,
                                        layer_count: 1,
                                    })
                                    .dst_offsets([
                                        vk::Offset3D { x: 0, y: 0, z: 0 },
                                        vk::Offset3D {
                                            x: dst_ext.width as i32,
                                            y: dst_ext.height as i32,
                                            z: 1,
                                        },
                                    ])];
                                device.device.cmd_blit_image(
                                    cmd,
                                    vk_image(src_img),
                                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                    dst_img,
                                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                    &blit,
                                    vk::Filter::LINEAR,
                                );

                                let to_present = [vk::ImageMemoryBarrier2::default()
                                    .src_stage_mask(vk::PipelineStageFlags2::BLIT)
                                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                                    .dst_stage_mask(vk::PipelineStageFlags2::BOTTOM_OF_PIPE)
                                    .dst_access_mask(vk::AccessFlags2::NONE)
                                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                                    .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                                    .image(dst_img)
                                    .subresource_range(vk::ImageSubresourceRange {
                                        aspect_mask: vk::ImageAspectFlags::COLOR,
                                        base_mip_level: 0,
                                        level_count: 1,
                                        base_array_layer: 0,
                                        layer_count: 1,
                                    })];
                                let dep_pres = vk::DependencyInfo::default()
                                    .image_memory_barriers(&to_present);
                                device.device.cmd_pipeline_barrier2(cmd, &dep_pres);
                                profile.mark(cmd, "SwapchainBlit", GpuPassKind::Blit);
                            }

                            // Reset used Split Barrier Events at batch epilogue (after all WaitSplitEvent
                            // consumers finished — synchronized with next frame slot reuse via timeline wait!)
                            if !ev_bank.is_empty() {
                                let reset_stage = if is_async {
                                    vk::PipelineStageFlags2::COMPUTE_SHADER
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
                        let starts_frame =
                            b_idx == first_gfx_idx || (is_async && batch.wait_batches.is_empty());
                        if starts_frame {
                            let start_stage = if is_async {
                                vk::PipelineStageFlags2::COMPUTE_SHADER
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
                                        vk::PipelineStageFlags2::COMPUTE_SHADER
                                    }),
                            );
                            batch_signals[b_idx] = Some((device.compute_timeline, c_val));
                            last_frame_compute_tl = c_val;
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
                                    // Defer recreation until outside the queue lock.
                                    Err(_) => need_recreate = true,
                                }
                            }
                        }
                    }

                    let next_tl = target_tl;
                    slot_timelines[slot] = next_tl;
                    slot_compute_timelines[slot] = last_frame_compute_tl;
                    last_submitted_tl = next_tl;
                    total_submitted += 1;

                    if completion.is_some() {
                        device.wait_timeline(device.graphics_timeline, next_tl)?;
                        if profile.enabled() && last_frame_compute_tl > 0 {
                            device.wait_timeline(device.compute_timeline, last_frame_compute_tl)?;
                        }
                        profile.resolve();
                    }

                    let stats = RhiStats {
                        frame_index,
                        last_submit_ms: t0.elapsed().as_secs_f32() * 1000.0,
                        total_frames_submitted: total_submitted,
                        secondary_cmdbufs_executed: secondary_executed,
                        transfer_copies_executed: transfer_copies,
                        barriers_input,
                        barriers_submitted,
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
    unsafe { device.device.destroy_semaphore(fork_timeline, None) };
    for sem in img_avail_sems {
        unsafe { device.device.destroy_semaphore(sem, None) };
    }
    for sem in render_done_sems {
        unsafe { device.device.destroy_semaphore(sem, None) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::RhiSubmitBatch;
    use crate::commands::{BarrierPlan, CompiledPassSubmit};
    use crate::commands::{
        DynamicAttachmentDesc, DynamicRenderingPassDesc, ImageBarrierDesc, SecondaryRecorder,
        StagingCopyCmd, WorkerCommandPools,
    };
    use crate::resources::{GpuBuffer, GpuImage, StagingRingBuffer};
    use crate::{
        AccessFlags, BufferUsage, ClearValue, Extent2D, Extent3D, Format, ImageAspect, ImageLayout,
        ImageUsage, LoadOp, MemoryClass, MemoryLocation, Offset2D, Rect2D, StageFlags, StoreOp,
    };

    #[test]
    fn vulkan_m1_secondary_cmdbuf_and_transfer_on_rhi_thread() {
        let device = VulkanDevice::new(false).expect("create Vulkan 1.3 device");
        let bindless = BindlessHeap::new(Arc::clone(&device)).expect("create bindless heap");
        let deletions = Arc::new(DeferredDeletionQueue::default());
        let pools = WorkerCommandPools::new(Arc::clone(&device), 4, device.queues.graphics)
            .expect("create worker command pools");
        let rhi = RhiThread::spawn(Arc::clone(&device), Arc::clone(&bindless), deletions, None)
            .expect("spawn RHI thread");

        // Test Dedicated Transfer Queue via StagingRingBuffer
        let mut staging = StagingRingBuffer::new(Arc::clone(&device), 1024 * 1024).unwrap();
        let dst_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Compute,
            "test-vpage-dst",
            65536,
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )
        .unwrap();
        let page = vec![0xABu8; 65536];
        let alloc = staging.allocate_and_write(&page, 64).unwrap().unwrap();

        // Test Dynamic Rendering + Worker Secondary Command Buffer + CopyImageToBuffer readback
        let img = GpuImage::new_2d(
            Arc::clone(&device),
            MemoryClass::Target,
            "m1-offscreen",
            64,
            64,
            Format::R8G8B8A8Unorm,
            ImageUsage::COLOR_ATTACHMENT | ImageUsage::TRANSFER_SRC,
            ImageAspect::COLOR,
            1,
        )
        .unwrap();
        let readback = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Readback,
            "m1-readback",
            64 * 64 * 4,
            BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )
        .unwrap();

        pools.reset_frame_slot(0).unwrap();
        let sec_cmd = pools.acquire_secondary(1, 0).unwrap();
        let rec = SecondaryRecorder::begin_dynamic_rendering(
            &device,
            &bindless,
            sec_cmd,
            &[Format::R8G8B8A8Unorm],
            Format::Undefined,
            Extent2D {
                width: 64,
                height: 64,
            },
        )
        .unwrap();
        let finished_sec = rec.finish().unwrap();

        let packet = RhiFramePacket {
            resources: None,
            frame_index: 1,
            transfer_copies: vec![StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer: dst_buf.handle,
                dst_offset: 0,
                size: alloc.size,
            }],
            image_copies: vec![],
            batches: vec![RhiSubmitBatch {
                queue: RhiQueueKind::Graphics,
                passes: vec![
                    CompiledPassSubmit::GraphicsSecondary {
                        name: "clear_and_secondary".into(),
                        barriers: BarrierPlan {
                            memory_barriers: vec![],
                            image_barriers: vec![ImageBarrierDesc::full_range(
                                img.handle,
                                ImageAspect::COLOR,
                                StageFlags::TOP_OF_PIPE,
                                AccessFlags::NONE,
                                StageFlags::COLOR_ATTACHMENT_OUTPUT,
                                AccessFlags::COLOR_ATTACHMENT_WRITE,
                                ImageLayout::Undefined,
                                ImageLayout::ColorAttachmentOptimal,
                            )],
                            buffer_barriers: vec![],
                        },
                        rendering: DynamicRenderingPassDesc {
                            render_area: Rect2D {
                                offset: Offset2D { x: 0, y: 0 },
                                extent: Extent2D {
                                    width: 64,
                                    height: 64,
                                },
                            },
                            color_attachments: vec![DynamicAttachmentDesc {
                                view: img.view,
                                layout: ImageLayout::ColorAttachmentOptimal,
                                load_op: LoadOp::Clear,
                                store_op: StoreOp::Store,
                                clear_value: ClearValue::color_f32([0.25, 0.5, 0.75, 1.0]),
                            }],
                            depth_attachment: None,
                        },
                        secondary_cmds: vec![finished_sec],
                    },
                    CompiledPassSubmit::CopyImageToBuffer {
                        name: "readback",
                        barriers: BarrierPlan {
                            memory_barriers: vec![],
                            image_barriers: vec![ImageBarrierDesc::full_range(
                                img.handle,
                                ImageAspect::COLOR,
                                StageFlags::COLOR_ATTACHMENT_OUTPUT,
                                AccessFlags::COLOR_ATTACHMENT_WRITE,
                                StageFlags::COPY,
                                AccessFlags::TRANSFER_READ,
                                ImageLayout::ColorAttachmentOptimal,
                                ImageLayout::TransferSrcOptimal,
                            )],
                            buffer_barriers: vec![],
                        },
                        src_image: img.handle,
                        src_layout: ImageLayout::TransferSrcOptimal,
                        dst_buffer: readback.handle,
                        extent: Extent3D {
                            width: 64,
                            height: 64,
                            depth: 1,
                        },
                    },
                ],
                wait_batches: vec![],
                needs_signal: false,
                used_split_events: 0,
            }],
            present_blit_src: None,
        };

        rhi.gpu_profiler.set_interval(1);
        let stats = rhi.submit_and_wait(packet).expect("submit frame");
        let frame = rhi.gpu_profiler.latest().expect("sync GPU profile");
        let [dma, gfx] = &frame.batches[..] else {
            panic!("expected DMA and graphics")
        };
        assert_eq!(dma.family, device.queues.transfer);
        assert_eq!(dma.passes[0].name, "UploadBuffers");
        assert_eq!(gfx.family, device.queues.graphics);
        assert_eq!(gfx.passes.len(), 2);
        assert_eq!(gfx.passes[0].name, "clear_and_secondary");
        if gfx.valid_bits > 0 {
            assert!(
                gfx.passes
                    .iter()
                    .all(|p| p.gpu_ms.is_some_and(|ms| ms >= 0.0))
            );
        }
        assert_eq!(stats.secondary_cmdbufs_executed, 1);
        assert_eq!(stats.transfer_copies_executed, 1);
        let px = readback.read_mapped().unwrap();
        // [0.25, 0.5, 0.75, 1.0] -> approx [64, 128, 191, 255]
        assert!((px[0] as i32 - 64).abs() <= 2);
        assert!((px[1] as i32 - 128).abs() <= 2);
        assert!((px[2] as i32 - 191).abs() <= 2);
        assert_eq!(px[3], 255);
    }

    #[test]
    fn vulkan_pipelined_async_frames_in_flight() {
        let device = VulkanDevice::new(false).expect("create Vulkan 1.3 device");
        let bindless = BindlessHeap::new(Arc::clone(&device)).expect("create bindless heap");
        let deletions = Arc::new(DeferredDeletionQueue::default());
        let rhi = RhiThread::spawn(Arc::clone(&device), Arc::clone(&bindless), deletions, None)
            .expect("spawn RHI thread");

        let mut last_tl = 0u64;
        rhi.gpu_profiler.set_interval(2);
        for f in 1..=10u64 {
            let pkt = RhiFramePacket {
                resources: None,
                frame_index: f,
                transfer_copies: vec![],
                image_copies: vec![],
                batches: (0..12)
                    .map(|_| RhiSubmitBatch {
                        queue: RhiQueueKind::Graphics,
                        passes: (0..f * 8)
                            .map(|_| CompiledPassSubmit::BarrierOnly {
                                name: "timed",
                                barriers: BarrierPlan::default(),
                            })
                            .collect(),
                        wait_batches: vec![],
                        needs_signal: false,
                        used_split_events: 0,
                    })
                    .collect(),
                present_blit_src: None,
            };
            let tl = rhi.submit_async(pkt).expect("async submit pipelined frame");
            // Immediate uploads can finish while the preceding frame packet
            // is still in the RHI channel. They must not retire that packet.
            device.immediate_submit(|_| {}).unwrap();
            device.immediate_transfer_submit(|_| {}).unwrap();
            assert_eq!(tl, last_tl + 1);
            assert!(device.completed_graphics_timeline().unwrap() <= tl);
            last_tl = tl;
        }
        rhi.flush().expect("flush all pipelined frames");
        assert!(device.completed_graphics_timeline().unwrap() >= last_tl);
        assert_eq!(rhi.latest_stats().total_frames_submitted, 10);
        assert_eq!(rhi.latest_stats().frame_index, 10);
        let frames = rhi.gpu_profiler.drain();
        assert_eq!(
            frames.iter().map(|f| f.frame_index).collect::<Vec<_>>(),
            [2, 4, 6, 8, 10]
        );
        for frame in frames {
            assert_eq!(frame.batches.len(), 12);
            let batch = &frame.batches[0];
            assert_eq!(batch.passes.len(), frame.frame_index as usize * 8);
            if batch.valid_bits > 0 {
                assert!(batch.duration_ms().is_some());
            }
        }
        rhi.flush().unwrap();
        assert!(rhi.gpu_profiler.drain().is_empty());
    }
}
