use crate::commands::{
    BarrierPlan, CompiledPassSubmit, MAX_SPLIT_BARRIER_EVENTS, RhiFramePacket, RhiQueueKind,
    RhiSubmitBatch,
};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use crate::resources::{BindlessHeap, DeferredDeletionQueue};
use crate::swapchain::{AcquireStatus, VulkanSwapchain};
use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default)]
pub struct RhiStats {
    pub last_submit_ms: f32,
    pub total_frames_submitted: u64,
    pub secondary_cmdbufs_executed: u32,
    pub transfer_copies_executed: u32,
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
    device: Arc<VulkanDevice>,
    tx: Sender<RhiMsg>,
    completed_frame: Arc<AtomicU64>,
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
        let completed_frame = Arc::new(AtomicU64::new(0));
        let completed_clone = Arc::clone(&completed_frame);
        let last_stats = Arc::new(std::sync::Mutex::new(RhiStats::default()));
        let stats_clone = Arc::clone(&last_stats);
        let init_ext = swapchain
            .as_ref()
            .map(|sc| pack_extent([sc.extent.width, sc.extent.height]))
            .unwrap_or(0);
        let desired_extent = Arc::new(AtomicU64::new(init_ext));
        let extent_clone = Arc::clone(&desired_extent);
        let dev_clone = Arc::clone(&device);

        let join = thread::Builder::new()
            .name("engine-rhi-thread".into())
            .spawn(move || {
                if let Err(e) = rhi_thread_loop(
                    dev_clone,
                    bindless,
                    deletion_queue,
                    swapchain,
                    rx,
                    completed_clone,
                    stats_clone,
                    extent_clone,
                ) {
                    eprintln!("[RHI Thread] fatal error: {e:#}");
                }
            })?;

        Ok(Self {
            device,
            tx,
            completed_frame,
            last_stats,
            desired_extent,
            join: Some(join),
        })
    }

    /// Submit a compiled `RhiFramePacket` asynchronously (true CPU/GPU pipelined mode).
    /// Atomically allocates and returns the graphics timeline value that the GPU will signal
    /// upon completing this frame, allowing RenderThread to track exact per-slot reuse safety
    /// without stalling on the frame currently executing on the GPU!
    pub fn submit_async(&self, packet: RhiFramePacket) -> Result<u64> {
        let target_tl = self
            .device
            .graphics_timeline_value
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        self.tx.send(RhiMsg::SubmitFrame {
            packet,
            target_tl,
            completion: None,
        })?;
        Ok(target_tl)
    }

    /// Submit a compiled `RhiFramePacket` and wait for GPU completion (deterministic readback / tests).
    pub fn submit_and_wait(&self, packet: RhiFramePacket) -> Result<RhiStats> {
        let target_tl = self
            .device
            .graphics_timeline_value
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        let (done_tx, done_rx) = bounded(1);
        self.tx.send(RhiMsg::SubmitFrame {
            packet,
            target_tl,
            completion: Some(done_tx),
        })?;
        done_rx.recv()?
    }

    /// Drain all queued async packets and wait until the GPU completes the latest submitted frame.
    pub fn flush(&self) -> Result<()> {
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
        self.desired_extent.store(pack_extent(extent), Ordering::Release);
        Ok(())
    }

    pub fn completed_frame(&self) -> u64 {
        self.completed_frame.load(Ordering::Acquire)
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
    completed_frame: Arc<AtomicU64>,
    last_stats: Arc<std::sync::Mutex<RhiStats>>,
    desired_extent: Arc<AtomicU64>,
) -> Result<()> {
    // Primary Command Pools per frame-in-flight for Graphics, Dedicated Async Compute & Dedicated Transfer queues
    const MAX_BATCHES_PER_QUEUE: usize = 8;
    let mut gfx_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
    let mut gfx_cmds = [[vk::CommandBuffer::null(); MAX_BATCHES_PER_QUEUE]; MAX_FRAMES_IN_FLIGHT];
    let mut comp_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
    let mut comp_cmds = [[vk::CommandBuffer::null(); MAX_BATCHES_PER_QUEUE]; MAX_FRAMES_IN_FLIGHT];
    let mut xfer_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
    let mut xfer_cmds = [vk::CommandBuffer::null(); MAX_FRAMES_IN_FLIGHT];
    let mut gfx_split_events =
        [[[vk::Event::null(); MAX_SPLIT_BARRIER_EVENTS]; MAX_BATCHES_PER_QUEUE]; MAX_FRAMES_IN_FLIGHT];
    let mut comp_split_events =
        [[[vk::Event::null(); MAX_SPLIT_BARRIER_EVENTS]; MAX_BATCHES_PER_QUEUE]; MAX_FRAMES_IN_FLIGHT];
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

    for i in 0..MAX_FRAMES_IN_FLIGHT {
        img_avail_sems[i] = unsafe {
            device
                .device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        }?;
        gfx_pools[i] = unsafe {
            device.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(device.queues.graphics)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )
        }?;
        let g_alloc = unsafe {
            device.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(gfx_pools[i])
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(MAX_BATCHES_PER_QUEUE as u32),
            )
        }?;
        for b in 0..MAX_BATCHES_PER_QUEUE {
            gfx_cmds[i][b] = g_alloc[b];
        }

        comp_pools[i] = unsafe {
            device.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(device.queues.compute)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )
        }?;
        let c_alloc = unsafe {
            device.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(comp_pools[i])
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(MAX_BATCHES_PER_QUEUE as u32),
            )
        }?;
        for b in 0..MAX_BATCHES_PER_QUEUE {
            comp_cmds[i][b] = c_alloc[b];
        }

        xfer_pools[i] = unsafe {
            device.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(device.queues.transfer)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )
        }?;
        xfer_cmds[i] = unsafe {
            device.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(xfer_pools[i])
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }?[0];

        // Vulkan 1.3 GPU-only Split Barrier Events (`VK_EVENT_CREATE_DEVICE_ONLY_BIT`),
        // strictly separated per (frame_slot, queue, batch) and reset at command-buffer epilogue
        // so there is ZERO `SYNC-vkCmdSetEvent2-reset-race` across batches or queues!
        let ev_info = vk::EventCreateInfo::default().flags(vk::EventCreateFlags::DEVICE_ONLY);
        for b in 0..MAX_BATCHES_PER_QUEUE {
            for e in 0..MAX_SPLIT_BARRIER_EVENTS {
                gfx_split_events[i][b][e] = unsafe { device.device.create_event(&ev_info, None) }?;
                comp_split_events[i][b][e] = unsafe { device.device.create_event(&ev_info, None) }?;
            }
        }
    }

    let mut total_submitted = 0u64;
    let mut last_submitted_tl = 0u64;
    let mut need_recreate = false;

    while let Ok(msg) = rx.recv() {
        match msg {
            RhiMsg::Shutdown => break,
            RhiMsg::Flush { done } => {
                let res = if last_submitted_tl > 0 {
                    device.wait_timeline(device.graphics_timeline, last_submitted_tl)
                } else {
                    Ok(())
                };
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
                let slot = (packet.frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
                let res = (|| -> Result<RhiStats> {
                    // Wait ONLY for this frame slot's previous execution (Frame N - MAX_FRAMES_IN_FLIGHT),
                    // NEVER blocking on Frame N - 1 which is currently executing on the GPU!
                    if slot_timelines[slot] > 0 {
                        device.wait_timeline(device.graphics_timeline, slot_timelines[slot])?;
                    }
                    if slot_compute_timelines[slot] > 0 {
                        device.wait_timeline(device.compute_timeline, slot_compute_timelines[slot])?;
                    }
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
                    let mut xfer_img_copies: Vec<&crate::commands::StagingImageCopyCmd> = Vec::new();
                    let mut gfx_img_copies: Vec<&crate::commands::StagingImageCopyCmd> = Vec::new();
                    for ic in &packet.image_copies {
                        if ic.old_layout == vk::ImageLayout::UNDEFINED {
                            xfer_img_copies.push(ic);
                        } else {
                            gfx_img_copies.push(ic);
                        }
                    }
                    let transfer_copies =
                        (packet.transfer_copies.len() + packet.image_copies.len()) as u32;
                    if !packet.transfer_copies.is_empty() || !xfer_img_copies.is_empty() {
                        unsafe {
                            device.device.reset_command_pool(
                                xfer_pools[slot],
                                vk::CommandPoolResetFlags::empty(),
                            )?;
                            device.device.begin_command_buffer(
                                xfer_cmds[slot],
                                &vk::CommandBufferBeginInfo::default()
                                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                            )?;
                            for cp in &packet.transfer_copies {
                                let region = [vk::BufferCopy2::default()
                                    .src_offset(cp.src_offset)
                                    .dst_offset(cp.dst_offset)
                                    .size(cp.size)];
                                let copy_info = vk::CopyBufferInfo2::default()
                                    .src_buffer(cp.src_buffer)
                                    .dst_buffer(cp.dst_buffer)
                                    .regions(&region);
                                device.device.cmd_copy_buffer2(xfer_cmds[slot], &copy_info);
                            }
                            if !xfer_img_copies.is_empty() {
                                let mut to_dst_barriers = Vec::with_capacity(xfer_img_copies.len());
                                for ic in &xfer_img_copies {
                                    to_dst_barriers.push(
                                        vk::ImageMemoryBarrier2::default()
                                            .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                                            .src_access_mask(vk::AccessFlags2::NONE)
                                            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                                            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                                            .old_layout(vk::ImageLayout::UNDEFINED)
                                            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                                            .image(ic.dst_image)
                                            .subresource_range(vk::ImageSubresourceRange {
                                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                                base_mip_level: 0,
                                                level_count: ic.mip_levels.max(1),
                                                base_array_layer: 0,
                                                layer_count: 1,
                                            }),
                                    );
                                }
                                let dep_pre = vk::DependencyInfo::default()
                                    .image_memory_barriers(&to_dst_barriers);
                                device.device.cmd_pipeline_barrier2(xfer_cmds[slot], &dep_pre);

                                for ic in &xfer_img_copies {
                                    let vk_regions: Vec<vk::BufferImageCopy> = ic
                                        .regions
                                        .iter()
                                        .map(|r| {
                                            vk::BufferImageCopy::default()
                                                .buffer_offset(r.buffer_offset)
                                                .image_subresource(vk::ImageSubresourceLayers {
                                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                                    mip_level: r.mip_level,
                                                    base_array_layer: 0,
                                                    layer_count: 1,
                                                })
                                                .image_offset(vk::Offset3D {
                                                    x: r.dst_offset[0],
                                                    y: r.dst_offset[1],
                                                    z: r.dst_offset[2],
                                                })
                                                .image_extent(r.extent)
                                        })
                                        .collect();
                                    device.device.cmd_copy_buffer_to_image(
                                        xfer_cmds[slot],
                                        ic.src_buffer,
                                        ic.dst_image,
                                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                        &vk_regions,
                                    );
                                }
                            }
                            device.device.end_command_buffer(xfer_cmds[slot])?;
                        }
                        wait_transfer_val =
                            device.transfer_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
                        let cb_info =
                            [vk::CommandBufferSubmitInfo::default().command_buffer(xfer_cmds[slot])];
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
                            .stage_mask(vk::PipelineStageFlags2::COPY)];
                        let submit = [vk::SubmitInfo2::default()
                            .wait_semaphore_infos(&xfer_waits)
                            .command_buffer_infos(&cb_info)
                            .signal_semaphore_infos(&sig_info)];
                        let _lock = device.transfer_queue_lock.lock().unwrap();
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
                        if need_recreate || ext_changed || sc.swapchain == vk::SwapchainKHR::null() {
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
                                    acquired_present =
                                        Some((index, sc.images[index as usize], sc.extent));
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
                                            acquired_present =
                                                Some((index, sc.images[index as usize], sc.extent));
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
                    let mut batches = packet.batches;
                    if !batches.iter().any(|b| b.queue == RhiQueueKind::Graphics) {
                        batches.push(RhiSubmitBatch {
                            queue: RhiQueueKind::Graphics,
                            passes: vec![],
                            wait_batches: vec![],
                            needs_signal: false,
                            used_split_events: 0,
                        });
                    }
                    let first_gfx_idx = batches
                        .iter()
                        .position(|b| b.queue == RhiQueueKind::Graphics)
                        .unwrap();
                    let last_gfx_idx = batches
                        .iter()
                        .rposition(|b| b.queue == RhiQueueKind::Graphics)
                        .unwrap();
                    let has_async_batches = batches
                        .iter()
                        .any(|b| b.queue == RhiQueueKind::AsyncCompute);

                    unsafe {
                        device
                            .device
                            .reset_command_pool(gfx_pools[slot], vk::CommandPoolResetFlags::empty())?;
                        if has_async_batches {
                            device.device.reset_command_pool(
                                comp_pools[slot],
                                vk::CommandPoolResetFlags::empty(),
                            )?;
                        }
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
                    let mut gfx_cursor = 0usize;
                    let mut comp_cursor = 0usize;
                    let mut batch_signals: Vec<Option<(vk::Semaphore, u64)>> =
                        vec![None; batches.len()];
                    let mut last_frame_compute_tl: u64 = 0;

                    for (b_idx, batch) in batches.iter().enumerate() {
                        let is_async =
                            batch.queue == RhiQueueKind::AsyncCompute && device.queues.has_dedicated_compute;
                        let (cmd, batch_slot_idx) = if is_async {
                            let idx = comp_cursor.min(MAX_BATCHES_PER_QUEUE - 1);
                            comp_cursor += 1;
                            (comp_cmds[slot][idx], idx)
                        } else {
                            let idx = gfx_cursor.min(MAX_BATCHES_PER_QUEUE - 1);
                            gfx_cursor += 1;
                            (gfx_cmds[slot][idx], idx)
                        };

                        unsafe {
                            device.device.begin_command_buffer(
                                cmd,
                                &vk::CommandBufferBeginInfo::default()
                                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                            )?;

                            // Prologue on First Graphics Batch:
                            // (a) Complete Vulkan-spec-compliant `TRANSFER_DST_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL`
                            //     layout transition for fresh images copied on the Dedicated Transfer Queue.
                            // (b) Execute in-place `SHADER_READ_ONLY_OPTIMAL` tile patches (SVT Physical Atlases)
                            //     safely on `graphics_queue` after Frame N-1 completes.
                            if b_idx == first_gfx_idx {
                                if !xfer_img_copies.is_empty() {
                                    let to_ro: Vec<vk::ImageMemoryBarrier2> = xfer_img_copies
                                        .iter()
                                        .map(|ic| {
                                            vk::ImageMemoryBarrier2::default()
                                                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                                                .src_access_mask(vk::AccessFlags2::NONE)
                                                .dst_stage_mask(
                                                    vk::PipelineStageFlags2::COMPUTE_SHADER
                                                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                                                )
                                                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                                                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                                                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                                                .image(ic.dst_image)
                                                .subresource_range(vk::ImageSubresourceRange {
                                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                                    base_mip_level: 0,
                                                    level_count: ic.mip_levels.max(1),
                                                    base_array_layer: 0,
                                                    layer_count: 1,
                                                })
                                        })
                                        .collect();
                                    let dep = vk::DependencyInfo::default().image_memory_barriers(&to_ro);
                                    device.device.cmd_pipeline_barrier2(cmd, &dep);
                                }
                                if !gfx_img_copies.is_empty() {
                                    let pre: Vec<vk::ImageMemoryBarrier2> = gfx_img_copies
                                        .iter()
                                        .map(|ic| {
                                            vk::ImageMemoryBarrier2::default()
                                                .src_stage_mask(
                                                    vk::PipelineStageFlags2::COMPUTE_SHADER
                                                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                                                )
                                                .src_access_mask(vk::AccessFlags2::NONE)
                                                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                                                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                                                .old_layout(ic.old_layout)
                                                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                                                .image(ic.dst_image)
                                                .subresource_range(vk::ImageSubresourceRange {
                                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                                    base_mip_level: 0,
                                                    level_count: ic.mip_levels.max(1),
                                                    base_array_layer: 0,
                                                    layer_count: 1,
                                                })
                                        })
                                        .collect();
                                    device.device.cmd_pipeline_barrier2(
                                        cmd,
                                        &vk::DependencyInfo::default().image_memory_barriers(&pre),
                                    );
                                    for ic in &gfx_img_copies {
                                        let vk_regions: Vec<vk::BufferImageCopy> = ic
                                            .regions
                                            .iter()
                                            .map(|r| {
                                                vk::BufferImageCopy::default()
                                                    .buffer_offset(r.buffer_offset)
                                                    .image_subresource(vk::ImageSubresourceLayers {
                                                        aspect_mask: vk::ImageAspectFlags::COLOR,
                                                        mip_level: r.mip_level,
                                                        base_array_layer: 0,
                                                        layer_count: 1,
                                                    })
                                                    .image_offset(vk::Offset3D {
                                                        x: r.dst_offset[0],
                                                        y: r.dst_offset[1],
                                                        z: r.dst_offset[2],
                                                    })
                                                    .image_extent(r.extent)
                                            })
                                            .collect();
                                        device.device.cmd_copy_buffer_to_image(
                                            cmd,
                                            ic.src_buffer,
                                            ic.dst_image,
                                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                            &vk_regions,
                                        );
                                    }
                                    let post: Vec<vk::ImageMemoryBarrier2> = gfx_img_copies
                                        .iter()
                                        .map(|ic| {
                                            vk::ImageMemoryBarrier2::default()
                                                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                                                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                                                .dst_stage_mask(
                                                    vk::PipelineStageFlags2::COMPUTE_SHADER
                                                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                                                )
                                                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                                                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                                                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                                                .image(ic.dst_image)
                                                .subresource_range(vk::ImageSubresourceRange {
                                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                                    base_mip_level: 0,
                                                    level_count: ic.mip_levels.max(1),
                                                    base_array_layer: 0,
                                                    layer_count: 1,
                                                })
                                        })
                                        .collect();
                                    device.device.cmd_pipeline_barrier2(
                                        cmd,
                                        &vk::DependencyInfo::default().image_memory_barriers(&post),
                                    );
                                }
                            }

                            // Per-(slot, queue, batch) GPU-only Split Barrier Events (initially unsignaled,
                            // reset cleanly at batch epilogue after all WaitSplitEvent consumers finish!)
                            let ev_bank = if is_async {
                                &comp_split_events[slot][batch_slot_idx]
                            } else {
                                &gfx_split_events[slot][batch_slot_idx]
                            };
                            let ev_count =
                                (batch.used_split_events as usize).min(MAX_SPLIT_BARRIER_EVENTS);

                            for pass in &batch.passes {
                                match pass {
                                    CompiledPassSubmit::BarrierOnly { barriers, .. } => {
                                        record_barriers(&device.device, cmd, barriers);
                                    }
                                    CompiledPassSubmit::SetSplitEvent {
                                        event_idx,
                                        barriers,
                                        ..
                                    } => {
                                        let ev = ev_bank
                                            [(*event_idx as usize) % MAX_SPLIT_BARRIER_EVENTS];
                                        record_set_event(&device.device, cmd, ev, barriers);
                                    }
                                    CompiledPassSubmit::WaitSplitEvent {
                                        event_idx,
                                        barriers,
                                        ..
                                    } => {
                                        let ev = ev_bank
                                            [(*event_idx as usize) % MAX_SPLIT_BARRIER_EVENTS];
                                        record_wait_event(&device.device, cmd, ev, barriers);
                                    }
                                    CompiledPassSubmit::ComputeDispatch {
                                        barriers,
                                        pipeline,
                                        push_constants,
                                        groups,
                                        ..
                                    } => {
                                        record_barriers(&device.device, cmd, barriers);
                                        device.device.cmd_bind_pipeline(
                                            cmd,
                                            vk::PipelineBindPoint::COMPUTE,
                                            *pipeline,
                                        );
                                        device.device.cmd_bind_descriptor_sets(
                                            cmd,
                                            vk::PipelineBindPoint::COMPUTE,
                                            bindless.pipeline_layout,
                                            0,
                                            &[bindless.set],
                                            &[],
                                        );
                                        if !push_constants.is_empty() {
                                            device.device.cmd_push_constants(
                                                cmd,
                                                bindless.pipeline_layout,
                                                vk::ShaderStageFlags::ALL,
                                                0,
                                                push_constants,
                                            );
                                        }
                                        device
                                            .device
                                            .cmd_dispatch(cmd, groups[0], groups[1], groups[2]);
                                    }
                                    CompiledPassSubmit::ComputeDispatchIndirect {
                                        barriers,
                                        pipeline,
                                        push_constants,
                                        args_buffer,
                                        args_offset,
                                        ..
                                    } => {
                                        record_barriers(&device.device, cmd, barriers);
                                        device.device.cmd_bind_pipeline(
                                            cmd,
                                            vk::PipelineBindPoint::COMPUTE,
                                            *pipeline,
                                        );
                                        device.device.cmd_bind_descriptor_sets(
                                            cmd,
                                            vk::PipelineBindPoint::COMPUTE,
                                            bindless.pipeline_layout,
                                            0,
                                            &[bindless.set],
                                            &[],
                                        );
                                        if !push_constants.is_empty() {
                                            device.device.cmd_push_constants(
                                                cmd,
                                                bindless.pipeline_layout,
                                                vk::ShaderStageFlags::ALL,
                                                0,
                                                push_constants,
                                            );
                                        }
                                        device.device.cmd_dispatch_indirect(
                                            cmd,
                                            *args_buffer,
                                            *args_offset,
                                        );
                                    }
                                    CompiledPassSubmit::GraphicsSecondary {
                                        barriers,
                                        rendering,
                                        secondary_cmds,
                                        ..
                                    } => {
                                        record_barriers(&device.device, cmd, barriers);
                                        let colors: Vec<vk::RenderingAttachmentInfo> = rendering
                                            .color_attachments
                                            .iter()
                                            .map(|a| {
                                                vk::RenderingAttachmentInfo::default()
                                                    .image_view(a.view)
                                                    .image_layout(a.layout)
                                                    .load_op(a.load_op)
                                                    .store_op(a.store_op)
                                                    .clear_value(a.clear_value)
                                            })
                                            .collect();
                                        let depth_info = rendering.depth_attachment.map(|d| {
                                            vk::RenderingAttachmentInfo::default()
                                                .image_view(d.view)
                                                .image_layout(d.layout)
                                                .load_op(d.load_op)
                                                .store_op(d.store_op)
                                                .clear_value(d.clear_value)
                                        });
                                        let mut render_info = vk::RenderingInfo::default()
                                            .render_area(rendering.render_area)
                                            .layer_count(1)
                                            .color_attachments(&colors);
                                        if !secondary_cmds.is_empty() {
                                            render_info = render_info.flags(
                                                vk::RenderingFlags::CONTENTS_SECONDARY_COMMAND_BUFFERS,
                                            );
                                        }
                                        if let Some(ref di) = depth_info {
                                            render_info = render_info.depth_attachment(di);
                                        }
                                        device.device.cmd_begin_rendering(cmd, &render_info);
                                        if !secondary_cmds.is_empty() {
                                            device.device.cmd_execute_commands(cmd, secondary_cmds);
                                            secondary_executed += secondary_cmds.len() as u32;
                                        }
                                        device.device.cmd_end_rendering(cmd);
                                    }
                                    CompiledPassSubmit::CopyImageToBuffer {
                                        barriers,
                                        src_image,
                                        src_layout,
                                        dst_buffer,
                                        extent,
                                        ..
                                    } => {
                                        record_barriers(&device.device, cmd, barriers);
                                        let region = [vk::BufferImageCopy::default()
                                            .image_subresource(vk::ImageSubresourceLayers {
                                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                                mip_level: 0,
                                                base_array_layer: 0,
                                                layer_count: 1,
                                            })
                                            .image_extent(*extent)];
                                        device.device.cmd_copy_image_to_buffer(
                                            cmd,
                                            *src_image,
                                            *src_layout,
                                            *dst_buffer,
                                            &region,
                                        );
                                    }
                                    CompiledPassSubmit::FillBuffer {
                                        barriers,
                                        buffer,
                                        value,
                                        ..
                                    } => {
                                        record_barriers(&device.device, cmd, barriers);
                                        device.device.cmd_fill_buffer(
                                            cmd,
                                            *buffer,
                                            0,
                                            vk::WHOLE_SIZE,
                                            *value,
                                        );
                                    }
                                    CompiledPassSubmit::CopyBuffer {
                                        barriers,
                                        src,
                                        dst,
                                        size,
                                        ..
                                    } => {
                                        record_barriers(&device.device, cmd, barriers);
                                        let reg = [vk::BufferCopy {
                                            src_offset: 0,
                                            dst_offset: 0,
                                            size: *size,
                                        }];
                                        device.device.cmd_copy_buffer(cmd, *src, *dst, &reg);
                                    }
                                }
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
                                    src_img,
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
                            }

                            // Reset used Split Barrier Events at batch epilogue (after all WaitSplitEvent
                            // consumers finished — synchronized with next frame slot reuse via timeline wait!)
                            if ev_count > 0 {
                                let reset_stage = if is_async {
                                    vk::PipelineStageFlags2::COMPUTE_SHADER
                                } else {
                                    vk::PipelineStageFlags2::ALL_COMMANDS
                                };
                                for e in 0..ev_count {
                                    device.device.cmd_reset_event2(cmd, ev_bank[e], reset_stage);
                                }
                            }

                            device.device.end_command_buffer(cmd)?;
                        }

                        // Build exact Vulkan 1.3 Timeline Semaphore wait/signal lists for this batch
                        let mut wait_infos = Vec::new();
                        let starts_frame = b_idx == first_gfx_idx
                            || (is_async && batch.wait_batches.is_empty());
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
                            if let Some((sem, val)) = batch_signals.get(dep_idx).copied().flatten() {
                                wait_infos.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(sem)
                                        .value(val)
                                        .stage_mask(wait_stage),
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
                            let c_val = device
                                .compute_timeline_value
                                .fetch_add(1, Ordering::AcqRel)
                                + 1;
                            sig_infos.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(device.compute_timeline)
                                    .value(c_val)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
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
                                    Ok(false) => {}
                                    Ok(true) | Err(_) => {
                                        // Defer recreate to next frame start outside queue_lock!
                                        need_recreate = true;
                                    }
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
                        completed_frame.store(packet.frame_index, Ordering::Release);
                    } else if let Ok(done_tl) = device.completed_graphics_timeline()
                        && done_tl > 0
                    {
                        completed_frame.store(done_tl, Ordering::Release);
                    }

                    let stats = RhiStats {
                        last_submit_ms: t0.elapsed().as_secs_f32() * 1000.0,
                        total_frames_submitted: total_submitted,
                        secondary_cmdbufs_executed: secondary_executed,
                        transfer_copies_executed: transfer_copies,
                    };
                    *last_stats.lock().unwrap() = stats;
                    Ok(stats)
                })();

                if let Some(reply) = completion {
                    let _ = reply.send(res);
                }
            }
        }
    }

    let _ = device.wait_idle();
    unsafe { device.device.destroy_semaphore(fork_timeline, None) };
    for i in 0..MAX_FRAMES_IN_FLIGHT {
        unsafe {
            for b in 0..MAX_BATCHES_PER_QUEUE {
                for e in 0..MAX_SPLIT_BARRIER_EVENTS {
                    device.device.destroy_event(gfx_split_events[i][b][e], None);
                    device.device.destroy_event(comp_split_events[i][b][e], None);
                }
            }
            device.device.destroy_semaphore(img_avail_sems[i], None);
            device.device.destroy_command_pool(gfx_pools[i], None);
            device.device.destroy_command_pool(comp_pools[i], None);
            device.device.destroy_command_pool(xfer_pools[i], None);
        }
    }
    for sem in render_done_sems {
        unsafe { device.device.destroy_semaphore(sem, None) };
    }
    Ok(())
}

fn build_vk_barriers(
    plan: &BarrierPlan,
) -> (
    Vec<vk::MemoryBarrier2<'static>>,
    Vec<vk::ImageMemoryBarrier2<'static>>,
    Vec<vk::BufferMemoryBarrier2<'static>>,
) {
    let mem_barriers: Vec<vk::MemoryBarrier2<'static>> = plan
        .memory_barriers
        .iter()
        .map(|b| {
            vk::MemoryBarrier2::default()
                .src_stage_mask(b.src_stage)
                .src_access_mask(b.src_access)
                .dst_stage_mask(b.dst_stage)
                .dst_access_mask(b.dst_access)
        })
        .collect();

    let img_barriers: Vec<vk::ImageMemoryBarrier2<'static>> = plan
        .image_barriers
        .iter()
        .map(|b| {
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(b.src_stage)
                .src_access_mask(b.src_access)
                .dst_stage_mask(b.dst_stage)
                .dst_access_mask(b.dst_access)
                .old_layout(b.old_layout)
                .new_layout(b.new_layout)
                .image(b.image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: b.aspect,
                    base_mip_level: b.base_mip,
                    level_count: b.mip_count,
                    base_array_layer: b.base_layer,
                    layer_count: b.layer_count,
                })
        })
        .collect();

    let buf_barriers: Vec<vk::BufferMemoryBarrier2<'static>> = plan
        .buffer_barriers
        .iter()
        .map(|b| {
            vk::BufferMemoryBarrier2::default()
                .src_stage_mask(b.src_stage)
                .src_access_mask(b.src_access)
                .dst_stage_mask(b.dst_stage)
                .dst_access_mask(b.dst_access)
                .buffer(b.buffer)
                .offset(b.offset)
                .size(b.size)
        })
        .collect();

    (mem_barriers, img_barriers, buf_barriers)
}

fn record_barriers(device: &ash::Device, cmd: vk::CommandBuffer, plan: &BarrierPlan) {
    if plan.is_empty() {
        return;
    }
    let (mem_barriers, img_barriers, buf_barriers) = build_vk_barriers(plan);
    let dep = vk::DependencyInfo::default()
        .memory_barriers(&mem_barriers)
        .image_memory_barriers(&img_barriers)
        .buffer_memory_barriers(&buf_barriers);
    unsafe { device.cmd_pipeline_barrier2(cmd, &dep) };
}

fn record_set_event(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    event: vk::Event,
    plan: &BarrierPlan,
) {
    if plan.is_empty() {
        return;
    }
    let (mem_barriers, img_barriers, buf_barriers) = build_vk_barriers(plan);
    let dep = vk::DependencyInfo::default()
        .memory_barriers(&mem_barriers)
        .image_memory_barriers(&img_barriers)
        .buffer_memory_barriers(&buf_barriers);
    unsafe { device.cmd_set_event2(cmd, event, &dep) };
}

fn record_wait_event(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    event: vk::Event,
    plan: &BarrierPlan,
) {
    if plan.is_empty() {
        return;
    }
    let (mem_barriers, img_barriers, buf_barriers) = build_vk_barriers(plan);
    let dep = [vk::DependencyInfo::default()
        .memory_barriers(&mem_barriers)
        .image_memory_barriers(&img_barriers)
        .buffer_memory_barriers(&buf_barriers)];
    let events = [event];
    unsafe { device.cmd_wait_events2(cmd, &events, &dep) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        DynamicAttachmentDesc, DynamicRenderingPassDesc, ImageBarrierDesc, SecondaryRecorder,
        StagingCopyCmd, WorkerCommandPools,
    };
    use crate::resources::{GpuBuffer, GpuImage, StagingRingBuffer};
    use gpu_allocator::MemoryLocation;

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
            "test-vpage-dst",
            65536,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )
        .unwrap();
        let page = vec![0xABu8; 65536];
        let alloc = staging.allocate_and_write(&page, 64).unwrap().unwrap();

        // Test Dynamic Rendering + Worker Secondary Command Buffer + CopyImageToBuffer readback
        let img = GpuImage::new_2d(
            Arc::clone(&device),
            "m1-offscreen",
            64,
            64,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
            1,
        )
        .unwrap();
        let readback = GpuBuffer::new(
            Arc::clone(&device),
            "m1-readback",
            64 * 64 * 4,
            vk::BufferUsageFlags::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )
        .unwrap();

        pools.reset_frame_slot(0).unwrap();
        let sec_cmd = pools.acquire_secondary(1, 0).unwrap();
        let rec = SecondaryRecorder::begin_dynamic_rendering(
            &device.device,
            &bindless,
            sec_cmd,
            &[vk::Format::R8G8B8A8_UNORM],
            vk::Format::UNDEFINED,
            vk::Extent2D { width: 64, height: 64 },
        )
        .unwrap();
        let finished_sec = rec.finish().unwrap();

        let packet = RhiFramePacket {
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
                        name: "clear_and_secondary",
                        barriers: BarrierPlan {
                            memory_barriers: vec![],
                            image_barriers: vec![ImageBarrierDesc::full_range(
                                img.handle,
                                vk::ImageAspectFlags::COLOR,
                                vk::PipelineStageFlags2::TOP_OF_PIPE,
                                vk::AccessFlags2::NONE,
                                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                                vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                                vk::ImageLayout::UNDEFINED,
                                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            )],
                            buffer_barriers: vec![],
                        },
                        rendering: DynamicRenderingPassDesc {
                            render_area: vk::Rect2D {
                                offset: vk::Offset2D { x: 0, y: 0 },
                                extent: vk::Extent2D { width: 64, height: 64 },
                            },
                            color_attachments: vec![DynamicAttachmentDesc {
                                view: img.view,
                                layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                                load_op: vk::AttachmentLoadOp::CLEAR,
                                store_op: vk::AttachmentStoreOp::STORE,
                                clear_value: vk::ClearValue {
                                    color: vk::ClearColorValue {
                                        float32: [0.25, 0.5, 0.75, 1.0],
                                    },
                                },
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
                                vk::ImageAspectFlags::COLOR,
                                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                                vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                                vk::PipelineStageFlags2::COPY,
                                vk::AccessFlags2::TRANSFER_READ,
                                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            )],
                            buffer_barriers: vec![],
                        },
                        src_image: img.handle,
                        src_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        dst_buffer: readback.handle,
                        extent: vk::Extent3D {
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

        let stats = rhi.submit_and_wait(packet).expect("submit M1 frame on RTX 5070");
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
        for f in 1..=10u64 {
            let pkt = RhiFramePacket {
                frame_index: f,
                transfer_copies: vec![],
                image_copies: vec![],
                batches: vec![],
                present_blit_src: None,
            };
            let tl = rhi.submit_async(pkt).expect("async submit pipelined frame");
            assert!(tl > last_tl);
            last_tl = tl;
        }
        rhi.flush().expect("flush all pipelined frames");
        assert!(device.completed_graphics_timeline().unwrap() >= last_tl);
        assert_eq!(rhi.latest_stats().total_frames_submitted, 10);
    }
}
