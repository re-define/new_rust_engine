//! RDG command descriptors, internal resource tracking records, and compiled frame reports.

use crate::capture::RenderGraphCapture;
use crate::transient::{RdgGanttBar, TransientInterval};
use crate::types::{
    RdgAliasRegion, RdgBufferId, RdgBufferRange, RdgImageAccess, RdgImageId, RdgQueue,
    RenderImageResource, ranges_overlap,
};
use engine_rhi::{
    AccelerationKernel, AccessFlags, BufferHandle, CommandBufferHandle, DeviceSize,
    DynamicRenderingPassDesc, ImageLayout, PipelineHandle, PushConstants, RhiQueueKind, StageFlags,
    WHOLE_SIZE,
};
use std::collections::HashMap;
use std::sync::Arc;
#[derive(Clone, Copy, Debug)]
pub enum DispatchSize {
    Groups([u32; 3]),
    Indirect {
        args_buffer: RdgBufferId,
        args_offset: DeviceSize,
    },
}

impl DispatchSize {
    /// Work queue with indirect dispatch command at byte zero.
    pub const fn indirect(args_buffer: RdgBufferId) -> Self {
        Self::Indirect {
            args_buffer,
            args_offset: 0,
        }
    }

    pub fn command(
        self,
        pipeline: PipelineHandle,
        push: &impl bytemuck::Pod,
        reads_tlas: bool,
    ) -> GpuCommand {
        GpuCommand::Dispatch {
            pipeline,
            push_constants: PushConstants::from_pod(push),
            size: self,
            reads_tlas,
        }
    }
}

impl GpuCommand {
    pub fn compute(pipeline: PipelineHandle, push: &impl bytemuck::Pod, groups: [u32; 3]) -> Self {
        DispatchSize::Groups(groups).command(pipeline, push, false)
    }

    pub fn acceleration(build: impl AccelerationKernel + 'static) -> Self {
        Self::Acceleration(Box::new(build))
    }
}

pub enum GpuCommand {
    /// Opaque vendor work, always on a graphics primary. Inputs and outputs
    /// participate in normal scheduling, layout transitions, and validation.
    External(engine_rhi::ExternalDispatch),
    Acceleration(Box<dyn AccelerationKernel>),
    GraphicsSecondary {
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<CommandBufferHandle>,
    },
    Dispatch {
        pipeline: PipelineHandle,
        push_constants: PushConstants,
        size: DispatchSize,
        /// Inline queries depend on the TLAS build; runs on AsyncCompute when supported.
        reads_tlas: bool,
    },
    CopyImageToBuffer {
        src_image: RdgImageId,
        dst_buffer: RdgBufferId,
    },
    FillBuffer {
        buffer: RdgBufferId,
        offset: DeviceSize,
        size: DeviceSize,
        value: u32,
    },
    CopyBuffer {
        src: RdgBufferId,
        src_offset: DeviceSize,
        dst: RdgBufferId,
        dst_offset: DeviceSize,
        size: DeviceSize,
    },
}

pub(crate) struct GpuSystem {
    pub(crate) group: &'static str,
    pub(crate) name: &'static str,
    pub(crate) image_accesses: std::ops::Range<u32>,
    pub(crate) buffer_accesses: std::ops::Range<u32>,
    pub(crate) kind: GpuCommand,
    pub(crate) queue: RdgQueue,
    pub(crate) pinned: bool,
}

impl GpuSystem {
    #[inline]
    pub(crate) fn image_slice<'a>(&self, arena: &'a [RdgImageAccess]) -> &'a [RdgImageAccess] {
        &arena[self.image_accesses.start as usize..self.image_accesses.end as usize]
    }

    #[inline]
    pub(crate) fn buffer_slice<'a>(&self, arena: &'a [RdgBufferRange]) -> &'a [RdgBufferRange] {
        &arena[self.buffer_accesses.start as usize..self.buffer_accesses.end as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SubresourceTrack {
    pub(crate) layout: ImageLayout,
    pub(crate) stage: StageFlags,
    pub(crate) access: AccessFlags,
    pub(crate) visible_stages: StageFlags,
    pub(crate) visible_accesses: AccessFlags,
    pub(crate) ever_written: bool,
    pub(crate) last_was_write: bool,
    pub(crate) last_was_overlap: bool,
    pub(crate) last_pass_in_batch: Option<usize>,
    pub(crate) last_batch_idx: Option<usize>,
    pub(crate) last_queue: RhiQueueKind,
}

impl SubresourceTrack {
    #[inline]
    pub(crate) const fn new(layout: ImageLayout) -> Self {
        Self {
            layout,
            stage: StageFlags::TOP_OF_PIPE,
            access: AccessFlags::NONE,
            visible_stages: StageFlags::NONE,
            visible_accesses: AccessFlags::NONE,
            ever_written: false,
            last_was_write: false,
            last_was_overlap: false,
            last_pass_in_batch: None,
            last_batch_idx: None,
            last_queue: RhiQueueKind::Graphics,
        }
    }
}

pub(crate) struct ImageStateTrack {
    pub(crate) res: RenderImageResource,
    /// Slice into `GpuSystemGraph::image_subresources`, indexed as `start + layer * mips + mip`.
    pub(crate) subresources: std::ops::Range<u32>,
    pub(crate) alias: Option<RdgAliasRegion>,
    pub(crate) label: Option<&'static str>,
}

impl ImageStateTrack {
    #[inline]
    pub(crate) fn mip_count(&self) -> usize {
        self.res.mip_levels.max(1) as usize
    }

    #[inline]
    pub(crate) fn layer_count(&self) -> usize {
        self.res.array_layers.max(1) as usize
    }

    #[inline]
    pub(crate) fn sub_index(&self, layer: u32, mip: u32) -> usize {
        self.subresources.start as usize + (layer as usize) * self.mip_count() + (mip as usize)
    }

    #[inline]
    pub(crate) fn sub_range(&self) -> std::ops::Range<usize> {
        self.subresources.start as usize..self.subresources.end as usize
    }

    /// Culling, hazard analysis and lowering must use the same registered arena offsets.
    pub(crate) fn access_slots(&self, access: RdgImageAccess) -> impl Iterator<Item = usize> + '_ {
        let (mb, me) = access.resolved_mip_range(self.res.mip_levels);
        let (lb, le) = access.resolved_layer_range(self.res.array_layers);
        (lb..le).flat_map(move |layer| self.sub_index(layer, mb)..self.sub_index(layer, me))
    }

    #[inline]
    pub(crate) fn sub_slice<'a>(&self, arena: &'a [SubresourceTrack]) -> &'a [SubresourceTrack] {
        &arena[self.sub_range()]
    }

    #[inline]
    pub(crate) fn sub_slice_mut<'a>(
        &self,
        arena: &'a mut [SubresourceTrack],
    ) -> &'a mut [SubresourceTrack] {
        &mut arena[self.sub_range()]
    }

    #[inline]
    pub(crate) fn is_uniform(&self, arena: &[SubresourceTrack]) -> bool {
        let subs = self.sub_slice(arena);
        subs[1..].iter().all(|s| *s == subs[0])
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BufferSubrangeTrack {
    pub(crate) offset: DeviceSize,
    pub(crate) size: DeviceSize,
    pub(crate) stage: StageFlags,
    pub(crate) access: AccessFlags,
    pub(crate) visible_stages: StageFlags,
    pub(crate) visible_accesses: AccessFlags,
    pub(crate) ever_written: bool,
    pub(crate) last_was_write: bool,
    pub(crate) last_was_atomic_overlap: bool,
    pub(crate) accessed: bool,
    pub(crate) last_queue: RhiQueueKind,
}

impl BufferSubrangeTrack {
    #[inline]
    pub(crate) const fn whole_default() -> Self {
        Self {
            offset: 0,
            size: WHOLE_SIZE,
            stage: StageFlags::TOP_OF_PIPE,
            access: AccessFlags::NONE,
            visible_stages: StageFlags::NONE,
            visible_accesses: AccessFlags::NONE,
            ever_written: false,
            last_was_write: false,
            last_was_atomic_overlap: false,
            accessed: false,
            last_queue: RhiQueueKind::Graphics,
        }
    }

    #[inline]
    pub(crate) const fn overlaps(self, range: RdgBufferRange) -> bool {
        ranges_overlap(self.offset, self.size, range.offset, range.size)
    }
}

pub(crate) struct BufferStateTrack {
    pub(crate) handle: BufferHandle,
    pub(crate) alias: Option<RdgAliasRegion>,
    pub(crate) label: Option<&'static str>,
    /// Whole-buffer state (fast path when no partial subranges are used).
    pub(crate) whole: BufferSubrangeTrack,
    /// Disjoint subrange states populated on demand when partial byte ranges are declared.
    pub(crate) subranges: Vec<BufferSubrangeTrack>,
}

/// Exact Pass-level resource lifetimes observed after compiling a frame's RDG.
/// Fed back into `TransientTargetPool` and `TransientBufferPool` for Pass-granularity aliasing!
#[derive(Clone, Debug, Default)]
pub struct ObservedPassLifetimes {
    pub image_intervals: HashMap<&'static str, TransientInterval>,
    pub buffer_intervals: HashMap<&'static str, TransientInterval>,
}

#[derive(Clone, Debug, Default)]
pub struct RdgCompileReport {
    pub graph: Option<Arc<RenderGraphCapture>>,
    pub total_declared_passes: usize,
    pub executed_passes: usize,
    pub culled_dead_passes: usize,
    pub generated_barriers: usize,
    pub generated_image_barriers: usize,
    pub generated_buffer_barriers: usize,
    pub generated_aliasing_barriers: usize,
    pub merged_read_barriers_saved: usize,
    pub split_barrier_events: usize,
    pub merged_render_passes: usize,
    pub merged_render_passes_hoisted: usize,
    pub async_compute_passes: usize,
    pub transfer_passes: usize,
    pub cross_queue_forks: usize,
    pub cross_queue_joins: usize,
    pub submit_batches: usize,
    pub parallel_recorded_passes: usize,
    pub parallel_secondary_cmds: usize,
    pub clobber_passes_injected: usize,
    pub transient_heap_saved_bytes: u64,
    pub transient_image_physical_bytes: u64,
    pub transient_image_saved_bytes: u64,
    pub transient_buffer_physical_bytes: u64,
    pub transient_buffer_saved_bytes: u64,
    pub placed_cache_hits: u32,
    pub placed_cache_misses: u32,
    pub gantt: Vec<RdgGanttBar>,
    pub observed_lifetimes: ObservedPassLifetimes,
}
