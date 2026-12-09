use crate::commands::{BarrierPlan, CompiledPassSubmit, RhiFramePacket};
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
        completion: Option<Sender<Result<RhiStats>>>,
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
    tx: Sender<RhiMsg>,
    completed_frame: Arc<AtomicU64>,
    /// Wait-free coalesced desired viewport extent `(width << 32) | height` (eliminates resize deadlock!).
    desired_extent: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

pub type RhiThreadHandle = RhiThread;

impl RhiThread {
    pub fn spawn(
        device: Arc<VulkanDevice>,
        bindless: Arc<BindlessHeap>,
        deletion_queue: Arc<DeferredDeletionQueue>,
        swapchain: Option<VulkanSwapchain>,
    ) -> Result<Self> {
        let (tx, rx) = bounded::<RhiMsg>(MAX_FRAMES_IN_FLIGHT + 2);
        let completed_frame = Arc::new(AtomicU64::new(0));
        let completed_clone = Arc::clone(&completed_frame);
        let init_ext = swapchain
            .as_ref()
            .map(|sc| pack_extent([sc.extent.width, sc.extent.height]))
            .unwrap_or(0);
        let desired_extent = Arc::new(AtomicU64::new(init_ext));
        let extent_clone = Arc::clone(&desired_extent);

        let join = thread::Builder::new()
            .name("engine-rhi-thread".into())
            .spawn(move || {
                if let Err(e) = rhi_thread_loop(
                    device,
                    bindless,
                    deletion_queue,
                    swapchain,
                    rx,
                    completed_clone,
                    extent_clone,
                ) {
                    eprintln!("[RHI Thread] fatal error: {e:#}");
                }
            })?;

        Ok(Self {
            tx,
            completed_frame,
            desired_extent,
            join: Some(join),
        })
    }

    /// Submit a compiled `RhiFramePacket` asynchronously (3-frame pipelined mode).
    pub fn submit_async(&self, packet: RhiFramePacket) -> Result<()> {
        self.tx.send(RhiMsg::SubmitFrame {
            packet,
            completion: None,
        })?;
        Ok(())
    }

    /// Submit a compiled `RhiFramePacket` and wait for GPU completion (deterministic video capture / tests).
    pub fn submit_and_wait(&self, packet: RhiFramePacket) -> Result<RhiStats> {
        let (done_tx, done_rx) = bounded(1);
        self.tx.send(RhiMsg::SubmitFrame {
            packet,
            completion: Some(done_tx),
        })?;
        done_rx.recv()?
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

fn rhi_thread_loop(
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    deletion_queue: Arc<DeferredDeletionQueue>,
    mut swapchain: Option<VulkanSwapchain>,
    rx: Receiver<RhiMsg>,
    completed_frame: Arc<AtomicU64>,
    desired_extent: Arc<AtomicU64>,
) -> Result<()> {
    // Primary Command Pools per frame-in-flight for Graphics & Dedicated Transfer queues
    let mut gfx_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
    let mut gfx_cmds = [vk::CommandBuffer::null(); MAX_FRAMES_IN_FLIGHT];
    let mut xfer_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
    let mut xfer_cmds = [vk::CommandBuffer::null(); MAX_FRAMES_IN_FLIGHT];
    let mut img_avail_sems = [vk::Semaphore::null(); MAX_FRAMES_IN_FLIGHT];
    let mut render_done_sems = [vk::Semaphore::null(); MAX_FRAMES_IN_FLIGHT];
    let mut slot_timelines = [0u64; MAX_FRAMES_IN_FLIGHT];

    for i in 0..MAX_FRAMES_IN_FLIGHT {
        img_avail_sems[i] = unsafe {
            device
                .device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        }?;
        render_done_sems[i] = unsafe {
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
        gfx_cmds[i] = unsafe {
            device.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(gfx_pools[i])
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }?[0];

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
    }

    let mut total_submitted = 0u64;
    let mut need_recreate = false;

    while let Ok(msg) = rx.recv() {
        match msg {
            RhiMsg::Shutdown => break,
            RhiMsg::SubmitFrame { packet, completion } => {
                let t0 = Instant::now();
                let slot = (packet.frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
                let res = (|| -> Result<RhiStats> {
                    // Wait for this frame slot's previous GPU execution before reusing its primary pool
                    if slot_timelines[slot] > 0 {
                        device.wait_timeline(device.graphics_timeline, slot_timelines[slot])?;
                    }
                    let completed_tl = device.completed_graphics_timeline()?;
                    deletion_queue.collect(completed_tl);

                    // 1. Optional Dedicated Transfer Queue DMA batch for 64 KiB virtual pages
                    let mut wait_transfer_val = 0u64;
                    let transfer_copies = packet.transfer_copies.len() as u32;
                    if !packet.transfer_copies.is_empty() {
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
                            device.device.end_command_buffer(xfer_cmds[slot])?;
                        }
                        wait_transfer_val =
                            device.transfer_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
                        let cb_info =
                            [vk::CommandBufferSubmitInfo::default().command_buffer(xfer_cmds[slot])];
                        let sig_info = [vk::SemaphoreSubmitInfo::default()
                            .semaphore(device.transfer_timeline)
                            .value(wait_transfer_val)
                            .stage_mask(vk::PipelineStageFlags2::COPY)];
                        let submit = [vk::SubmitInfo2::default()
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

                    // 2. Primary Graphics/Compute Command Buffer assembly + Secondary CmdBuf stitching
                    let cmd = gfx_cmds[slot];
                    let mut secondary_executed = 0u32;
                    unsafe {
                        device
                            .device
                            .reset_command_pool(gfx_pools[slot], vk::CommandPoolResetFlags::empty())?;
                        device.device.begin_command_buffer(
                            cmd,
                            &vk::CommandBufferBeginInfo::default()
                                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                        )?;

                        for pass in &packet.passes {
                            match pass {
                                CompiledPassSubmit::BarrierOnly { barriers, .. } => {
                                    record_barriers(&device.device, cmd, barriers);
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
                            }
                        }

                        // Optional Swapchain Blit (ldr_output TRANSFER_SRC_OPTIMAL -> Swapchain PRESENT_SRC_KHR)
                        if let (Some((src_img, src_ext)), Some((_, dst_img, dst_ext))) =
                            (packet.present_blit_src, acquired_present)
                        {
                            let to_dst = [vk::ImageMemoryBarrier2::default()
                                .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT | vk::PipelineStageFlags2::BLIT)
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
                            let dep_dst = vk::DependencyInfo::default().image_memory_barriers(&to_dst);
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
                            let dep_pres = vk::DependencyInfo::default().image_memory_barriers(&to_present);
                            device.device.cmd_pipeline_barrier2(cmd, &dep_pres);
                        }

                        device.device.end_command_buffer(cmd)?;
                    }

                    // 3. Submit via Vulkan 1.3 vkQueueSubmit2
                    let next_tl =
                        device.graphics_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
                    let mut wait_infos = Vec::new();
                    if wait_transfer_val > 0 {
                        wait_infos.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(device.transfer_timeline)
                                .value(wait_transfer_val)
                                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                        );
                    }
                    if acquired_present.is_some() {
                        wait_infos.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(img_avail_sems[slot])
                                .stage_mask(vk::PipelineStageFlags2::BLIT | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT),
                        );
                    }
                    let cb_info = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
                    let mut sig_infos = vec![
                        vk::SemaphoreSubmitInfo::default()
                            .semaphore(device.graphics_timeline)
                            .value(next_tl)
                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                    ];
                    if acquired_present.is_some() {
                        sig_infos.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(render_done_sems[slot])
                                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                        );
                    }
                    let submit = [vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&wait_infos)
                        .command_buffer_infos(&cb_info)
                        .signal_semaphore_infos(&sig_infos)];

                    {
                        let _lock = device.graphics_queue_lock.lock().unwrap();
                        unsafe {
                            device.device.queue_submit2(
                                device.graphics_queue,
                                &submit,
                                vk::Fence::null(),
                            )?;
                        }
                        if let (Some((img_idx, _, _)), Some(sc)) =
                            (acquired_present, swapchain.as_mut())
                        {
                            match sc.present(device.graphics_queue, render_done_sems[slot], img_idx)
                            {
                                Ok(false) => {}
                                Ok(true) | Err(_) => {
                                    // Defer recreate to next frame start outside queue_lock!
                                    need_recreate = true;
                                }
                            }
                        }
                    }
                    slot_timelines[slot] = next_tl;
                    total_submitted += 1;

                    if completion.is_some() {
                        device.wait_timeline(device.graphics_timeline, next_tl)?;
                        completed_frame.store(packet.frame_index, Ordering::Release);
                    } else if let Ok(done_tl) = device.completed_graphics_timeline()
                        && done_tl >= next_tl.saturating_sub(MAX_FRAMES_IN_FLIGHT as u64)
                    {
                        completed_frame.store(
                            packet.frame_index.saturating_sub(1),
                            Ordering::Release,
                        );
                    }

                    Ok(RhiStats {
                        last_submit_ms: t0.elapsed().as_secs_f32() * 1000.0,
                        total_frames_submitted: total_submitted,
                        secondary_cmdbufs_executed: secondary_executed,
                        transfer_copies_executed: transfer_copies,
                    })
                })();

                if let Some(reply) = completion {
                    let _ = reply.send(res);
                }
            }
        }
    }

    let _ = device.wait_idle();
    for i in 0..MAX_FRAMES_IN_FLIGHT {
        unsafe {
            device.device.destroy_semaphore(img_avail_sems[i], None);
            device.device.destroy_semaphore(render_done_sems[i], None);
            device.device.destroy_command_pool(gfx_pools[i], None);
            device.device.destroy_command_pool(xfer_pools[i], None);
        }
    }
    Ok(())
}

fn record_barriers(device: &ash::Device, cmd: vk::CommandBuffer, plan: &BarrierPlan) {
    if plan.image_barriers.is_empty() && plan.buffer_barriers.is_empty() {
        return;
    }
    let img_barriers: Vec<vk::ImageMemoryBarrier2> = plan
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
                    base_mip_level: 0,
                    level_count: vk::REMAINING_MIP_LEVELS,
                    base_array_layer: 0,
                    layer_count: vk::REMAINING_ARRAY_LAYERS,
                })
        })
        .collect();

    let buf_barriers: Vec<vk::BufferMemoryBarrier2> = plan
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

    let dep = vk::DependencyInfo::default()
        .image_memory_barriers(&img_barriers)
        .buffer_memory_barriers(&buf_barriers);
    unsafe { device.cmd_pipeline_barrier2(cmd, &dep) };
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
            passes: vec![
                CompiledPassSubmit::GraphicsSecondary {
                    name: "clear_and_secondary",
                    barriers: BarrierPlan {
                        image_barriers: vec![ImageBarrierDesc {
                            image: img.handle,
                            aspect: vk::ImageAspectFlags::COLOR,
                            src_stage: vk::PipelineStageFlags2::TOP_OF_PIPE,
                            src_access: vk::AccessFlags2::NONE,
                            dst_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                            dst_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                            old_layout: vk::ImageLayout::UNDEFINED,
                            new_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        }],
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
                        image_barriers: vec![ImageBarrierDesc {
                            image: img.handle,
                            aspect: vk::ImageAspectFlags::COLOR,
                            src_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                            src_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                            dst_stage: vk::PipelineStageFlags2::COPY,
                            dst_access: vk::AccessFlags2::TRANSFER_READ,
                            old_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            new_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        }],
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
            present_swapchain_image: None,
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
}
