use crate::render_thread::RenderThreadMetrics;
use engine_core::time::FrameTime;
use engine_render_core::reconstruction::{Reconstruction, ReconstructionFactory};
use engine_rhi_vulkan::{VulkanDevice, VulkanSwapchain};
use engine_sim::QueryStamp;
use engine_world::StreamingConfig;
use glam::DVec3;
use std::path::PathBuf;
use std::sync::Arc;

pub use engine_sim::NpcMoverSystem;
pub use engine_sim::agent::{
    AgentBehavior, AgentController, AgentMotion, AgentUpdate, AgentView, AnimationEvents,
    FrameTimings, MoverUafCheckpoint, NpcAgent,
};

#[derive(Clone)]
pub struct EngineConfig {
    pub trace: crate::Trace,
    pub validation: crate::ResourceValidation,
    pub pipeline: fn() -> engine_render_core::RenderSystemGraph,
    /// Full-lifecycle plugins installed at startup: `build_render` runs on the
    /// `RenderSystemGraph` before `RenderThread` validation/transient packing, and `build`
    /// runs on the assembled `EngineRuntime`.
    pub plugins: Vec<Arc<dyn crate::EnginePlugin>>,
    pub render: engine_render_core::RenderOptions,
    pub rdg: engine_render_core::RdgDebugConfig,
    pub reconstruction_factory: Option<ReconstructionFactory>,
    pub width: u32,
    pub height: u32,
    pub worker_threads: usize,
    pub world_arena_mib: u32,
    pub streaming: StreamingConfig,
    /// Independent per-module activation bands for Physics, UAF Animation, Mover, and AI.
    pub simulation: crate::SimulationActivationConfig,
    /// Optional offline `.ndag` disk cache directory for instant zero-bake SGGX Cluster DAG loading.
    pub dag_cache_dir: Option<PathBuf>,
}

impl std::fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineConfig")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("worker_threads", &self.worker_threads)
            .field("world_arena_mib", &self.world_arena_mib)
            .field(
                "plugins",
                &self.plugins.iter().map(|p| p.name()).collect::<Vec<_>>(),
            )
            .field("render", &self.render)
            .field("rdg", &self.rdg)
            .field("streaming", &self.streaming)
            .field("simulation", &self.simulation)
            .field("dag_cache_dir", &self.dag_cache_dir)
            .finish()
    }
}

impl EngineConfig {
    /// Attach a full-lifecycle [`crate::EnginePlugin`] so both its `build_render` (RT) and
    /// `build` (GT/UI) hooks execute during runtime startup.
    pub fn with_plugin(mut self, plugin: impl crate::EnginePlugin + 'static) -> Self {
        self.plugins.push(Arc::new(plugin));
        self
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            trace: Default::default(),
            validation: Default::default(),
            pipeline: crate::default_render_systems,
            plugins: Vec::new(),
            render: Default::default(),
            rdg: Default::default(),
            reconstruction_factory: None,
            width: 1280,
            height: 720,
            worker_threads: std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(4),
            world_arena_mib: 128,
            streaming: StreamingConfig::default(),
            simulation: crate::SimulationActivationConfig::default(),
            dag_cache_dir: None,
        }
    }
}

pub struct FrameOutcome {
    /// Final eye and target after the scene's late camera update.
    pub rendered_view: (DVec3, DVec3),
    pub time: FrameTime,
    pub query_stamp: Option<QueryStamp>,
    pub simulation_stamp: Option<engine_physics::PhysicsStamp>,
    pub timings: FrameTimings,
    pub metrics: RenderThreadMetrics,
    pub gt_ms: f32,
    pub rgba8: Option<Vec<u8>>,
    pub contacts_this_frame: usize,
}

/// Thread-safe initialized graphics device + swapchain created on the UI thread owning the native window.
/// Eliminates any need to send `!Send` `RawWindowHandle`/`RawDisplayHandle` values across threads.
pub struct PreparedSurface {
    pub(super) device: Arc<VulkanDevice>,
    pub(super) swapchain: VulkanSwapchain,
    pub(super) reconstruction: Reconstruction,
}
