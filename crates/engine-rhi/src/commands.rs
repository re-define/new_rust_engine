//! Backend-agnostic barriers, dynamic rendering descriptors, transfer copies, and external kernels.

use crate::handles::{
    BufferHandle, CommandBufferHandle, DeviceSize, ImageHandle, ImageViewHandle, PipelineHandle,
    REMAINING_ARRAY_LAYERS, REMAINING_MIP_LEVELS, WHOLE_SIZE,
};
use crate::types::{
    AccessFlags, ClearValue, Extent2D, Extent3D, ImageAspect, ImageLayout, LoadOp, PushConstants,
    Rect2D, StageFlags, StoreOp,
};
use anyhow::{Result, anyhow, bail, ensure};
use std::any::Any;
use std::borrow::Cow;
use std::ops::Range;

/// RDG budget for GPU-only events per batch for split barriers (`SetEvent`/`WaitEvents`).
pub const MAX_SPLIT_BARRIER_EVENTS: usize = 32;

/// Per-subresource image barrier translated by the RHI backend.
#[derive(Clone, Copy, Debug)]
pub struct ImageBarrierDesc {
    pub image: ImageHandle,
    pub aspect: ImageAspect,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub src_stage: StageFlags,
    pub src_access: AccessFlags,
    pub dst_stage: StageFlags,
    pub dst_access: AccessFlags,
    pub old_layout: ImageLayout,
    pub new_layout: ImageLayout,
}

impl ImageBarrierDesc {
    pub const fn full_range(
        image: ImageHandle,
        aspect: ImageAspect,
        src: (StageFlags, AccessFlags, ImageLayout),
        dst: (StageFlags, AccessFlags, ImageLayout),
    ) -> Self {
        Self {
            image,
            aspect,
            base_mip: 0,
            mip_count: REMAINING_MIP_LEVELS,
            base_layer: 0,
            layer_count: REMAINING_ARRAY_LAYERS,
            src_stage: src.0,
            src_access: src.1,
            dst_stage: dst.0,
            dst_access: dst.1,
            old_layout: src.2,
            new_layout: dst.2,
        }
    }
}

/// Global memory barrier (e.g. transient heap aliasing handoff or compute-to-compute barrier).
#[derive(Clone, Copy, Debug)]
pub struct MemoryBarrierDesc {
    pub src_stage: StageFlags,
    pub src_access: AccessFlags,
    pub dst_stage: StageFlags,
    pub dst_access: AccessFlags,
}

#[derive(Clone, Copy, Debug)]
pub struct BufferBarrierDesc {
    pub buffer: BufferHandle,
    pub offset: u64,
    pub size: u64,
    pub src_stage: StageFlags,
    pub src_access: AccessFlags,
    pub dst_stage: StageFlags,
    pub dst_access: AccessFlags,
}

#[derive(Clone, Debug, Default)]
pub struct BarrierPlan {
    pub memory_barriers: Vec<MemoryBarrierDesc>,
    pub image_barriers: Vec<ImageBarrierDesc>,
    pub buffer_barriers: Vec<BufferBarrierDesc>,
}

impl BarrierPlan {
    pub fn is_empty(&self) -> bool {
        self.memory_barriers.is_empty()
            && self.image_barriers.is_empty()
            && self.buffer_barriers.is_empty()
    }
}

/// Target hardware execution queue for an RDG-scheduled submission batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RhiQueueKind {
    Graphics,
    AsyncCompute,
    Transfer,
}

#[derive(Clone, Copy, Debug)]
pub struct DynamicAttachmentDesc {
    pub view: ImageViewHandle,
    pub layout: ImageLayout,
    pub load_op: LoadOp,
    pub store_op: StoreOp,
    pub clear_value: ClearValue,
}

#[derive(Clone, Debug)]
pub struct DynamicRenderingPassDesc {
    pub render_area: Rect2D,
    pub color_attachments: Vec<DynamicAttachmentDesc>,
    pub depth_attachment: Option<DynamicAttachmentDesc>,
}

#[derive(Clone, Copy, Debug)]
pub struct StagingCopyCmd {
    pub src_buffer: BufferHandle,
    pub src_offset: u64,
    pub dst_buffer: BufferHandle,
    pub dst_offset: u64,
    pub size: u64,
}

/// One mip/sub-rect DMA copy region inside a `StagingImageCopyCmd`.
#[derive(Clone, Copy, Debug)]
pub struct StagingImageRegion {
    pub buffer_offset: u64,
    pub mip_level: u32,
    pub dst_offset: [i32; 3],
    pub extent: Extent3D,
}

/// Non-blocking Dedicated Transfer Queue buffer-to-image DMA copy command.
#[derive(Clone, Debug)]
pub struct StagingImageCopyCmd {
    pub src_buffer: BufferHandle,
    pub dst_image: ImageHandle,
    pub mip_levels: u32,
    /// `Undefined` for fresh textures, `ShaderReadOnlyOptimal` for persistent atlas patches.
    pub old_layout: ImageLayout,
    pub regions: Vec<StagingImageRegion>,
}

/// A provider records compute work on the RHI thread. Implementations may
/// change bind state, but must restore the declared layouts and cannot submit.
pub trait ExternalKernel: Send + Sync {
    /// # Safety
    /// The graph must keep every declared resource alive in its stated
    /// layout. The command buffer must be a recording graphics primary.
    unsafe fn record(&self, cmd: CommandBufferHandle) -> Result<()>;
}

/// A failed evaluation must still produce a valid image for later passes.
pub struct ExternalDispatch {
    pub kernel: Box<dyn ExternalKernel>,
    pub fallback_pipeline: PipelineHandle,
    pub fallback_push: PushConstants,
    pub groups: [u32; 3],
}

/// Backend-opaque acceleration structure build payload executed on the RHI thread.
/// Decouples RDG graph lowering from concrete Vulkan/DX12 acceleration structures.
pub trait AccelerationKernel: Send + Sync {
    fn as_any(&self) -> &dyn Any;
}

/// Logical resource usage site reported to the backend resource-lifetime auditor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceSiteDesc {
    pub system: &'static str,
    pub pass: &'static str,
    pub queue: &'static str,
}

impl ResourceSiteDesc {
    #[inline]
    pub const fn new(system: &'static str, pass: &'static str, queue: &'static str) -> Self {
        Self {
            system,
            pass,
            queue,
        }
    }
}

/// Backend-agnostic resource lifetime validation hook owned by a compiled `RhiFramePacket`.
/// Keeps `engine-render-core::rdg` free of concrete Vulkan validation types.
pub trait ResourceAuditFrame: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn import_image(
        &mut self,
        image: ImageHandle,
        view: ImageViewHandle,
        alias: Option<(u32, Range<u64>)>,
    );
    fn image_slot(&mut self, image: ImageHandle, binding: u32, slot: u32);
    fn import_buffer(&mut self, buffer: BufferHandle, alias: Option<(u32, Range<u64>)>);
    fn record_rejection(&self, error: &anyhow::Error);
    fn audit_image(
        &mut self,
        image: ImageHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()>;
    fn audit_buffer(
        &mut self,
        buffer: BufferHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()>;
    fn audit_sampled_slot(&mut self, slot: u32, site: ResourceSiteDesc) -> Result<()>;
    /// Validate a compiled pass prior to execution or parallel secondary-command folding.
    fn audit_pass(&mut self, queue: RhiQueueKind, pass: &CompiledPassSubmit) -> Result<()> {
        let _ = (queue, pass);
        Ok(())
    }
    fn before_execute(&self, signal: u64) -> Result<()>;
}

/// Compiled backend-agnostic GPU command emitted by the RDG lowering compiler.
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
        build: Box<dyn AccelerationKernel>,
    },
    /// Dynamic Rendering pass whose draws were recorded in parallel by Task Workers
    /// into Secondary Command Buffers and stitched via `vkCmdExecuteCommands`.
    GraphicsSecondary {
        /// Preserves all logical names when RDG folds compatible draws into one rendering scope.
        name: Cow<'static, str>,
        barriers: BarrierPlan,
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<CommandBufferHandle>,
    },
    /// Contiguous compute/transfer pass slice recorded concurrently on worker threads into
    /// Secondary Command Buffers (outside any RenderPass) and stitched via `vkCmdExecuteCommands`.
    ParallelSecondary {
        name: Cow<'static, str>,
        barriers: BarrierPlan,
        barriers_input: u32,
        barriers_submitted: u32,
        bind_calls_saved: u32,
        secondary_cmds: Vec<CommandBufferHandle>,
    },
    /// Compute pass executed directly on Primary Command Buffer (Bindless + inline Push Constants).
    ComputeDispatch {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: PipelineHandle,
        push_constants: PushConstants,
        groups: [u32; 3],
    },
    /// GPU-driven indirect compute pass (`vkCmdDispatchIndirect`) for level-by-level BVH & Cluster DAG culling.
    ComputeDispatchIndirect {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: PipelineHandle,
        push_constants: PushConstants,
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
    /// Standalone transition / synchronization barrier (e.g. cross-queue epilogue or swapchain present).
    BarrierOnly {
        name: &'static str,
        barriers: BarrierPlan,
    },
    /// Debug/transient color image clear (used by `ClobberResources` NaN poisoning).
    ClearColorImage {
        name: &'static str,
        barriers: BarrierPlan,
        image: ImageHandle,
        layout: ImageLayout,
        color: [f32; 4],
        base_mip: u32,
        mip_count: u32,
        base_layer: u32,
        layer_count: u32,
    },
    /// GPU-side fast buffer fill (`vkCmdFillBuffer`) for zeroing or poisoning buffer ranges.
    FillBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        buffer: BufferHandle,
        offset: DeviceSize,
        size: DeviceSize,
        value: u32,
    },
    /// GPU-side buffer-to-buffer DMA copy (`vkCmdCopyBuffer`) with explicit byte-range offsets.
    CopyBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src: BufferHandle,
        src_offset: DeviceSize,
        dst: BufferHandle,
        dst_offset: DeviceSize,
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

/// One GPU hardware queue submission batch produced by the RDG multi-queue scheduler.
pub struct RhiSubmitBatch {
    pub queue: RhiQueueKind,
    pub passes: Vec<CompiledPassSubmit>,
    /// `(batch_index, wait_stage)` on any prior batch that this batch must wait for.
    pub wait_batches: Vec<(usize, StageFlags)>,
    /// True when a later batch depends on this batch's timeline signal.
    pub needs_signal: bool,
    /// Number of GPU-only split barrier events (`0..MAX_SPLIT_BARRIER_EVENTS`) used in this batch.
    pub used_split_events: u32,
}

/// Complete backend-agnostic frame execution packet sent from Render Thread to RHI Thread.
pub struct RhiFramePacket {
    pub resources: Option<Box<dyn ResourceAuditFrame>>,
    pub frame_index: u64,
    pub transfer_copies: Vec<StagingCopyCmd>,
    pub image_copies: Vec<StagingImageCopyCmd>,
    /// Multi-queue RDG submission batches (`Graphics` || `AsyncCompute` || `Transfer`).
    pub batches: Vec<RhiSubmitBatch>,
    /// Optional LDR image (`TransferSrcOptimal`) to blit into the active Swapchain and present.
    pub present_blit_src: Option<(ImageHandle, Extent2D)>,
}

impl RhiQueueKind {
    const fn index(self) -> usize {
        match self {
            Self::Graphics => 0,
            Self::AsyncCompute => 1,
            Self::Transfer => 2,
        }
    }
}

impl RhiSubmitBatch {
    fn validate_passes(&self, i: usize) -> Result<()> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Event {
            Unset,
            Set,
            Waited,
        }
        let used_events = self.used_split_events as usize;
        ensure!(
            used_events <= self.passes.len() && used_events <= MAX_SPLIT_BARRIER_EVENTS,
            "invalid event count {} in batch {i} (passes={}, max={MAX_SPLIT_BARRIER_EVENTS})",
            self.used_split_events,
            self.passes.len()
        );
        let mut slots = [Event::Unset; MAX_SPLIT_BARRIER_EVENTS];
        let slots = &mut slots[..used_events];
        for pass in &self.passes {
            match pass {
                CompiledPassSubmit::External {
                    name,
                    images,
                    dispatch,
                    ..
                } => {
                    ensure!(
                        self.queue == RhiQueueKind::Graphics,
                        "{name} needs a graphics primary command buffer"
                    );
                    ensure!(
                        images.iter().any(|(_, _, write)| *write)
                            && !dispatch.fallback_pipeline.is_null()
                            && !dispatch.groups.contains(&0),
                        "{name} needs a declared output and a valid fallback dispatch"
                    );
                }
                CompiledPassSubmit::SetSplitEvent { event_idx, .. }
                | CompiledPassSubmit::WaitSplitEvent { event_idx, .. } => {
                    let slot = slots
                        .get_mut(*event_idx as usize)
                        .ok_or_else(|| anyhow!("invalid event {event_idx} in batch {i}"))?;
                    if matches!(pass, CompiledPassSubmit::SetSplitEvent { .. }) {
                        ensure!(
                            *slot == Event::Unset,
                            "event {event_idx} set twice in batch {i}"
                        );
                        *slot = Event::Set;
                    } else {
                        ensure!(
                            *slot != Event::Unset,
                            "wait before set on event {event_idx} in batch {i}"
                        );
                        *slot = Event::Waited;
                    }
                }
                _ => {}
            }
        }
        if let Some(index) = slots.iter().position(|state| *state != Event::Waited) {
            bail!("unpaired event {index} in batch {i}");
        }
        Ok(())
    }
}

impl RhiFramePacket {
    // Check command shape even when the optional device resource audit is disabled.
    // Backing sizes, compressed block footprints and lifetimes need the device ledger.
    fn validate_uploads(&self) -> Result<()> {
        for (index, copy) in self.transfer_copies.iter().enumerate() {
            ensure!(
                !copy.src_buffer.is_null()
                    && !copy.dst_buffer.is_null()
                    && (1..WHOLE_SIZE).contains(&copy.size)
                    && copy.src_offset.checked_add(copy.size).is_some()
                    && copy.dst_offset.checked_add(copy.size).is_some(),
                "frame {} invalid buffer upload {index}: {copy:?}",
                self.frame_index
            );
        }
        for (index, copy) in self.image_copies.iter().enumerate() {
            ensure!(
                !copy.src_buffer.is_null()
                    && !copy.dst_image.is_null()
                    && matches!(
                        copy.old_layout,
                        ImageLayout::Undefined | ImageLayout::ShaderReadOnlyOptimal
                    )
                    && !copy.regions.is_empty(),
                "frame {} invalid image upload {index} for {:?} in {:?} ({} regions)",
                self.frame_index,
                copy.dst_image,
                copy.old_layout,
                copy.regions.len()
            );
            for (region_index, region) in copy.regions.iter().enumerate() {
                let extent = region.extent;
                ensure!(
                    region.mip_level < copy.mip_levels
                        && ![extent.width, extent.height, extent.depth].contains(&0)
                        && region.dst_offset.iter().all(|&offset| offset >= 0),
                    "frame {} invalid image upload {index} region {region_index} for {} mips: {region:?}",
                    self.frame_index,
                    copy.mip_levels
                );
            }
        }
        Ok(())
    }

    /// Validate submission invariants before reserving timeline values. Ensures the final graphics
    /// signal transitively covers ALL outstanding AsyncCompute and Transfer batches.
    pub fn prepare_submission(&mut self) -> Result<()> {
        self.validate_uploads()?;
        for (i, batch) in self.batches.iter().enumerate() {
            for &(source, stage) in &batch.wait_batches {
                ensure!(
                    source < i && self.batches[source].needs_signal && !stage.is_empty(),
                    "batch {i} waits on invalid producer {source} or stage {stage:?}"
                );
            }
            batch.validate_passes(i)?;
        }
        if self
            .batches
            .last()
            .is_none_or(|b| b.queue != RhiQueueKind::Graphics)
        {
            self.batches.push(RhiSubmitBatch {
                queue: RhiQueueKind::Graphics,
                passes: Vec::new(),
                wait_batches: Vec::new(),
                needs_signal: false,
                used_split_events: 0,
            });
        }
        self.join_queue_tails();
        Ok(())
    }

    fn join_queue_tails(&mut self) {
        // Queue FIFO covers a prefix of each queue. Scan back from the final graphics batch:
        // every uncovered tail must be joined now, since all remaining waits point backward.
        let last = self.batches.len() - 1;
        let mut covered = [0; 3];
        covered[RhiQueueKind::Graphics.index()] = self.batches.len();
        for i in (0..=last).rev() {
            let queue = self.batches[i].queue.index();
            if i >= covered[queue] {
                self.batches[i].needs_signal = true;
                self.batches[last]
                    .wait_batches
                    .push((i, StageFlags::ALL_COMMANDS));
                covered[queue] = i + 1;
            }
            for &(source, _) in &self.batches[i].wait_batches {
                let q = self.batches[source].queue.index();
                covered[q] = covered[q].max(source + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests;
