//! Pure-CPU Simulation Runtime (`SimRuntime`): complete Game-Thread simulation loop
//! (Streaming, HiGen, 4-domain Agent Activation, Async Rapier Physics, Mover 2.0, UAF Animation,
//! Bone Sockets, Hierarchy Migration, `WorldExtractor`s & `ExtractionCache -> RenderSnapshot`)
//! with **zero Vulkan / zero GPU / zero swapchain dependencies**.

mod animation;
pub use animation::PosePublicationStats;
mod frame;
mod modules;
pub use modules::{AnimationModule, AnimationModuleFrame};
mod movement;
mod physics;
#[cfg(test)]
mod tests;
mod types;
pub use types::NpcMoverSystem;
use types::{
    ActorInput, AnimationScratch, ControllerJob, MovementResult, RigBinding, pose_interval,
};

use crate::agent::{
    AgentBehavior, AgentController, AgentMotion, AgentUpdate, AgentView, AnimationEvents,
    FrameTimings, NpcAgent, PhysicsFeedback, QueryStamp, SceneQueries,
};
use crate::extract::{ExtractionCache, SnapshotInput};
use crate::graph::{BuiltinStep, WorldSystemGraph};
use crate::higen::{HiGenRuntime, HiGenRuntimeStats};
use crate::simulation::{self, AgentActivity, BodyBindings};
use anyhow::{Context, Result};
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, SkeletonAsset, evaluate_foliage_wind_palettes,
    foliage_wind_variant,
};
use engine_core::system_graph::GraphSnapshot;
use engine_core::time::{EngineClock, FrameInput, FrameTime, TimeMode};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_jobs::{CoreAffinityPolicy, PoolConfig, WorkerPool};
use engine_mover::{MoverComponent, TrajectoryPrediction};
use engine_physics::{
    PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsThread, QueryView,
    RapierBackend,
};
use engine_render_api::{
    CameraSnapshot, RdgDebugConfig, RenderConfig, RenderOptions, RenderSnapshot, SkinSlices,
    SnapshotBuffers,
};
use engine_uaf::{
    MotionBank, PhysicsAnimFeedback, PoseJob, SkeletonBankBinding, TraitStack, UafEvalContext,
    UafInstance, WarpTarget, evaluate_pose_jobs,
};
use engine_world::{Schedule, StreamingConfig, StreamingStats, SystemContext, World};
use frame::Frame;
use glam::{DVec3, Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Pure-CPU configuration for constructing a headless [`SimRuntime`].
#[derive(Clone, Debug)]
pub struct SimConfig {
    pub trace: crate::Trace,
    pub render: RenderOptions,
    pub rdg: RdgDebugConfig,
    pub worker_threads: usize,
    pub world_arena_mib: u32,
    pub streaming: StreamingConfig,
    /// Independent per-module activation bands for Physics, UAF Animation, Mover, and AI.
    pub simulation: crate::SimulationActivationConfig,
    /// Optional offline `.ndag` / HLOD reduction disk cache directory.
    pub dag_cache_dir: Option<PathBuf>,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            trace: Default::default(),
            render: Default::default(),
            rdg: Default::default(),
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

/// Optional per-frame host inputs supplied to [`SimRuntime::step_frame`].
#[derive(Default)]
pub struct SimStepOptions {
    pub selected_entity: Option<EntityId>,
    pub use_scene_camera: bool,
    pub recycled_buffers: SnapshotBuffers,
}

/// Pure-CPU Game-Thread output produced by [`SimRuntime::step_frame`] or [`SimRuntime::step_cpu`].
pub struct SimFrameOutcome {
    pub snapshot: RenderSnapshot,
    pub time: FrameTime,
    pub stream: StreamingStats,
    pub timings: FrameTimings,
    pub query_stamp: Option<QueryStamp>,
    pub simulation_stamp: Option<engine_physics::PhysicsStamp>,
    pub active_npcs: u32,
    pub contacts_this_frame: usize,
    pub gt_ms: f32,
}

/// Format visited `AnimState` bitmask statistics collected by benchmarks/harnesses without
/// requiring callers to import `engine-uaf` directly.
pub fn format_visited_anim_states(visited: &[(u16, u64, u64)]) -> String {
    let counts = engine_uaf::AnimState::ALL.map(|state| {
        let n = visited
            .iter()
            .filter(|&&(v, ..)| v & (1 << state.id()) != 0)
            .count();
        format!("{state:?} {n}")
    });
    let hits = visited
        .iter()
        .filter(|&&(v, ..)| v & (1 << 15) != 0)
        .count();
    format!("{} | Hit {hits} / {}", counts.join(" | "), visited.len())
}

/// Standalone pure-CPU Game-Thread Simulation + Extraction Runtime (zero Vulkan / zero GPU).
pub struct SimRuntime {
    pub world: World,
    higen: Option<HiGenRuntime>,
    /// Optional player/authority origin for simulation independent of the editor view.
    pub simulation_origin: Option<DVec3>,
    /// Bypass worker scheduling for deterministic offline sampling.
    pub synchronous_streaming: bool,
    pub assets: Arc<AssetRegistry>,
    pub io: engine_jobs::io::IoPool,
    /// Single unified engine-wide work-stealing DAG `WorkerPool`.
    pub workers: Arc<WorkerPool>,
    pub physics_thread: PhysicsThread,
    pub render_config: RenderConfig,
    clock: EngineClock,
    agents: simulation::AgentSets,
    pub systems: Schedule,
    pub world_graph: WorldSystemGraph,
    contact_scratch: HashMap<EntityId, engine_physics::StepImpulses>,
    animation: AnimationScratch,
    modules: modules::ModuleDispatch,
    /// Register or replace a live bank through `SceneHost::set_locomotion_for_skeleton`
    /// so sleeping actors also retire their previous binding.
    pub locomotion_sets: HashMap<AssetId, (Arc<MotionBank>, TraitStack)>,
    /// Actual graph evaluations across simulation and presentation this frame.
    pub evaluated_poses: usize,
    pub uaf_stack: TraitStack,
    bodies: BodyBindings,
    last_physics_output: PhysicsOutputBuffer,
    single_step_consumed: bool,
    pub extraction_cache: ExtractionCache,
    extractors: Vec<Box<dyn crate::WorldExtractor>>,
    prev_view_proj: Mat4,
    prev_camera_world_pos: DVec3,
    prev_stream_view: DVec3,
    last_foliage_pose: Vec<Mat4>,
    cpu_recycled_buffers: SnapshotBuffers,
}

/// Create the shared engine-wide work-stealing `WorkerPool` (with physical-core affinity when
/// enough threads are available) and async `IoPool`. Shared by `SimRuntime::new` and `EngineRuntime`.
pub fn create_default_pools(
    worker_threads: usize,
    io_workers: usize,
    trace: &crate::Trace,
) -> Result<(Arc<WorkerPool>, engine_jobs::io::IoPool)> {
    let avail_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8);
    let affinity = if avail_cores >= (worker_threads + 2) * 2 {
        CoreAffinityPolicy::SpreadPhysical(2)
    } else {
        CoreAffinityPolicy::None
    };
    let workers = Arc::new(WorkerPool::from_config(
        PoolConfig::new("engine-worker", worker_threads)
            .with_trace(trace.clone())
            .with_affinity(affinity),
    ));
    let io = engine_jobs::io::IoPool::new(io_workers, trace.clone())?;
    Ok((workers, io))
}

impl SimRuntime {
    /// Construct a standalone pure-CPU `SimRuntime` with its own `AssetRegistry`, `IoPool`, and `WorkerPool`.
    pub fn new(cfg: SimConfig) -> Result<Self> {
        let assets = AssetRegistry::new();
        let (workers, io) =
            create_default_pools(cfg.worker_threads, cfg.streaming.io_workers, &cfg.trace)?;
        Self::new_with_shared(cfg, assets, io, workers)
    }

    /// Construct a `SimRuntime` sharing pre-created `AssetRegistry`, `IoPool`, and `WorkerPool`
    /// (used by `engine-runtime::EngineRuntime` to share pools with `RenderThread`).
    pub fn new_with_shared(
        cfg: SimConfig,
        assets: Arc<AssetRegistry>,
        io: engine_jobs::io::IoPool,
        workers: Arc<WorkerPool>,
    ) -> Result<Self> {
        cfg.simulation.validate()?;
        let mut world = World::new(cfg.streaming, cfg.world_arena_mib)?;
        simulation::register_runtime_ecs_metadata(&mut world)?;
        world.set_io_pool(&io);
        if let Some(dir) = &cfg.dag_cache_dir {
            world.insert_resource(engine_world::static_scene::ReductionCache::new(dir));
        }
        world.insert_resource(cfg.simulation);
        world.insert_resource(SceneQueries::default());
        world.insert_resource(AnimationEvents::default());
        world.insert_resource(PhysicsFeedback::default());
        let physics_thread = PhysicsThread::with_trace(RapierBackend::new(), cfg.trace.clone())?;

        Ok(Self {
            world,
            higen: None,
            io,
            simulation_origin: None,
            synchronous_streaming: false,
            assets,
            workers,
            physics_thread,
            render_config: RenderConfig {
                options: cfg.render,
                rdg: cfg.rdg,
                ..Default::default()
            },
            clock: EngineClock::default(),
            agents: Default::default(),
            world_graph: WorldSystemGraph::default(),
            contact_scratch: Default::default(),
            systems: Schedule::default(),
            animation: AnimationScratch::default(),
            modules: modules::ModuleDispatch::default(),
            locomotion_sets: HashMap::new(),
            evaluated_poses: 0,
            uaf_stack: TraitStack::default(),
            bodies: BodyBindings::default(),
            last_physics_output: PhysicsOutputBuffer::default(),
            single_step_consumed: false,
            extraction_cache: ExtractionCache::default(),
            extractors: crate::default_world_extractors(),
            prev_view_proj: Mat4::IDENTITY,
            prev_camera_world_pos: DVec3::ZERO,
            prev_stream_view: DVec3::ZERO,
            last_foliage_pose: Vec::new(),
            cpu_recycled_buffers: SnapshotBuffers::default(),
        })
    }

    /// Load a [`crate::scene::ScenePackage`] into a fresh pure-CPU [`SimRuntime`] with zero GPU!
    pub fn load_scene<S>(
        package: &crate::scene::ScenePackage<S>,
        mut config: SimConfig,
        assets: &Path,
        npcs: usize,
    ) -> Result<(Self, S)> {
        config.streaming = package.streaming_config();
        config.simulation = package.simulation_config();
        let trace = config.trace.clone();
        let mut sim = Self::new(config)?;
        let io = sim.io.clone();
        let state = package.load_into(&mut sim, &io, assets, npcs, Some(&trace))?;
        sim.validate_systems()
            .with_context(|| format!("compiling scene {}", package.label()))?;
        Ok((sim, state))
    }

    /// Register an extensible `WorldExtractor` executed during `extract_render_snapshot`.
    pub fn add_extractor(&mut self, extractor: impl crate::WorldExtractor) {
        self.extractors.push(Box::new(extractor));
    }

    pub fn add_extractor_boxed(&mut self, extractor: Box<dyn crate::WorldExtractor>) {
        self.extractors.push(extractor);
    }

    pub fn validate_systems(&self) -> Result<()> {
        self.systems.validate()?;
        self.world_graph.validate()
    }

    pub fn world_system_graph(&self) -> Result<GraphSnapshot> {
        self.world_graph.describe(&self.systems)
    }

    /// Read the authoritative per-module simulation activation bands from `World` resources.
    pub fn simulation(&self) -> crate::SimulationActivationConfig {
        self.world
            .resource::<crate::SimulationActivationConfig>()
            .copied()
            .unwrap_or_default()
    }

    /// Validate and update `SimulationActivationConfig` in `World` resources, automatically
    /// stamping its resource change tick so sleeping agent rings re-evaluate immediately.
    pub fn set_simulation(&mut self, cfg: crate::SimulationActivationConfig) -> Result<()> {
        cfg.validate()?;
        if let Some(slot) = self
            .world
            .resource_mut::<crate::SimulationActivationConfig>()
        {
            *slot = cfg;
        } else {
            self.world.insert_resource(cfg);
        }
        Ok(())
    }

    /// Register immediately in authored order, including relative ordering
    /// with other bodies. Deferred scene edits use `NpcAgent::enqueue`.
    pub fn add_agent(&mut self, npc: NpcAgent) -> bool {
        let id = npc.entity;
        if !simulation::bind_agent(&mut self.world, npc) {
            return false;
        }
        self.bodies.queue_spawn(id);
        true
    }

    pub fn register_physics_body(&mut self, spawn: PhysicsBodySpawn) {
        self.bodies.register(&mut self.world, spawn);
    }

    /// Install a runtime `engine-procgen` `HiGen` procedural scatter layer mounting into `FastGeoPage`s.
    pub fn install_higen(&mut self, runtime: HiGenRuntime) {
        runtime.install(&mut self.world, &mut self.higen);
    }

    pub fn higen_stats(&self) -> HiGenRuntimeStats {
        self.higen
            .as_ref()
            .map_or(Default::default(), |h| h.stats())
    }

    pub fn last_physics_output(&self) -> &PhysicsOutputBuffer {
        &self.last_physics_output
    }

    /// Return CPU snapshot buffers after consuming a `RenderSnapshot` in pure-CPU mode.
    pub fn recycle_snapshot_buffers(&mut self, buffers: SnapshotBuffers) {
        self.cpu_recycled_buffers = buffers;
    }

    /// Stable registration order for deterministic outputs. Each id still
    /// requires a generation check when the world is edited between ticks.
    pub fn agent_ids(&self) -> &[EntityId] {
        self.world
            .resource::<simulation::AgentRoster>()
            .map_or(&[], |r| r.ids())
    }

    pub fn npcs(&self) -> impl Iterator<Item = AgentView<'_>> {
        let ids = self.agent_ids();
        let mut activity = self.world.column_reader::<AgentActivity>();
        let mut movers = self.world.column_reader::<MoverComponent>();
        let mut poses = self.world.column_reader::<UafInstance>();
        ids.iter().enumerate().filter_map(move |(slot, &id)| {
            (activity(id)?.slot == slot).then_some(())?;
            Some(AgentView {
                entity: id,
                mover: movers(id)?,
                uaf: poses(id)?,
            })
        })
    }

    pub fn pose_publication(&self) -> PosePublicationStats {
        self.animation.publication.stats
    }

    pub fn agent_counts(&self) -> crate::AgentCounts {
        self.agents.counts
    }

    pub fn agent(&self, id: EntityId) -> Option<AgentView<'_>> {
        let slot = self.world.component::<AgentActivity>(id)?.slot;
        (self.agent_ids().get(slot) == Some(&id)).then_some(())?;
        Some(AgentView {
            entity: id,
            mover: self.world.component(id)?,
            uaf: self.world.component(id)?,
        })
    }

    pub fn frame_time(&self) -> FrameTime {
        self.clock.current()
    }
}

impl crate::SceneHost for SimRuntime {
    fn world(&mut self) -> &mut World {
        &mut self.world
    }
    fn assets(&self) -> Arc<AssetRegistry> {
        Arc::clone(&self.assets)
    }
    fn render_config(&mut self) -> &mut RenderConfig {
        &mut self.render_config
    }
    fn register_physics_body(&mut self, body: PhysicsBodySpawn) {
        self.register_physics_body(body);
    }
    fn install_higen(&mut self, runtime: HiGenRuntime) {
        self.install_higen(runtime);
    }
    fn world_graph(&mut self) -> &mut WorldSystemGraph {
        &mut self.world_graph
    }
    fn systems(&mut self) -> &mut Schedule {
        &mut self.systems
    }
    fn add_agent(&mut self, npc: NpcAgent) {
        self.add_agent(npc);
    }
    fn set_simulation_activation(
        &mut self,
        activation: crate::SimulationActivationConfig,
    ) -> Result<()> {
        self.set_simulation(activation)
    }
    fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    ) {
        if self
            .locomotion_sets
            .get(&skeleton.id)
            .is_none_or(|(old, _)| !Arc::ptr_eq(old, &bank))
        {
            self.animation.rigs.invalidate_binding(skeleton.id);
        }
        self.locomotion_sets.insert(skeleton.id, (bank, stack));
    }
    fn add_extractor(&mut self, extractor: Box<dyn crate::WorldExtractor>) {
        self.extractors.push(extractor);
    }
}
