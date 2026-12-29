//! Backend-agnostic Render Dependency Graph (RDG) compiler.
//!
//! Systems declare per-subresource image accesses `(mip, array_layer, aspect)` and
//! byte-range buffer accesses `(offset, size)`. The compiled plan owns dead-pass culling
//! (including overwrite truncation), multi-wave monotonic Fork/Join scheduling across
//! `Graphics` / `AsyncCompute` / `Transfer`, transient image & buffer aliasing barriers,
//! RenderPass merging with Prologue barrier hoisting, and optional `ClobberResources`
//! debug poisoning — with zero dependency on `engine-rhi-vulkan`.

mod batches;
mod builder;
mod capture;
mod command;
mod lower;
mod plan;
pub mod transient;
mod types;
mod validation;

pub use capture::{QueueBatch, RenderGraphCapture};
pub use command::{DispatchSize, GpuCommand, ObservedPassLifetimes, RdgCompileReport};
pub use transient::{RdgGanttBar, TransientInterval};
pub use types::{
    RdgAliasRegion, RdgBufferId, RdgBufferRange, RdgBufferUsage, RdgDebugConfig, RdgImageAccess,
    RdgImageId, RdgQueue, RdgUsage, RenderImageResource,
};

use command::{
    BufferStateTrack, BufferSubrangeTrack, GpuSystem, ImageStateTrack, SubresourceTrack,
};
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

#[derive(Default)]
struct TransientTelemetry {
    image_physical_bytes: u64,
    image_saved_bytes: u64,
    buffer_physical_bytes: u64,
    buffer_saved_bytes: u64,
    placed_cache_hits: u32,
    placed_cache_misses: u32,
    gantt_bars: Vec<RdgGanttBar>,
}

impl TransientTelemetry {
    fn clear(&mut self) {
        self.image_physical_bytes = 0;
        self.image_saved_bytes = 0;
        self.buffer_physical_bytes = 0;
        self.buffer_saved_bytes = 0;
        self.placed_cache_hits = 0;
        self.placed_cache_misses = 0;
        self.gantt_bars.clear();
    }
}

pub struct GpuSystemGraph {
    resources: Option<Box<dyn ResourceAuditFrame>>,
    group: &'static str,
    group_ordinals: HashMap<&'static str, usize>,
    capture: Option<GraphSnapshot>,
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
    telemetry: TransientTelemetry,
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
            debug: RdgDebugConfig::default(),
            telemetry: TransientTelemetry::default(),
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
        self.telemetry.clear();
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
        self.capture = Some(graph);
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
        self.telemetry = TransientTelemetry {
            image_physical_bytes: img_physical,
            image_saved_bytes: img_saved,
            buffer_physical_bytes: buf_physical,
            buffer_saved_bytes: buf_saved,
            placed_cache_hits: cache_hits,
            placed_cache_misses: cache_misses,
            gantt_bars: gantt,
        };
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
        let graph = self
            .capture
            .take()
            .map(|systems| Arc::new(plan.describe(frame_index, systems, self)));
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
