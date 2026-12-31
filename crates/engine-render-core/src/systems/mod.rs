//! Render-thread ECS. Keep the compiled logical systems across frames. GPU
//! systems use the concrete image versions, buffers and outputs of this frame.
mod lifetimes;
mod output;
mod parallel;
mod record;
mod stats;
mod world_tick;

use crate::{
    GpuSceneCache, GpuTransferStaging, RdgCompileReport, RenderConfig, RenderContext,
    RenderSnapshot, RenderSystem,
};
use anyhow::{Context, Result, ensure};
use engine_assets::AssetRegistry;
use engine_core::system_graph::{GraphEdge, GraphSnapshot, SystemGraph, SystemSpec};
use engine_jobs::WorkerPool;
use engine_rhi::RhiFramePacket;
use engine_rhi_vulkan::{MAX_FRAMES_IN_FLIGHT, WorkerCommandPools};

pub struct RenderFrame<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub workers: &'a WorkerPool,
    pub cmd_pools: &'a WorkerCommandPools,
    pub gpu_scene: &'a mut GpuSceneCache,
    pub assets: &'a AssetRegistry,
    pub transfer: &'a mut GpuTransferStaging,
    /// Monotonic in-flight submission slot (`0..MAX_FRAMES_IN_FLIGHT`), owned by the caller
    /// and synchronized against `slot_in_flight_tl[frame_slot]` so multiple viewports on the
    /// same `frame_id` never clash on `WorkerCommandPools` or host-mapped `frame_bufs`.
    pub frame_slot: usize,
    pub readback_rgba: bool,
    pub has_swapchain: bool,
    pub gpu_profiler_active: bool,
}

impl RenderFrame<'_> {
    pub(super) fn slot(&self) -> usize {
        debug_assert!(
            self.frame_slot < MAX_FRAMES_IN_FLIGHT,
            "RenderFrame::frame_slot {} >= MAX_FRAMES_IN_FLIGHT ({MAX_FRAMES_IN_FLIGHT})",
            self.frame_slot
        );
        self.frame_slot % MAX_FRAMES_IN_FLIGHT
    }

    pub(super) fn env<'b>(&'b self, demands: &'b crate::DemandSet) -> RenderContext<'b> {
        RenderContext {
            snapshot: self.snapshot,
            config: self.config,
            gpu_scene: self.gpu_scene,
            workers: self.workers,
            cmd_pools: self.cmd_pools,
            frame_slot: self.slot(),
            demands,
        }
    }
}

pub(super) enum Step {
    FeedbackReceive,
    AssetChanges,
    GeometryPool,
    SurfacePool,
    SkinUpload,
    LightUpload,
    InstanceSync,
    GeometryPrefetch,
    ViewUniforms,
    SceneTransfer,
    TextureStreaming,
    GeometryStreaming,
    StreamingStats,
    RayScene,
    BindTargets,
    Feature(Box<dyn RenderSystem>),
    FrameOutput,
}

pub struct RenderSystemGraph {
    pub(super) graph: SystemGraph<Step>,
    /// Declarative plugin/feature transient images packed automatically alongside built-ins.
    pub(super) custom_transients: Vec<crate::TransientImageDesc>,
    /// Cached `(extend_lifetimes, plan)` invalidated on graph topology mutation.
    pub(super) cached_lifetimes:
        std::sync::Mutex<Option<(bool, std::sync::Arc<crate::TransientLifetimePlan>)>>,
}

/// Frame-level world tick outputs produced once per frame by [`RenderSystemGraph::tick_world_scene`]
/// and consumed by [`RenderSystemGraph::record_viewport`], decoupling global streaming / GPUScene /
/// RayScene updates from per-viewport RDG pass recording.
pub struct WorldTickState {
    pub(super) effective_config: RenderConfig,
    pub rays: crate::config::RayDemand,
    pub demands: crate::DemandSet,
    pub(super) copies: Vec<engine_rhi::StagingCopyCmd>,
    pub(super) image_copies: Vec<engine_rhi::StagingImageCopyCmd>,
    pub(super) gpu: crate::GpuSystemGraph,
    pub(super) capture: Option<GraphSnapshot>,
    /// Upper bound for references to previous targets, before BindTargets.
    pub(super) last_submitted: u64,
    pub(super) lifetime_plan: std::sync::Arc<crate::TransientLifetimePlan>,
    pub(super) viewport_start_idx: usize,
}

impl Default for RenderSystemGraph {
    fn default() -> Self {
        use crate::prod;
        use Step::*;
        use SystemSpec as S;
        use engine_core::system_graph::GraphProduct;
        let mut graph = SystemGraph::default();
        graph.add(
            S::new("FeedbackReceive")
                .reads(&[prod::RetiredSlot::NAME])
                .writes(&[prod::PageRequests::NAME, prod::Counters::NAME]),
            FeedbackReceive,
        );
        graph.add(
            S::new("AssetChanges")
                .reads(&[prod::Assets::NAME])
                .writes(&[prod::AssetDelta::NAME]),
            AssetChanges,
        );
        graph.add(
            S::new("GeometryPool")
                .after(&["AssetChanges", "FeedbackReceive"])
                .reads(&[prod::AssetDelta::NAME])
                .writes(&[
                    prod::MeshTable::NAME,
                    prod::GeometryPages::NAME,
                    prod::AssemblyRefs::NAME,
                    prod::RayMeshes::NAME,
                ]),
            GeometryPool,
        );
        graph.add(
            S::new("SurfacePool")
                .after(&["GeometryPool"])
                .reads(&[
                    prod::Assets::NAME,
                    prod::AssetDelta::NAME,
                    prod::AssemblyRefs::NAME,
                ])
                .writes(&[prod::Materials::NAME, prod::Textures::NAME]),
            SurfacePool,
        );
        graph.add(
            S::new("SkinUpload")
                .reads(&[prod::SkinPalette::NAME])
                .writes(&[prod::SkinBuffer::NAME, prod::Staging::NAME]),
            SkinUpload,
        );
        graph.add(
            S::new("LightUpload")
                .reads(&[prod::Lights::NAME])
                .writes(&[prod::LightBuffer::NAME]),
            LightUpload,
        );
        graph.add(
            S::new("InstanceSync")
                .after(&["SurfacePool"])
                .reads(&[
                    prod::Camera::NAME,
                    prod::Geometry::NAME,
                    prod::Transforms::NAME,
                    prod::Surfaces::NAME,
                    prod::Motion::NAME,
                    prod::SkinPalette::NAME,
                    prod::Assets::NAME,
                ])
                .writes(&[
                    prod::MeshTable::NAME,
                    prod::Materials::NAME,
                    prod::Textures::NAME,
                    prod::Instances::NAME,
                    prod::DrawBatches::NAME,
                    prod::GeometryHints::NAME,
                ]),
            InstanceSync,
        );
        graph.add(
            S::new("GeometryPrefetch")
                .after(&["InstanceSync", "FeedbackReceive"])
                .reads(&[
                    prod::PageRequests::NAME,
                    prod::MeshTable::NAME,
                    prod::GeometryHints::NAME,
                ])
                .writes(&[prod::GeometryReads::NAME]),
            GeometryPrefetch,
        );
        graph.add(
            S::new("ViewUniforms")
                .after(&["GeometryPrefetch", "LightUpload"])
                .reads(&[
                    prod::Camera::NAME,
                    prod::Instances::NAME,
                    prod::LightBuffer::NAME,
                    prod::Counters::NAME,
                    prod::Textures::NAME,
                ])
                .writes(&[prod::View::NAME, prod::ShadowView::NAME]),
            ViewUniforms,
        );
        graph.add(
            S::new("SceneTransfer")
                .after(&["GeometryPrefetch", "SkinUpload"])
                .reads(&[prod::MeshTable::NAME, prod::Materials::NAME])
                .writes(&[prod::SceneTables::NAME, prod::Staging::NAME]),
            SceneTransfer,
        );
        graph.add(
            S::new("TextureStreaming")
                .after(&["SceneTransfer", "FeedbackReceive"])
                .reads(&[prod::PageRequests::NAME, prod::Textures::NAME])
                .writes(&[prod::TexturePages::NAME, prod::Staging::NAME]),
            TextureStreaming,
        );
        graph.add(
            S::new("GeometryStreaming")
                .after(&["SceneTransfer", "FeedbackReceive", "ViewUniforms"])
                .reads(&[prod::GeometryReads::NAME, prod::MeshTable::NAME])
                .writes(&[
                    prod::GeometryPages::NAME,
                    prod::ShadowView::NAME,
                    prod::Staging::NAME,
                ]),
            GeometryStreaming,
        );
        graph.add(
            S::new("StreamingStats")
                .after(&["GeometryStreaming", "TextureStreaming"])
                .reads(&[
                    prod::Counters::NAME,
                    prod::TexturePages::NAME,
                    prod::GeometryPages::NAME,
                ])
                .writes(&[prod::StreamStats::NAME]),
            StreamingStats,
        );
        graph.add(
            S::new("RayScene")
                .after(&["SkinUpload", "InstanceSync"])
                .reads(&[
                    prod::Geometry::NAME,
                    prod::Transforms::NAME,
                    prod::SkinBuffer::NAME,
                    prod::Assets::NAME,
                ])
                .writes(&[
                    prod::TLAS::NAME,
                    prod::RayMeshes::NAME,
                    prod::RayStats::NAME,
                ]),
            RayScene,
        );
        graph.add(
            S::new("BindTargets")
                .after(&[
                    "ViewUniforms",
                    "GeometryStreaming",
                    "TextureStreaming",
                    "RayScene",
                ])
                .writes(&[prod::Targets::NAME]),
            BindTargets,
        );
        graph.add(
            S::new("FrameOutput")
                .after(&["BindTargets", "StreamingStats"])
                .reads(&[prod::Ldr::NAME, prod::ResolvedHdr::NAME])
                .writes(&[prod::Readback::NAME, prod::Feedback::NAME]),
            FrameOutput,
        );
        Self {
            graph,
            custom_transients: Vec::new(),
            cached_lifetimes: std::sync::Mutex::new(None),
        }
    }
}

impl RenderSystemGraph {
    fn invalidate_lifetime_cache(&mut self) {
        *self.cached_lifetimes.lock().unwrap() = None;
    }

    /// Declaratively request a transient RDG color image whose physical backing is
    /// automatically packed and aliased from the compiled system graph lifetimes.
    pub fn declare_transient_image(&mut self, desc: crate::TransientImageDesc) {
        self.custom_transients.push(desc);
        self.invalidate_lifetime_cache();
    }

    /// Add a feature before or after other features. Target lifetime and the
    /// end-of-frame readbacks are hard boundaries even for a custom renderer.
    pub fn add(&mut self, spec: SystemSpec, system: impl RenderSystem) {
        self.graph.constrain("BindTargets", spec.name);
        self.graph.constrain(spec.name, "FrameOutput");
        self.graph.add(spec, Step::Feature(Box::new(system)));
        self.invalidate_lifetime_cache();
    }

    /// Preserve the current producer/consumer relationships before accepting extensions.
    pub fn preserve_dependencies(&mut self) -> Result<()> {
        self.invalidate_lifetime_cache();
        self.graph.preserve_dependencies()
    }

    pub fn replace(&mut self, name: &str, system: impl RenderSystem) -> Result<()> {
        let i = self
            .graph
            .specs()
            .iter()
            .position(|s| s.name == name)
            .with_context(|| format!("missing render system {name}"))?;
        ensure!(
            matches!(self.graph.tasks()[i], Step::Feature(_)),
            "{name} is a frame boundary or upload system"
        );
        *self.graph.task_mut(i) = Step::Feature(Box::new(system));
        self.invalidate_lifetime_cache();
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        self.graph.plan()?;
        ensure!(
            self.graph.specs().iter().any(|s| s.writes.contains(&"Ldr")),
            "render graph has no Ldr producer"
        );
        Ok(())
    }

    pub fn describe(&self) -> Result<GraphSnapshot> {
        let mut g = self.graph.describe("Render")?;
        for (node, step) in g.nodes.iter_mut().zip(self.graph.tasks()) {
            node.queue = "RenderThread".into();
            if !matches!(step, Step::Feature(_)) {
                node.group = "Frame".into();
            }
        }
        let id = |name: &str| {
            self.graph
                .specs()
                .iter()
                .position(|s| s.name == name)
                .unwrap()
        };
        g.edges.push(GraphEdge {
            from: id("FrameOutput"),
            to: id("FeedbackReceive"),
            label: format!("feedback N+{MAX_FRAMES_IN_FLIGHT}"),
            next_frame: true,
        });
        Ok(g)
    }

    /// The caller owns the frame slot fence. Executes the frame-level world tick once
    /// (`tick_world_scene`) followed by viewport-level RDG recording (`record_viewport`).
    pub fn record(&self, mut frame: RenderFrame<'_>) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let world_state = self.tick_world_scene(&mut frame)?;
        self.record_viewport(frame, world_state)
    }

    pub(super) fn prepare_rdg_graph(
        &self,
        gpu_scene: &mut GpuSceneCache,
        order: &[usize],
        frame_id: u64,
        mut rdg_debug: crate::RdgDebugConfig,
    ) -> crate::GpuSystemGraph {
        use engine_rhi::RayTracingBackend;
        let device = &gpu_scene.shared.device;
        let mut gpu = std::mem::take(
            gpu_scene
                .slots
                .rdg_scratch
                .get_mut()
                .expect("rdg_scratch mutex poisoned"),
        );
        gpu.reset();
        gpu.set_group_order(order.iter().map(|&idx| self.graph.specs()[idx].name));
        gpu.validate_resources(
            device
                .validation
                .frame(frame_id, gpu_scene.shared.bindless.set)
                .map(|f| f as Box<dyn engine_rhi::ResourceAuditFrame>),
        );
        rdg_debug.enable_async_compute &= device.queues.has_dedicated_compute;
        rdg_debug.enable_compute_ray_query &= device.supports_ray_queries();
        rdg_debug.enable_transfer_queue &= device.queues.has_dedicated_transfer;
        gpu.set_debug_config(rdg_debug);
        gpu
    }
}
