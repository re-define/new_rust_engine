//! Queue-specific DMA transfer submission, primary command buffer recording, and Sync2 batch submit.

use super::frame_slot::FrameSlot;
use super::present::record_swapchain_blit;
use super::{record, uploads};
use crate::batch_pool::BatchPool;
use crate::convert::{vk_buffer, vk_stage_flags};
use crate::device::{QueueFamilyIndices, VulkanDevice};
use crate::profiler::{GpuPassKind, GpuQueue, TimestampSlot};
use crate::resources::BindlessHeap;
use crate::swapchain::{SwapchainImage, VulkanSwapchain};
use anyhow::Result;
use ash::vk;
use engine_rhi::{
    Extent2D, ImageHandle, RhiQueueKind, RhiSubmitBatch, StagingCopyCmd, StagingImageCopyCmd,
};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BatchQueue {
    Graphics,
    AsyncCompute,
    Transfer,
}

impl BatchQueue {
    /// A fallback compute or transfer batch may need the graphics upload
    /// prologue and frame waits before the first logical graphics batch.
    pub(super) fn first_graphics_batch(
        batches: &[RhiSubmitBatch],
        queues: &QueueFamilyIndices,
    ) -> usize {
        batches
            .iter()
            .position(|batch| Self::resolve(batch.queue, queues) == Self::Graphics)
            .expect("prepared frame ends with a graphics batch")
    }

    pub(super) fn resolve(kind: RhiQueueKind, queues: &QueueFamilyIndices) -> Self {
        if kind == RhiQueueKind::AsyncCompute && queues.has_dedicated_compute {
            Self::AsyncCompute
        } else if kind == RhiQueueKind::Transfer && queues.has_dedicated_transfer {
            Self::Transfer
        } else {
            Self::Graphics
        }
    }

    pub(super) fn span_name(self) -> &'static str {
        match self {
            Self::AsyncCompute => "ComputeBatch",
            Self::Transfer => "TransferBatch",
            Self::Graphics => "GraphicsBatch",
        }
    }

    fn gpu_queue(self) -> GpuQueue {
        match self {
            Self::AsyncCompute => GpuQueue::AsyncCompute,
            Self::Transfer => GpuQueue::Transfer,
            Self::Graphics => GpuQueue::Graphics,
        }
    }

    fn reset_stage(self) -> vk::PipelineStageFlags2 {
        match self {
            Self::AsyncCompute => vk::PipelineStageFlags2::COMPUTE_SHADER,
            Self::Transfer => vk::PipelineStageFlags2::ALL_TRANSFER,
            Self::Graphics => vk::PipelineStageFlags2::ALL_COMMANDS,
        }
    }

    fn start_stage(self, async_stages: vk::PipelineStageFlags2) -> vk::PipelineStageFlags2 {
        match self {
            Self::AsyncCompute => async_stages,
            Self::Transfer => vk::PipelineStageFlags2::ALL_TRANSFER,
            Self::Graphics => vk::PipelineStageFlags2::ALL_COMMANDS,
        }
    }
}

#[derive(Default)]
pub(super) struct BatchMetrics {
    pub secondary_executed: u32,
    pub barriers_input: u32,
    pub barriers_submitted: u32,
    pub bind_calls_saved: u32,
}

/// Reusable RHI-thread scratch vectors eliminating per-batch and per-pass heap allocations.
#[derive(Default)]
pub(super) struct SubmitScratch {
    pub rec_state: record::RecordState,
    pub batch_signals: Vec<Option<(vk::Semaphore, u64)>>,
    pub wait_infos: Vec<vk::SemaphoreSubmitInfo<'static>>,
    pub sig_infos: Vec<vk::SemaphoreSubmitInfo<'static>>,
}

pub(super) struct BatchRecordArgs<'a> {
    pub batch_idx: usize,
    pub queue: BatchQueue,
    pub batch: &'a RhiSubmitBatch,
    pub is_first_gfx: bool,
    pub is_last_gfx: bool,
    pub xfer_img_copies: &'a [&'a StagingImageCopyCmd],
    pub gfx_img_copies: &'a [&'a StagingImageCopyCmd],
    pub present_blit_src: Option<(ImageHandle, Extent2D)>,
    pub acquired_present: Option<SwapchainImage>,
}

pub(super) struct PresentSubmit<'a> {
    pub swapchain: Option<&'a mut VulkanSwapchain>,
    pub image_available: vk::Semaphore,
    pub acquired: Option<SwapchainImage>,
    pub blit_src: Option<(ImageHandle, Extent2D)>,
    pub need_recreate: &'a mut bool,
    pub present_source: &'a mut Option<[u32; 2]>,
    pub presented: bool,
}

pub(super) struct FrameSyncState<'a> {
    pub scratch: &'a mut SubmitScratch,
    pub last_submitted_tl: u64,
    pub wait_transfer_val: u64,
    pub target_tl: u64,
    pub first_gfx_idx: usize,
    pub last_gfx_idx: usize,
    pub last_frame_compute_tl: u64,
    pub last_frame_transfer_tl: u64,
    pub profile_enabled: bool,
    pub fork_timeline: vk::Semaphore,
    pub fork_tl_val: &'a mut u64,
}

pub(super) fn submit_transfer_batch(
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
    // Synchronize shared GPU-buffer overwrites (e.g. material/mesh tables) against Frame N-1.
    let wait_slot = (!transfer_copies.is_empty() && last_submitted_tl > 0).then(|| {
        vk::SemaphoreSubmitInfo::default()
            .semaphore(device.graphics_timeline)
            .value(last_submitted_tl)
            .stage_mask(vk::PipelineStageFlags2::COPY)
    });
    let sig_info = [vk::SemaphoreSubmitInfo::default()
        .semaphore(device.transfer_timeline)
        .value(wait_transfer_val)
        .stage_mask(if profile.enabled() {
            vk::PipelineStageFlags2::ALL_COMMANDS
        } else {
            vk::PipelineStageFlags2::COPY
        })];
    let submit = [vk::SubmitInfo2::default()
        .wait_semaphore_infos(wait_slot.as_slice())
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

pub(super) fn record_batch(
    device: &VulkanDevice,
    bindless: &BindlessHeap,
    slot: &mut FrameSlot,
    args: &BatchRecordArgs<'_>,
    rec_state: &mut record::RecordState,
    metrics: &mut BatchMetrics,
) -> Result<vk::CommandBuffer> {
    let FrameSlot {
        graphics,
        compute,
        transfer,
        profile,
        ..
    } = slot;
    let pool = match args.queue {
        BatchQueue::AsyncCompute => compute.as_mut().expect("dedicated compute batch pool"),
        BatchQueue::Transfer => transfer,
        BatchQueue::Graphics => graphics,
    };
    let (cmd, ev_bank) = pool.next(args.batch.used_split_events)?;
    unsafe {
        device.device.begin_command_buffer(
            cmd,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )?;

        profile.begin_batch(
            cmd,
            Some(args.batch_idx),
            args.queue.gpu_queue(),
            &args.batch.wait_batches,
        );
        // Fresh image DMA has completed. Patch resident atlases on graphics
        // after the preceding frame's shader reads.
        if args.is_first_gfx {
            if !args.xfer_img_copies.is_empty() {
                uploads::make_sampled(&device.device, cmd, args.xfer_img_copies);
                profile.mark(cmd, "TransitionUploadedImages", GpuPassKind::Barrier);
            }
            if !args.gfx_img_copies.is_empty() {
                uploads::copy(&device.device, cmd, args.gfx_img_copies);
                uploads::make_sampled(&device.device, cmd, args.gfx_img_copies);
                profile.mark(cmd, "PatchResidentImages", GpuPassKind::Copy);
            }
        }

        rec_state.reset_for_batch();
        for pass in &args.batch.passes {
            let (sec, fold) = record::record_pass(device, bindless, cmd, ev_bank, pass, rec_state);
            metrics.secondary_executed += sec;
            metrics.barriers_input += fold.input_barriers as u32;
            metrics.barriers_submitted += fold.output_barriers as u32;
            profile.end_pass(cmd, pass);
        }
        metrics.bind_calls_saved += rec_state.bind_calls_saved;

        // Optional Swapchain Blit on the final Graphics batch
        if args.is_last_gfx
            && let (Some((src_img, src_ext)), Some(dst)) =
                (args.present_blit_src, args.acquired_present)
        {
            record_swapchain_blit(&device.device, cmd, src_img, src_ext, dst.image, dst.extent);
            profile.mark(cmd, "SwapchainBlit", GpuPassKind::Blit);
        }

        // Reset used Split Barrier Events at batch epilogue (after all WaitSplitEvent
        // consumers finished — synchronized with next frame slot reuse via timeline wait!)
        if !ev_bank.is_empty() {
            let reset_stage = args.queue.reset_stage();
            for &event in ev_bank {
                device.device.cmd_reset_event2(cmd, event, reset_stage);
            }
            profile.mark(cmd, "ResetSplitEvents", GpuPassKind::ResetEvent);
        }

        device.device.end_command_buffer(cmd)?;
    }
    Ok(cmd)
}

impl FrameSyncState<'_> {
    fn build_wait_infos(
        &mut self,
        device: &VulkanDevice,
        batch_idx: usize,
        queue: BatchQueue,
        batch: &RhiSubmitBatch,
        async_stages: vk::PipelineStageFlags2,
        present: &PresentSubmit<'_>,
    ) {
        let wait_infos = &mut self.scratch.wait_infos;
        wait_infos.clear();
        let starts_frame = batch_idx == self.first_gfx_idx
            || (queue != BatchQueue::Graphics && batch.wait_batches.is_empty());
        if starts_frame {
            let start_stage = queue.start_stage(async_stages);
            if self.last_submitted_tl > 0 {
                wait_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(device.graphics_timeline)
                        .value(self.last_submitted_tl)
                        .stage_mask(start_stage),
                );
            }
            if self.wait_transfer_val > 0 {
                wait_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(device.transfer_timeline)
                        .value(self.wait_transfer_val)
                        .stage_mask(start_stage),
                );
            }
        }
        for &(dep_idx, wait_stage) in &batch.wait_batches {
            if let Some((sem, val)) = self.scratch.batch_signals.get(dep_idx).copied().flatten() {
                wait_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(sem)
                        .value(val)
                        .stage_mask(vk_stage_flags(wait_stage)),
                );
            }
        }
        if batch_idx == self.last_gfx_idx && present.acquired.is_some() {
            wait_infos.push(
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(present.image_available)
                    .stage_mask(
                        vk::PipelineStageFlags2::BLIT
                            | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    ),
            );
        }
    }

    fn build_signal_infos(
        &mut self,
        device: &VulkanDevice,
        batch_idx: usize,
        queue: BatchQueue,
        batch: &RhiSubmitBatch,
        async_stages: vk::PipelineStageFlags2,
        present: &PresentSubmit<'_>,
    ) {
        let sig_infos = &mut self.scratch.sig_infos;
        sig_infos.clear();
        match queue {
            BatchQueue::AsyncCompute => {
                let c_val = device.compute_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
                sig_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(device.compute_timeline)
                        .value(c_val)
                        .stage_mask(if self.profile_enabled {
                            vk::PipelineStageFlags2::ALL_COMMANDS
                        } else {
                            async_stages
                        }),
                );
                self.scratch.batch_signals[batch_idx] = Some((device.compute_timeline, c_val));
                self.last_frame_compute_tl = c_val;
            }
            BatchQueue::Transfer => {
                let t_val = device
                    .transfer_timeline_value
                    .fetch_add(1, Ordering::AcqRel)
                    + 1;
                sig_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(device.transfer_timeline)
                        .value(t_val)
                        .stage_mask(if self.profile_enabled {
                            vk::PipelineStageFlags2::ALL_COMMANDS
                        } else {
                            vk::PipelineStageFlags2::ALL_TRANSFER
                        }),
                );
                self.scratch.batch_signals[batch_idx] = Some((device.transfer_timeline, t_val));
                self.last_frame_transfer_tl = t_val;
            }
            BatchQueue::Graphics => {
                if batch.needs_signal {
                    *self.fork_tl_val += 1;
                    let f_val = *self.fork_tl_val;
                    sig_infos.push(
                        vk::SemaphoreSubmitInfo::default()
                            .semaphore(self.fork_timeline)
                            .value(f_val)
                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                    );
                    self.scratch.batch_signals[batch_idx] = Some((self.fork_timeline, f_val));
                }
                if batch_idx == self.last_gfx_idx {
                    sig_infos.push(
                        vk::SemaphoreSubmitInfo::default()
                            .semaphore(device.graphics_timeline)
                            .value(self.target_tl)
                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                    );
                    if let Some(dst) = present.acquired {
                        sig_infos.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(dst.render_done)
                                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                        );
                    }
                }
            }
        }
    }

    pub(super) fn submit_batch(
        &mut self,
        device: &VulkanDevice,
        batch_idx: usize,
        queue: BatchQueue,
        batch: &RhiSubmitBatch,
        cmd: vk::CommandBuffer,
        present: &mut PresentSubmit<'_>,
    ) -> Result<()> {
        let async_stages = vk::PipelineStageFlags2::COMPUTE_SHADER
            | vk::PipelineStageFlags2::TRANSFER
            | if device.rt_khr.is_some() {
                vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR
            } else {
                vk::PipelineStageFlags2::NONE
            };

        self.build_wait_infos(device, batch_idx, queue, batch, async_stages, present);
        self.build_signal_infos(device, batch_idx, queue, batch, async_stages, present);

        let cb_info = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let submit = [vk::SubmitInfo2::default()
            .wait_semaphore_infos(&self.scratch.wait_infos)
            .command_buffer_infos(&cb_info)
            .signal_semaphore_infos(&self.scratch.sig_infos)];

        match queue {
            BatchQueue::AsyncCompute => {
                let _lock = device.compute_queue_lock.lock().unwrap();
                unsafe {
                    device.device.queue_submit2(
                        device.compute_queue,
                        &submit,
                        vk::Fence::null(),
                    )?;
                }
            }
            BatchQueue::Transfer => {
                let _lock = device.transfer_lock().lock().unwrap();
                unsafe {
                    device.device.queue_submit2(
                        device.transfer_queue,
                        &submit,
                        vk::Fence::null(),
                    )?;
                }
            }
            BatchQueue::Graphics => {
                let _lock = device.graphics_queue_lock.lock().unwrap();
                unsafe {
                    device.device.queue_submit2(
                        device.graphics_queue,
                        &submit,
                        vk::Fence::null(),
                    )?;
                }
                if batch_idx == self.last_gfx_idx
                    && let (Some(dst), Some(sc)) =
                        (present.acquired, present.swapchain.as_deref_mut())
                {
                    present.presented = true;
                    match sc.present(device.graphics_queue, dst, self.target_tl) {
                        Ok(suboptimal) => {
                            *present.present_source =
                                present.blit_src.map(|(_, size)| [size.width, size.height]);
                            *present.need_recreate |= suboptimal;
                        }
                        // Defer recreation until outside the queue lock.
                        Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => *present.need_recreate = true,
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }
        Ok(())
    }
}
