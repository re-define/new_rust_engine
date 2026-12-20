//! Compiled GPU frame packets, multi-queue submission batches, and pass descriptors.

use anyhow::Result;
use engine_rhi::{
    BarrierPlan, BufferHandle, CommandBufferHandle, DeviceSize, DynamicRenderingPassDesc, Extent2D,
    Extent3D, ExternalDispatch, ImageHandle, ImageLayout, ImageViewHandle, PipelineHandle,
    RhiQueueKind, StageFlags, StagingCopyCmd, StagingImageCopyCmd,
};

pub enum CompiledPassSubmit {
    External {
        name: &'static str,
        barriers: BarrierPlan,
        images: Vec<(ImageHandle, ImageViewHandle, bool)>,
        dispatch: ExternalDispatch,
    },
    Acceleration {
        name: &'static str,
        barriers: BarrierPlan,
        build: crate::mega::AccelerationBuild,
    },
    /// Dynamic Rendering pass whose draws were recorded in parallel by Task Workers
    /// into Secondary Command Buffers and stitched via `vkCmdExecuteCommands`.
    GraphicsSecondary {
        // Preserve all logical names when RDG folds draws into one rendering scope.
        name: std::borrow::Cow<'static, str>,
        barriers: BarrierPlan,
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<CommandBufferHandle>,
    },
    /// Compute pass executed directly on Primary Command Buffer (Bindless + Push Constants).
    ComputeDispatch {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: PipelineHandle,
        push_constants: Vec<u8>,
        groups: [u32; 3],
    },
    /// GPU-driven indirect compute pass (`vkCmdDispatchIndirect`) for level-by-level BVH & Cluster DAG culling!
    ComputeDispatchIndirect {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: PipelineHandle,
        push_constants: Vec<u8>,
        args_buffer: BufferHandle,
        args_offset: DeviceSize,
    },
    /// Image-to-buffer copy (used for offscreen video capture / GPU feedback readback).
    CopyImageToBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src_image: ImageHandle,
        src_layout: ImageLayout,
        dst_buffer: BufferHandle,
        extent: Extent3D,
    },
    /// Standalone transition / synchronization barrier (e.g. before swapchain present).
    BarrierOnly {
        name: &'static str,
        barriers: BarrierPlan,
    },
    /// GPU-side fast buffer fill (`vkCmdFillBuffer`) for zeroing `GpuOnly` atomic counters/args.
    FillBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        buffer: BufferHandle,
        value: u32,
    },
    /// GPU-side buffer-to-buffer DMA copy (`vkCmdCopyBuffer`) for zero-stall `GpuOnly -> GpuToCpu` readback.
    CopyBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src: BufferHandle,
        dst: BufferHandle,
        size: DeviceSize,
    },
    /// Split Barrier begin (`vkCmdSetEvent2`, GPU-only `VkEvent`) placed at Producer Epilogue.
    SetSplitEvent {
        name: &'static str,
        event_idx: u32,
        barriers: BarrierPlan,
    },
    /// Split Barrier end (`vkCmdWaitEvents2`, GPU-only `VkEvent`) placed at Consumer Prologue.
    WaitSplitEvent {
        name: &'static str,
        event_idx: u32,
        barriers: BarrierPlan,
    },
}

/// One GPU hardware queue submission batch produced by the RDG Async Compute Fork/Join scheduler.
pub struct RhiSubmitBatch {
    pub queue: RhiQueueKind,
    pub passes: Vec<CompiledPassSubmit>,
    /// `(batch_index, wait_stage)` on the opposite hardware queue that this batch must wait for.
    pub wait_batches: Vec<(usize, StageFlags)>,
    /// True when a later batch on the opposite queue depends on this batch's timeline signal.
    pub needs_signal: bool,
    /// Number of GPU-only split barrier events (`0..MAX_SPLIT_BARRIER_EVENTS`) used in this batch.
    pub used_split_events: u32,
}

/// Complete frame execution packet sent from Render Thread to RHI Thread.
pub struct RhiFramePacket {
    pub resources: Option<Box<crate::ResourceFrame>>,
    pub frame_index: u64,
    pub transfer_copies: Vec<StagingCopyCmd>,
    pub image_copies: Vec<StagingImageCopyCmd>,
    /// Multi-queue RDG Fork/Join submission batches (`Graphics` || `AsyncCompute`).
    pub batches: Vec<RhiSubmitBatch>,
    /// Optional LDR image (`TransferSrcOptimal`) to blit into the active `VulkanSwapchain` and present.
    pub present_blit_src: Option<(ImageHandle, Extent2D)>,
}

impl RhiFramePacket {
    /// Check references before reserving a timeline value. Ensure the final graphics
    /// signal covers the last compute submission even for a compute-only packet.
    pub(crate) fn prepare_submission(&mut self) -> Result<()> {
        let mut pending_compute = None;
        let mut signaled = Vec::new();
        for (i, batch) in self.batches.iter().enumerate() {
            for &(source, _) in &batch.wait_batches {
                anyhow::ensure!(
                    source < i && self.batches[source].needs_signal,
                    "batch {i} waits on invalid producer {source}"
                );
                if batch.queue == RhiQueueKind::Graphics && pending_compute == Some(source) {
                    pending_compute = None;
                }
            }
            if batch.queue == RhiQueueKind::AsyncCompute {
                pending_compute = Some(i);
            }
            anyhow::ensure!(
                batch.used_split_events as usize <= batch.passes.len(),
                "invalid event count in batch {i}"
            );
            signaled.clear();
            signaled.resize(batch.used_split_events as usize, false);
            for pass in &batch.passes {
                match pass {
                    CompiledPassSubmit::External {
                        name,
                        images,
                        dispatch,
                        ..
                    } => {
                        anyhow::ensure!(
                            batch.queue == RhiQueueKind::Graphics,
                            "{name} needs a graphics primary command buffer"
                        );
                        anyhow::ensure!(
                            images.iter().any(|(_, _, write)| *write)
                                && !dispatch.fallback_pipeline.is_null()
                                && !dispatch.groups.contains(&0),
                            "{name} needs a declared output and a valid fallback dispatch"
                        );
                    }
                    CompiledPassSubmit::SetSplitEvent { event_idx, .. } => {
                        let slot = signaled.get_mut(*event_idx as usize).ok_or_else(|| {
                            anyhow::anyhow!("invalid event {event_idx} in batch {i}")
                        })?;
                        anyhow::ensure!(!*slot, "event {event_idx} set twice in batch {i}");
                        *slot = true;
                    }
                    CompiledPassSubmit::WaitSplitEvent { event_idx, .. } => {
                        anyhow::ensure!(
                            signaled.get(*event_idx as usize) == Some(&true),
                            "wait before set on event {event_idx} in batch {i}"
                        );
                    }
                    _ => {}
                }
            }
        }
        if self
            .batches
            .last()
            .is_none_or(|b| b.queue != RhiQueueKind::Graphics)
        {
            self.batches.push(RhiSubmitBatch {
                queue: RhiQueueKind::Graphics,
                passes: vec![],
                wait_batches: vec![],
                needs_signal: false,
                used_split_events: 0,
            });
        }
        if let Some(i) = pending_compute {
            self.batches[i].needs_signal = true;
            self.batches
                .last_mut()
                .unwrap()
                .wait_batches
                .push((i, StageFlags::ALL_COMMANDS));
        }
        Ok(())
    }
}
