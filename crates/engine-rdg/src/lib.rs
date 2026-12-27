//! Backend-agnostic Render Dependency Graph (RDG) compiler.
//!
//! Systems declare per-subresource image accesses `(mip, array_layer, aspect)` and
//! byte-range buffer accesses `(offset, size)`. The compiled plan owns dead-pass culling
//! (including overwrite truncation & deferred Execute callbacks), multi-wave monotonic
//! Fork/Join scheduling across `Graphics` / `AsyncCompute` / `Transfer`, transient
//! image & buffer aliasing barriers, RenderPass merging with Prologue barrier hoisting,
//! and optional `ClobberResources` debug poisoning — with zero dependency on `engine-rhi-vulkan`.

mod batches;
mod capture;
mod lower;
mod plan;
pub mod transient;
mod validation;

pub use capture::{QueueBatch, RenderGraphCapture};
use engine_core::system_graph::GraphSnapshot;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferBarrierDesc, BufferHandle, CompiledPassSubmit, DeviceSize,
    ImageAspect, ImageBarrierDesc, ImageHandle, ImageLayout, LoadOp, MAX_SPLIT_BARRIER_EVENTS,
    MemoryBarrierDesc, REMAINING_ARRAY_LAYERS, REMAINING_MIP_LEVELS, ResourceAuditFrame,
    ResourceSiteDesc, RhiFramePacket, RhiQueueKind, RhiSubmitBatch, StageFlags, StagingCopyCmd,
    WHOLE_SIZE,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
pub use transient::{RdgGanttBar, TransientInterval};

mod command;
mod types;
pub use command::{DispatchSize, GpuCommand, ObservedPassLifetimes, RdgCompileReport};
pub use types::{RdgAliasRegion, RdgBufferId, RdgBufferRange, RdgBufferUsage, RdgDebugConfig, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage, RenderImageResource};
use command::{BufferStateTrack, BufferSubrangeTrack, GpuSystem, ImageStateTrack, SubresourceTrack};


pub struct GpuSystemGraph {
    resources: Option<Box<dyn ResourceAuditFrame>>,
    group: &'static str,
    group_ordinals: HashMap<&'static str, usize>,
    capture: Option<capture::Capture>,
    images: Vec<ImageStateTrack>,
    image_lookup: HashMap<ImageHandle, RdgImageId>,
    /// Linear subresource-state arena shared by all registered images (zero per-image Vec allocs).
    image_subresources: Vec<SubresourceTrack>,
    buffers: Vec<BufferStateTrack>,
    buffer_lookup: HashMap<BufferHandle, RdgBufferId>,
    passes: Vec<GpuSystem>,
    /// Linear per-pass image access arena (zero per-pass Vec allocs).
    pass_images: Vec<RdgImageAccess>,
    /// Linear per-pass buffer access arena (zero per-pass Vec allocs).
    pass_buffers: Vec<RdgBufferRange>,
    external_outputs: HashSet<RdgImageId>,
    external_final_usages: Vec<(RdgImageId, RdgUsage)>,
    external_buffer_outputs: HashSet<RdgBufferId>,
    debug: RdgDebugConfig,
    transient_image_physical_bytes: u64,
    transient_image_saved_bytes: u64,
    transient_buffer_physical_bytes: u64,
    transient_buffer_saved_bytes: u64,
    placed_cache_hits: u32,
    placed_cache_misses: u32,
    gantt_bars: Vec<RdgGanttBar>,
}

impl Default for GpuSystemGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSystemGraph {
    pub fn new() -> Self {
        Self {
            resources: None,
            group: "Unassigned",
            group_ordinals: HashMap::new(),
            capture: None,
            images: Vec::new(),
            image_lookup: HashMap::new(),
            image_subresources: Vec::new(),
            buffers: Vec::new(),
            buffer_lookup: HashMap::new(),
            passes: Vec::new(),
            pass_images: Vec::new(),
            pass_buffers: Vec::new(),
            external_outputs: HashSet::new(),
            external_final_usages: Vec::new(),
            external_buffer_outputs: HashSet::new(),
            debug: RdgDebugConfig {
                enable_async_compute: false,
                ..RdgDebugConfig::default()
            },
            transient_image_physical_bytes: 0,
            transient_image_saved_bytes: 0,
            transient_buffer_physical_bytes: 0,
            transient_buffer_saved_bytes: 0,
            placed_cache_hits: 0,
            placed_cache_misses: 0,
            gantt_bars: Vec::new(),
        }
    }

    /// Clear all per-frame passes, resources, and linear arenas while retaining backing heap
    /// capacities so the render thread reuses a single `GpuSystemGraph` across frames with
    /// zero per-pass/per-image heap allocations.
    pub fn reset(&mut self) {
        self.resources = None;
        self.group = "Unassigned";
        self.group_ordinals.clear();
        self.capture = None;
        self.images.clear();
        self.image_lookup.clear();
        self.image_subresources.clear();
        self.buffers.clear();
        self.buffer_lookup.clear();
        self.passes.clear();
        self.pass_images.clear();
        self.pass_buffers.clear();
        self.external_outputs.clear();
        self.external_final_usages.clear();
        self.external_buffer_outputs.clear();
        self.transient_image_physical_bytes = 0;
        self.transient_image_saved_bytes = 0;
        self.transient_buffer_physical_bytes = 0;
        self.transient_buffer_saved_bytes = 0;
        self.placed_cache_hits = 0;
        self.placed_cache_misses = 0;
        self.gantt_bars.clear();
    }

    /// Record the owner of the following commands without allocating per-system strings.
    pub fn set_group(&mut self, name: &'static str) {
        self.group = name;
    }

    /// Supply the stable logical system order from `RenderSystemGraph::plan` so observed
    /// transient resource lifetimes stay invariant to variable-length prefix passes (e.g. RayScene).
    pub fn set_group_order(&mut self, order: impl IntoIterator<Item = &'static str>) {
        self.group_ordinals.clear();
        for (idx, name) in order.into_iter().enumerate() {
            self.group_ordinals.insert(name, idx);
        }
    }

    pub fn capture(&mut self, graph: GraphSnapshot) {
        self.capture = Some(capture::Capture::new(graph));
    }

    pub fn set_debug_config(&mut self, debug: RdgDebugConfig) {
        self.debug = debug;
    }

    pub fn set_async_compute_enabled(&mut self, enabled: bool) {
        self.debug.enable_async_compute = enabled;
    }

    pub fn set_split_barriers_enabled(&mut self, enabled: bool) {
        self.debug.enable_split_barriers = enabled;
    }

    pub fn set_clobber_resources(&mut self, enabled: bool) {
        self.debug.clobber_resources = enabled;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_transient_telemetry(
        &mut self,
        img_physical: u64,
        img_saved: u64,
        buf_physical: u64,
        buf_saved: u64,
        cache_hits: u32,
        cache_misses: u32,
        gantt: Vec<RdgGanttBar>,
    ) {
        self.transient_image_physical_bytes = img_physical;
        self.transient_image_saved_bytes = img_saved;
        self.transient_buffer_physical_bytes = buf_physical;
        self.transient_buffer_saved_bytes = buf_saved;
        self.placed_cache_hits = cache_hits;
        self.placed_cache_misses = cache_misses;
        self.gantt_bars = gantt;
    }

    pub fn register_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register (or look up existing) persistent `ImageHandle` as a deduplicated RDG resource
    /// so multiple passes (e.g. RVT tile baking + vertex/fragment sampling) share one `RdgImageId`
    /// and automatic Sync2 layout/memory barriers.
    pub fn track_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        if let Some(&id) = self.image_lookup.get(&res.image) {
            return id;
        }
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register a transient image backed by a shared `TransientMemoryHeap`.
    /// The RDG compiler validates zero byte-range lifetime overlap and inserts exact aliasing barriers.
    pub fn register_aliased_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
        alias: RdgAliasRegion,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, Some(alias))
    }

    fn register_image_with_alias(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
        alias: Option<RdgAliasRegion>,
    ) -> RdgImageId {
        if let Some(frame) = &mut self.resources {
            frame.import_image(
                res.image,
                res.view,
                alias.map(|a| (a.heap_id, a.byte_start..a.byte_end)),
            );
            frame.image_slot(res.image, 0, res.sampled_slot);
            frame.image_slot(res.image, 1, res.storage_slot);
        }
        let id = RdgImageId(self.images.len() as u32);
        let mips = res.mip_levels.max(1) as usize;
        let layers = res.array_layers.max(1) as usize;
        let init_sub = SubresourceTrack {
            layout: initial_layout,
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
        };
        let sub_start = self.image_subresources.len() as u32;
        self.image_subresources
            .resize(self.image_subresources.len() + mips * layers, init_sub);
        let sub_end = self.image_subresources.len() as u32;
        self.images.push(ImageStateTrack {
            res: RenderImageResource {
                mip_levels: res.mip_levels.max(1),
                array_layers: res.array_layers.max(1),
                ..res
            },
            subresources: sub_start..sub_end,
            alias,
            label: None,
        });
        self.image_lookup.insert(res.image, id);
        id
    }

    fn default_buffer_subrange() -> BufferSubrangeTrack {
        BufferSubrangeTrack {
            offset: 0,
            size: WHOLE_SIZE,
            stage: StageFlags::TOP_OF_PIPE,
            access: AccessFlags::NONE,
            visible_stages: StageFlags::NONE,
            visible_accesses: AccessFlags::NONE,
            ever_written: false,
            last_was_write: false,
            last_was_atomic_overlap: false,
            last_pass_in_batch: None,
            last_batch_idx: None,
            last_queue: RhiQueueKind::Graphics,
        }
    }

    /// Register (or look up existing) `BufferHandle` as a first-class RDG resource for automatic
    /// buffer barriers, Dead-Pass Culling, and multi-queue dependency tracking.
    pub fn track_buffer(&mut self, handle: BufferHandle) -> RdgBufferId {
        self.track_buffer_with_alias(handle, None, None)
    }

    /// Register a transient buffer backed by a shared linear `TransientMemoryHeap`.
    /// Validates zero lifetime overlap and inserts exact aliasing barriers on physical handoff.
    pub fn register_aliased_buffer(
        &mut self,
        handle: BufferHandle,
        alias: RdgAliasRegion,
        label: &'static str,
    ) -> RdgBufferId {
        self.track_buffer_with_alias(handle, Some(alias), Some(label))
    }

    fn track_buffer_with_alias(
        &mut self,
        handle: BufferHandle,
        alias: Option<RdgAliasRegion>,
        label: Option<&'static str>,
    ) -> RdgBufferId {
        if let Some(&id) = self.buffer_lookup.get(&handle) {
            let b = &mut self.buffers[id.0 as usize];
            if b.alias.is_none() && alias.is_some() {
                b.alias = alias;
            }
            if b.label.is_none() && label.is_some() {
                b.label = label;
            }
            return id;
        }
        if let Some(frame) = &mut self.resources {
            frame.import_buffer(handle, alias.map(|a| (a.heap_id, a.byte_start..a.byte_end)));
        }
        let id = RdgBufferId(self.buffers.len() as u32);
        self.buffers.push(BufferStateTrack {
            handle,
            alias,
            label,
            whole: Self::default_buffer_subrange(),
            subranges: Vec::new(),
        });
        self.buffer_lookup.insert(handle, id);
        if let Some(lbl) = label {
            self.name_buffer(handle, lbl);
        }
        id
    }

    /// Import a persistent buffer whose last use was compute on Graphics.
    /// The next frame can start before the previous GPU dispatch has retired.
    pub fn import_graphics_compute(&mut self, handle: BufferHandle, indirect: bool) -> RdgBufferId {
        let id = self.track_buffer(handle);
        let b = &mut self.buffers[id.0 as usize].whole;
        b.stage = StageFlags::COMPUTE_SHADER;
        b.access = AccessFlags::SHADER_STORAGE_WRITE;
        if indirect {
            b.stage |= StageFlags::DRAW_INDIRECT;
            b.access |= AccessFlags::INDIRECT_COMMAND_READ;
        }
        b.ever_written = true;
        b.last_was_write = true;
        id
    }

    pub fn image_info(&self, id: RdgImageId) -> RenderImageResource {
        self.images[id.0 as usize].res
    }

    /// A declared logical output can disappear when its last writer is disabled
    /// or replaced. Never present an imported image left over from another frame.
    pub fn writes_image(&self, id: RdgImageId) -> bool {
        self.passes.iter().rev().any(|system| {
            system
                .image_slice(&self.pass_images)
                .iter()
                .any(|a| a.id == id && a.usage.is_write())
        })
    }

    pub fn mark_external_output(&mut self, id: RdgImageId) {
        self.external_outputs.insert(id);
    }

    /// Mark an external image output AND declare its required final layout/usage at frame end.
    pub fn mark_external_output_with_usage(&mut self, id: RdgImageId, final_usage: RdgUsage) {
        self.external_outputs.insert(id);
        if let Some(entry) = self
            .external_final_usages
            .iter_mut()
            .find(|(existing, _)| *existing == id)
        {
            entry.1 = final_usage;
        } else {
            self.external_final_usages.push((id, final_usage));
        }
    }

    /// Mark a GPU buffer as a graph output so Dead-Pass Culling preserves its producer chain.
    pub fn mark_external_buffer_output(&mut self, id: RdgBufferId) {
        self.external_buffer_outputs.insert(id);
    }

    /// Graphics-queue systems with whole-image accesses.
    pub fn add_image_system(
        &mut self,
        name: &'static str,
        accesses: Vec<(RdgImageId, RdgUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        self.add_system(
            name,
            RdgQueue::Graphics,
            accesses.into_iter().map(RdgImageAccess::from).collect(),
            Vec::new(),
            kind,
            pinned,
        );
    }

    /// Transfer systems infer all accesses from the typed operands.
    pub fn fill_buffer(&mut self, name: &'static str, buffer: RdgBufferId, value: u32) {
        self.fill_buffer_range(name, RdgQueue::Graphics, buffer, 0, WHOLE_SIZE, value);
    }

    pub fn fill_buffer_on_queue(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        buffer: RdgBufferId,
        value: u32,
    ) {
        self.fill_buffer_range(name, queue, buffer, 0, WHOLE_SIZE, value);
    }

    pub fn fill_buffer_range(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        buffer: RdgBufferId,
        offset: DeviceSize,
        size: DeviceSize,
        value: u32,
    ) {
        self.add_system_ranged(
            name,
            queue,
            Vec::new(),
            Vec::new(),
            GpuCommand::FillBuffer {
                buffer,
                offset,
                size,
                value,
            },
            false,
        );
    }

    pub fn copy_buffer(
        &mut self,
        name: &'static str,
        src: RdgBufferId,
        dst: RdgBufferId,
        size: u64,
    ) {
        self.copy_buffer_range(name, RdgQueue::Graphics, src, 0, dst, 0, size);
    }

    pub fn copy_buffer_on_queue(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        src: RdgBufferId,
        dst: RdgBufferId,
        size: u64,
    ) {
        self.copy_buffer_range(name, queue, src, 0, dst, 0, size);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_buffer_range(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        src: RdgBufferId,
        src_offset: DeviceSize,
        dst: RdgBufferId,
        dst_offset: DeviceSize,
        size: DeviceSize,
    ) {
        self.add_system_ranged(
            name,
            queue,
            Vec::new(),
            Vec::new(),
            GpuCommand::CopyBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            },
            false,
        );
    }

    pub fn copy_image_to_buffer(
        &mut self,
        name: &'static str,
        src_image: RdgImageId,
        dst_buffer: RdgBufferId,
    ) {
        self.add_image_system(
            name,
            vec![],
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            },
            false,
        );
    }

    /// Declare one schedulable GPU operation with whole-buffer accesses.
    pub fn add_system(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        let ranged = buffer_accesses
            .into_iter()
            .map(RdgBufferRange::from)
            .collect();
        self.add_system_ranged(name, queue, image_accesses, ranged, kind, pinned);
    }

    /// Declare one schedulable GPU operation with full subresource image accesses and
    /// byte-range buffer accesses.
    pub fn add_system_ranged(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<RdgBufferRange>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        use RdgBufferUsage::*;
        let img_start = self.pass_images.len() as u32;
        self.pass_images.extend(image_accesses);
        let buf_start = self.pass_buffers.len() as u32;
        self.pass_buffers.extend(buffer_accesses);
        match kind {
            GpuCommand::FillBuffer {
                buffer,
                offset,
                size,
                ..
            } => self.pass_buffers.push(
                RdgBufferRange::range(buffer, TransferDst, offset, size)
                    .with_overwrite(offset == 0 && size == WHOLE_SIZE),
            ),
            GpuCommand::CopyBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            } => {
                self.pass_buffers.extend([
                    RdgBufferRange::range(src, TransferSrc, src_offset, size),
                    RdgBufferRange::range(dst, TransferDst, dst_offset, size),
                ]);
            }
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            } => {
                self.pass_images
                    .push(RdgImageAccess::all(src_image, RdgUsage::TransferSrc));
                self.pass_buffers
                    .push(RdgBufferRange::whole(dst_buffer, TransferDst));
            }
            GpuCommand::Dispatch {
                size: DispatchSize::Indirect { args_buffer, .. },
                ..
            } => {
                if let Some(entry) = self.pass_buffers[buf_start as usize..]
                    .iter_mut()
                    .find(|r| r.id == args_buffer)
                {
                    entry.usage = match entry.usage {
                        ComputeStorageRead | AllShaderStorageRead => IndirectAndComputeRead,
                        ComputeStorageWrite | ComputeStorageReadWrite | ComputeAtomicOverlap => {
                            IndirectAndComputeReadWrite
                        }
                        other => other,
                    };
                } else {
                    self.pass_buffers
                        .push(RdgBufferRange::whole(args_buffer, IndirectArgsRead));
                }
            }
            _ => {}
        }
        let img_end = self.pass_images.len() as u32;
        let buf_end = self.pass_buffers.len() as u32;
        self.passes.push(GpuSystem {
            group: self.group,
            name,
            image_accesses: img_start..img_end,
            buffer_accesses: buf_start..buf_end,
            kind,
            queue,
            pinned,
        });
    }

    /// Cull unused systems, place independent workloads on AsyncCompute/Transfer queues,
    /// and lower surviving systems into synchronized backend-agnostic RHI batches, retaining
    /// all arena capacities inside `self` for subsequent frames via [`Self::reset`].
    pub fn compile_in_place(
        &mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
    ) -> anyhow::Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.schedule()?;
        self.manifest(&plan).inspect_err(|err| {
            if let Some(frame) = &self.resources {
                frame.record_rejection(err);
            }
        })?;
        let graph = self.capture.take().map(|systems| {
            Arc::new(plan.describe(
                frame_index,
                systems,
                &self.images,
                &self.pass_images,
                &self.pass_buffers,
                &self.gantt_bars,
            ))
        });
        Ok(self.lower(frame_index, transfer_copies, plan, graph))
    }

    /// Consuming convenience wrapper around [`Self::compile_in_place`].
    pub fn compile(
        mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
    ) -> anyhow::Result<(RhiFramePacket, RdgCompileReport)> {
        self.compile_in_place(frame_index, transfer_copies)
    }
}

#[cfg(test)]
mod tests;
