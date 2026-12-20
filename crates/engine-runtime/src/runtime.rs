mod animation;
pub use animation::PosePublicationStats;
mod frame;
mod graph;
mod inspection;
mod movement;
pub use movement::AgentGraphStep;
mod physics;
use crate::render_thread::{RenderThread, RenderThreadMetrics};
use crate::simulation::{self, AgentActivity, BodyBindings};
use crate::telemetry::{ChunkSummaryItem, EngineBridgeEnd};
use anyhow::Result;
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, SkeletonAsset, evaluate_foliage_wind_palettes,
};
use engine_core::time::{EngineClock, FrameInput, FrameTime, TimeMode};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_jobs::WorkerPool;
use engine_mover::{MoverComponent, TrajectoryPrediction};
use engine_physics::{
    PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, PhysicsThread,
    QueryView, RapierBackend,
};
use engine_render_core::reconstruction::{
    Reconstruction, ReconstructionFactory, ReconstructionMode,
};
use engine_render_core::{
    CameraSnapshot, RenderConfig,
    snapshot::{ExtractionCache, SkinSlices, SnapshotInput, foliage_wind_variant},
};
use engine_rhi_vulkan::{SwapchainConfig, VulkanDevice, VulkanSwapchain};
use engine_uaf::{
    MotionBank, PhysicsAnimFeedback, PoseJob, SkeletonBankBinding, TraitStack, UafEvalContext,
    UafInstance, WarpTarget, evaluate_pose_jobs,
};
use engine_world::{Phase, Schedule, StreamingConfig, SystemContext, World};
use frame::Frame;
use glam::{DVec3, Mat4, Quat, Vec3};
pub use graph::WorldSystemGraph;
pub use physics::{PhysicsFeedback, QueryStamp, SceneQueries};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub trace: crate::Trace,
    pub validation: crate::ResourceValidation,
    pub pipeline: fn() -> engine_render_core::RenderSystemGraph,
    pub render: engine_render_core::RenderOptions,
    pub reconstruction_factory: Option<ReconstructionFactory>,
    pub width: u32,
    pub height: u32,
    pub worker_threads: usize,
    pub world_arena_mib: u32,
    pub streaming: StreamingConfig,
    /// Optional offline `.ndag` disk cache directory for instant zero-bake SGGX Cluster DAG loading.
    pub dag_cache_dir: Option<PathBuf>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            trace: Default::default(),
            validation: Default::default(),
            pipeline: crate::default_render_systems,
            render: Default::default(),
            reconstruction_factory: None,
            width: 1280,
            height: 720,
            worker_threads: std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(4),
            world_arena_mib: 128,
            streaming: StreamingConfig::default(),
            dag_cache_dir: None,
        }
    }
}

/// Scene construction bundle. The runtime stores each component in the World.
pub struct NpcAgent {
    pub entity: EntityId,
    pub mover: MoverComponent,
    pub uaf: UafInstance,
    pub mesh_root_rot: Quat,
    pub behavior: Box<dyn AgentBehavior>,
    pub warp_targets: Vec<WarpTarget>,
}

/// Scene intent and visual attachment configuration. Mover and UAF state
/// live in their own typed World columns and have independent change ticks.
pub struct AgentController {
    pub behavior: Box<dyn AgentBehavior>,
    pub mesh_root_rot: Quat,
    pub warp_targets: Vec<WarpTarget>,
}

pub struct AgentView<'a> {
    pub entity: EntityId,
    pub mover: &'a MoverComponent,
    pub uaf: &'a UafInstance,
}

/// An opt-in, in-process checkpoint for resimulating a character against a
/// supplied input/query stream. Does not roll back the physics scene or AI.
#[derive(Clone)]
pub struct AgentCheckpoint {
    mover: engine_mover::MoverCheckpoint,
    animation: UafInstance,
}
impl AgentView<'_> {
    pub fn checkpoint(&self) -> AgentCheckpoint {
        AgentCheckpoint {
            mover: self.mover.checkpoint(),
            animation: self.uaf.clone(),
        }
    }
}
impl AgentCheckpoint {
    pub fn restore(&self, mover: &mut MoverComponent, animation: &mut UafInstance) -> bool {
        if mover.entity != animation.entity
            || !animation.can_restore(&self.animation)
            || !mover.restore(&self.mover)
        {
            return false;
        }
        animation.clone_from(&self.animation);
        true
    }
}

struct RigBinding {
    skeleton: Arc<SkeletonAsset>,
    bank: Arc<MotionBank>,
    binding: SkeletonBankBinding,
}

struct ActorInput {
    index: usize,
    position: DVec3,
    rotation: Quat,
    mesh_rotation: Quat,
    clip: Option<(&'static str, f32)>,
    cold: bool,
    mover_active: bool,
    skeleton: AssetId,
    prediction: TrajectoryPrediction,
    physics: PhysicsAnimFeedback,
    targets: std::ops::Range<usize>,
    interval: f32,
    reset: bool,
}

/// Stable per-frame output, grouped by entity then ordered by sub-frame crossing time.
#[derive(Default)]
pub struct AnimationEvents {
    pub frame_id: u64,
    pub entries: Vec<(EntityId, engine_uaf::AnimationNotify)>,
}

#[derive(Default)]
struct AnimationScratch {
    fixed_evaluations: usize,
    events: Vec<(EntityId, engine_uaf::AnimationNotify)>,
    physical: HashMap<EntityId, crate::physical::PhysicalPose>,
    binding_tick: u64,
    inputs: Vec<ActorInput>,
    selection: Vec<EntityId>,
    movement: Vec<MovementResult>,
    warps: Vec<WarpTarget>,
    children: Vec<EntityId>,
    publication: animation::PosePublication,
    rigs: animation::RigCache,
}

/// Screen-height hysteresis for distant pose cadence tiers (`Full / 30 Hz / 15 Hz`)
/// preventing single-pixel boundary oscillation while preserving immediate wake on critical moves.
fn pose_interval(projected_height: f32, critical: bool, prev_interval: f32) -> f32 {
    if critical {
        return 0.0;
    }
    let full_threshold = if prev_interval == 0.0 { 42.0 } else { 48.0 };
    let mid_threshold = if prev_interval <= 1.0 / 30.0 + 1e-4 {
        16.0
    } else {
        20.0
    };
    if projected_height > full_threshold {
        0.0
    } else if projected_height > mid_threshold {
        1.0 / 30.0
    } else {
        1.0 / 15.0
    }
}

/// Constant angular velocity around a fixed axis, stepped on `Phase::FixedSimulation`.
pub struct RotationMotor {
    pub entity: EntityId,
    pub center: DVec3,
    pub axis: Vec3,
    pub base_rot: Quat,
    pub omega: f32,
    pub angle: f32,
    /// Previous fixed-step angle for smooth `alpha` display interpolation.
    pub prev_angle: Option<f32>,
    pub is_kinematic_physics: bool,
}

/// The application supplies intent, clip choices and any custom movement.
pub trait AgentBehavior: Send + Sync {
    /// Opt in only if update has no cross-actor side effects or ordering dependencies.
    fn parallel_safe(&self) -> bool {
        false
    }
    /// Low-rate planning for actors outside simulation. This callback has no
    /// mutable access to the Mover or to physics.
    fn background(&mut self, _feet: DVec3, _elapsed_s: f32, _dt: f32) {}
    /// Optional input hook for fixed-step graphs. Only the actor's own row
    /// is writable. Side effects outside the graph must be replay-safe.
    fn animation_step(&mut self, _step: AgentGraphStep<'_>) {}
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion;
}

pub struct AgentUpdate<'a> {
    pub mover: &'a MoverComponent,
    pub motion_graph: Option<&'a engine_uaf::EvaluationGraph>,
    pub query: Option<&'a dyn engine_physics::PhysicsSceneQuery>,
    pub time: FrameTime,
    pub impact: f32,
    pub player: Option<crate::PlayerInput>,
}

/// Scene decisions contain intent only. The fixed-step Mover resolves the motion.
#[derive(Default)]
pub struct AgentMotion {
    pub input: engine_mover::MoverInputCmd,
    pub speeds: Option<(f32, f32)>,
    pub clip: Option<(&'static str, f32)>,
    pub dash: Option<engine_mover::DashMove>,
    pub teleport: Option<DVec3>,
}

struct ControllerJob<'a> {
    mover: &'a mut MoverComponent,
    behavior: &'a mut dyn AgentBehavior,
    output: &'a mut MovementResult,
    motion_bank: Option<&'a engine_uaf::MotionBank>,
    fixed: Option<&'a mut movement::FixedJob<'a>>,
}

struct MovementResult {
    npc_idx: usize,
    skeleton: AssetId,
    prediction: TrajectoryPrediction,
    impact_now: f32,
    impact_end: Option<f32>,
    active: bool,
    systems: engine_world::SystemActivity,
    pose_reset: bool,
    reset: bool,
    motion: AgentMotion,
    ground_offset: f32,
    fixed_targets: Option<std::ops::Range<usize>>,
}

pub struct NpcMoverSystem;

impl NpcMoverSystem {
    fn run(
        workers: &WorkerPool,
        jobs: &mut [ControllerJob<'_>],
        query: QueryView<'_>,
        time: FrameTime,
        player: Option<(EntityId, crate::PlayerInput)>,
    ) {
        // Partition serial behaviors (e.g., player/scripted controllers with `parallel_safe() == false`)
        // from parallel-safe crowd actors so one serial actor never forces all NPCs onto the game thread.
        let run_refs = |batch: &mut [&mut ControllerJob<'_>]| {
            for controller in batch.iter_mut() {
                controller.run(query, time, player);
            }
            batch.len()
        };
        if workers.total_slots() <= 1 || jobs.len() < 32 {
            for controller in jobs.iter_mut() {
                controller.run(query, time, player);
            }
            return;
        }
        let mut parallel_jobs = Vec::with_capacity(jobs.len());
        let mut serial_jobs = Vec::new();
        for job in jobs.iter_mut() {
            if !job.output.active || job.behavior.parallel_safe() {
                parallel_jobs.push(job);
            } else {
                serial_jobs.push(job);
            }
        }
        if parallel_jobs.len() >= 32 {
            let grain = parallel_jobs
                .len()
                .div_ceil(workers.total_slots() * 2)
                .max(16);
            workers.count_chunks_mut(&mut parallel_jobs, grain, run_refs);
        } else {
            run_refs(&mut parallel_jobs);
        }
        if !serial_jobs.is_empty() {
            run_refs(&mut serial_jobs);
        }
    }
}

pub type RespawnPolicy = Box<dyn Fn(EntityId, DVec3) -> Option<DVec3> + Send + Sync>;

/// CPU stages in milliseconds. The physics solve runs on a separate thread
/// and belongs to the previous submission. It overlaps game and render work.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTimings {
    pub physics_receive: f32,
    pub physics_solve: f32,
    pub physics_query_sync: f32,
    pub streaming: f32,
    /// Wall time of named scene waves including the ordered command commits.
    pub scene_systems: f32,
    pub movement: f32,
    pub animation: f32,
    pub migration: f32,
    pub extraction: f32,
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

/// Top-level 3-Thread + Aux-Thread Engine Orchestrator.
pub struct EngineRuntime {
    pub world: World,
    /// Optional player/authority origin for simulation independent of the editor view.
    pub simulation_origin: Option<DVec3>,
    /// Bypass worker scheduling for deterministic offline sampling.
    pub synchronous_streaming: bool,
    pub assets: Arc<AssetRegistry>,
    pub io: engine_jobs::io::IoPool,
    pub workers: Arc<WorkerPool>,
    pub render_workers: Arc<WorkerPool>,
    pub physics_thread: PhysicsThread,
    pub render_thread: RenderThread,
    pub render_config: RenderConfig,
    pub reconstruction: Reconstruction,
    /// Optional scene-authored dynamic prop respawn bounds (`None` = no automatic respawn).
    pub respawn_policy: Option<RespawnPolicy>,
    clock: EngineClock,
    agent_ids: Vec<EntityId>,
    agents: simulation::AgentSets,
    pub systems: Schedule,
    pub world_graph: WorldSystemGraph,
    contact_scratch: HashMap<EntityId, engine_physics::StepImpulses>,
    pub motion_bank: Option<Arc<MotionBank>>,
    pub shared_skeleton: Option<AssetHandle<SkeletonAsset>>,
    animation: AnimationScratch,
    pub(crate) locomotion_sets: HashMap<AssetId, (Arc<MotionBank>, TraitStack)>,
    /// Actual graph evaluations across simulation and presentation this frame.
    /// A fixed graph can contribute several ticks even without a visible skin.
    pub evaluated_poses: usize,
    pub uaf_stack: TraitStack,
    bodies: BodyBindings,
    last_physics_output: PhysicsOutputBuffer,
    single_step_consumed: bool,
    pub extraction_cache: ExtractionCache,
    prev_view_proj: Mat4,
    prev_camera_world_pos: DVec3,
    prev_stream_view: DVec3,
    last_foliage_pose: Vec<Mat4>,
    pub selected_entity: Option<EntityId>,
    /// Currently inspected chunk in the `gpui` World Partition Visualizer (`None` = closed, `Some(None)` = Persistent Layer, `Some(Some([gx,gz]))` = spatial chunk).
    pub inspected_chunk_target: Option<Option<[i32; 2]>>,
    cached_chunk_summary: Arc<[ChunkSummaryItem]>,
    pub day_cycle_enabled: bool,
    pub tour_enabled: bool,
    /// Use the scene's current follow view for extraction. External shots keep
    /// the supplied camera by default, including while blending back to follow.
    pub use_scene_camera: bool,
    pub hour_override: Option<f32>,
    pub viewport_extent: [u32; 2],
    pub camera_fly_speed: f32,
    pub environment_controls: engine_telemetry::EnvironmentControls,
    frame_timeline: engine_telemetry::FrameTimelineHistory,
    last_frame_instant: Option<Instant>,
    smoothed_wall_ms: f32,
}

/// Thread-safe initialized graphics device + swapchain created on the UI thread owning the native window.
/// Eliminates any need to send `!Send` `RawWindowHandle`/`RawDisplayHandle` values across threads.
pub struct PreparedSurface {
    device: Arc<VulkanDevice>,
    swapchain: VulkanSwapchain,
    reconstruction: Reconstruction,
}

impl EngineRuntime {
    pub fn new(cfg: EngineConfig, swapchain: Option<VulkanSwapchain>) -> Result<Self> {
        let enable_surface = swapchain.is_some();
        let (device, resolve) = Self::create_device(&cfg, enable_surface)?;
        Self::new_with_device(cfg, device, swapchain, resolve)
    }

    /// Create the device and presentation swapchain on the thread that owns `window_handle`/`display_handle`.
    /// The returned `PreparedSurface` is safely `Send` and can be handed to the engine game thread.
    pub fn prepare_surface(
        cfg: &EngineConfig,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        swapchain_config: SwapchainConfig,
    ) -> Result<PreparedSurface> {
        let (device, reconstruction) = Self::create_device(cfg, true)?;
        let swapchain = VulkanSwapchain::with_config(
            Arc::clone(&device),
            window_handle,
            display_handle,
            [cfg.width, cfg.height],
            swapchain_config,
        )?;
        Ok(PreparedSurface {
            device,
            swapchain,
            reconstruction,
        })
    }

    /// Finish runtime construction on the game thread from a `PreparedSurface` created on the UI thread.
    pub fn new_with_prepared_surface(cfg: EngineConfig, surface: PreparedSurface) -> Result<Self> {
        Self::new_with_device(
            cfg,
            surface.device,
            Some(surface.swapchain),
            surface.reconstruction,
        )
    }

    fn create_device(
        cfg: &EngineConfig,
        surface: bool,
    ) -> Result<(Arc<VulkanDevice>, Reconstruction)> {
        let _scope = cfg.trace.startup().span("Startup", "VulkanDevice");
        let output = [cfg.width.max(16), cfg.height.max(16)];
        let request = cfg.render.reconstruction;
        if request.mode != ReconstructionMode::Native {
            let open = || -> Result<_> {
                let factory = cfg
                    .reconstruction_factory
                    .ok_or_else(|| anyhow::anyhow!("no reconstruction provider installed"))?;
                let mut provider = factory(request)?;
                let device = VulkanDevice::with_extensions(
                    surface,
                    cfg.trace.clone(),
                    cfg.validation.clone(),
                    Some(provider.as_mut()),
                )?;
                let resolve =
                    Reconstruction::initialize(provider, device.clone(), request, output)?;
                Ok((device, resolve))
            };
            match open() {
                Ok((device, session)) => {
                    eprintln!(
                        "[Reconstruction] {} {:?} {}x{} -> {}x{}",
                        session.name().unwrap(),
                        request.quality,
                        session.input[0],
                        session.input[1],
                        output[0],
                        output[1]
                    );
                    return Ok((device, session));
                }
                Err(e) => eprintln!(
                    "[Reconstruction] {request:?} unavailable, using native TAA and configured denoisers: {e:#}"
                ),
            }
        }
        Ok((
            VulkanDevice::with_diagnostics(surface, cfg.trace.clone(), cfg.validation.clone())?,
            Reconstruction::native(output),
        ))
    }

    /// Create an interactive `EngineRuntime` bound to a live native `ViewportSurface` (`VulkanSwapchain`).
    pub fn new_with_surface(
        cfg: EngineConfig,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
    ) -> Result<Self> {
        let (device, resolve) = Self::create_device(&cfg, true)?;
        let swapchain = VulkanSwapchain::new(
            Arc::clone(&device),
            window_handle,
            display_handle,
            [cfg.width, cfg.height],
        )?;
        Self::new_with_device(cfg, device, Some(swapchain), resolve)
    }

    fn new_with_device(
        mut cfg: EngineConfig,
        device: Arc<VulkanDevice>,
        swapchain: Option<VulkanSwapchain>,
        reconstruction: Reconstruction,
    ) -> Result<Self> {
        cfg.render.reconstruction = reconstruction.request;
        let assets = AssetRegistry::new();
        // Dedicated Game WorkerPool & Render WorkerPool eliminate cross-stealing onto Vulkan CommandPools
        // when GT(N+1) UAF evaluation overlaps concurrently with RT(N) Secondary Command Buffer recording!
        let workers = Arc::new(WorkerPool::with_trace(
            "engine-game-worker",
            cfg.worker_threads,
            cfg.trace.clone(),
        ));
        let render_workers = Arc::new(WorkerPool::with_trace(
            "engine-render-worker",
            cfg.worker_threads.clamp(2, 6),
            cfg.trace.clone(),
        ));
        let io = engine_jobs::io::IoPool::new(cfg.streaming.io_workers, cfg.trace.clone())?;
        let mut world = World::new(cfg.streaming, cfg.world_arena_mib)?;
        world.set_io_pool(&io);
        if let Some(dir) = &cfg.dag_cache_dir {
            world.insert_resource(engine_render_core::static_scene::ReductionCache::new(dir));
        }
        world.insert_resource(SceneQueries::default());
        world.insert_resource(AnimationEvents::default());
        world.insert_resource(PhysicsFeedback::default());
        let physics_thread = PhysicsThread::with_trace(RapierBackend::new(), cfg.trace.clone())?;
        let render_thread = RenderThread::spawn(
            Arc::clone(&device),
            Arc::clone(&assets),
            Arc::clone(&render_workers),
            &cfg,
            swapchain,
            io.clone(),
            reconstruction.clone(),
        )?;

        let uaf_stack = TraitStack::default();

        Ok(Self {
            world,
            io,
            simulation_origin: None,
            synchronous_streaming: false,
            assets,
            workers,
            render_workers,
            physics_thread,
            render_thread,
            reconstruction,
            render_config: RenderConfig {
                options: cfg.render,
                ..Default::default()
            },
            respawn_policy: None,
            clock: EngineClock::default(),
            agent_ids: Vec::new(),
            agents: Default::default(),
            world_graph: WorldSystemGraph::default(),
            contact_scratch: Default::default(),
            systems: {
                let mut systems = Schedule::default();
                let motor = systems.add_write(simulation::advance_motors);
                systems.set_name(motor, "RotationMotor");
                systems.set_phase(motor, engine_world::Phase::FixedSimulation);
                systems.set_domain(motor, engine_world::SimulationDomain::Physics);
                systems
            },
            motion_bank: None,
            shared_skeleton: None,
            animation: AnimationScratch::default(),
            locomotion_sets: HashMap::new(),
            evaluated_poses: 0,
            uaf_stack,
            bodies: BodyBindings::default(),
            last_physics_output: PhysicsOutputBuffer::default(),
            single_step_consumed: false,
            extraction_cache: ExtractionCache::default(),
            prev_view_proj: Mat4::IDENTITY,
            prev_camera_world_pos: DVec3::ZERO,
            prev_stream_view: DVec3::ZERO,
            last_foliage_pose: Vec::new(),
            selected_entity: None,
            inspected_chunk_target: None,
            cached_chunk_summary: Arc::default(),
            day_cycle_enabled: true,
            tour_enabled: true,
            use_scene_camera: false,
            hour_override: None,
            viewport_extent: [cfg.width, cfg.height],
            camera_fly_speed: 24.0,
            environment_controls: engine_telemetry::EnvironmentControls::default(),
            frame_timeline: engine_telemetry::FrameTimelineHistory::default(),
            last_frame_instant: None,
            smoothed_wall_ms: 16.6,
        })
    }

    /// Wait until all pipelined RenderThread + RhiThread + GPU frames have completed.
    pub fn flush_gpu(&mut self) -> Result<()> {
        self.render_thread.flush()
    }

    /// Register immediately in authored order, including relative ordering
    /// with other bodies. Deferred scene edits use NpcAgent::enqueue.
    pub fn add_agent(&mut self, npc: NpcAgent) -> bool {
        let id = npc.entity;
        if !simulation::bind_agent(&mut self.world, npc, &mut self.agent_ids) {
            return false;
        }
        self.bodies.queue_spawn(id);
        true
    }

    pub fn register_physics_body(&mut self, spawn: PhysicsBodySpawn) {
        self.bodies.register(&mut self.world, spawn);
    }

    pub fn register_trigger_zone(&mut self, entity: EntityId, impulse: Vec3) {
        self.bodies.trigger(&mut self.world, entity, impulse);
    }

    pub fn physics_output(&self) -> &PhysicsOutputBuffer {
        &self.last_physics_output
    }

    pub fn lod_bucket_stats(&self) -> engine_world::LodBucketStats {
        self.agents.lod_buckets.stats()
    }

    pub fn set_lod_bucket_config(&mut self, config: engine_world::LodBucketConfig) {
        self.agents.lod_buckets.set_config(config);
    }
    /// Stable registration order for deterministic outputs. Each id still
    /// requires a generation check when the world is edited between ticks.
    pub fn agent_ids(&self) -> &[EntityId] {
        &self.agent_ids
    }
    pub fn npcs(&self) -> impl Iterator<Item = AgentView<'_>> {
        let mut activity = self.world.column_reader::<AgentActivity>();
        let mut movers = self.world.column_reader::<MoverComponent>();
        let mut poses = self.world.column_reader::<UafInstance>();
        self.agent_ids
            .iter()
            .enumerate()
            .filter_map(move |(slot, &id)| {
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
        (self.agent_ids.get(slot) == Some(&id)).then_some(())?;
        Some(AgentView {
            entity: id,
            mover: self.world.component(id)?,
            uaf: self.world.component(id)?,
        })
    }
    pub fn frame_time(&self) -> FrameTime {
        self.clock.current()
    }

    /// Execute one full end-to-end engine tick across GT -> Physics -> Workers -> RT -> RHI!
    pub fn step_frame(
        &mut self,
        camera: CameraSnapshot,
        input: FrameInput,
        readback_rgba: bool,
        bridge: Option<&mut EngineBridgeEnd>,
        celestial_phase: &str,
    ) -> Result<FrameOutcome> {
        let gt_start = Instant::now();
        self.validate_systems()?;
        let time = self.clock.advance(input);
        self.workers.set_frame_index(time.frame_id);
        let trace = self.workers.trace.clone();
        let tr = trace.frame(time.frame_id);
        let _game = tr.span("Frame", "Game");
        tr.step(time.steps.last_step).mark(
            "Clock",
            "FramePlan",
            &[("steps", u64::from(time.steps.count))],
        );
        let ctx = SystemContext {
            time,
            step_id: None,
            simulation_origin: self
                .simulation_origin
                .or_else(|| {
                    let actor = self.world.resource::<crate::SceneControls>()?.actor;
                    self.world
                        .component::<MoverComponent>(actor)
                        .map(|m| m.state.position)
                })
                .unwrap_or(camera.world_pos),
        };
        let recycled_physics = self.physics_thread.take_recycled_input();
        let mut frame = Frame::new(ctx, &camera, recycled_physics);
        self.run_world(&mut frame)?;
        if let Some(controls) = self.world.resource_mut::<crate::SceneControls>() {
            controls.finish_frame(time.input.dt() > 0.);
        }
        let snapshot = frame
            .snapshot
            .take()
            .ok_or_else(|| anyhow::anyhow!("ExtractSnapshot did not publish a frame"))?;
        let stream_stats = &frame.stream;
        let query_stamp = frame.query_stamp;
        let simulation_stamp = frame.simulation_stamp;
        if tr.enabled() {
            if let Some(q) = query_stamp {
                tr.step(q.steps.last_step).mark(
                    "Physics",
                    "QueryReady",
                    &[("source_frame", q.frame_id)],
                );
            }
            if let Some(sim) = simulation_stamp {
                tr.step(sim.steps.last_step).mark(
                    "Physics",
                    "Consume",
                    &[("source_frame", sim.submission_frame)],
                );
            }
            tr.mark(
                "World",
                "Streaming",
                &[
                    ("active", stream_stats.active_chunks.into()),
                    ("physics", stream_stats.physics_chunks.into()),
                    ("animation", stream_stats.animation_chunks.into()),
                    ("mover", stream_stats.mover_chunks.into()),
                    ("ai", stream_stats.ai_chunks.into()),
                    ("dormant", stream_stats.dormant_chunks.into()),
                    ("proxy", stream_stats.proxy_chunks.into()),
                    ("deferred", stream_stats.deferred_transitions.into()),
                ],
            );
        }
        let rendered_view = (snapshot.camera.world_pos, snapshot.camera.target);
        let active_lights = snapshot.scene.lights.len() as u32;
        let gt_ms = gt_start.elapsed().as_secs_f32() * 1000.0;

        // Readback waits for this frame. Interactive frames can overlap the renderer.
        let (metrics, rgba8) =
            self.render_thread
                .render_frame(snapshot, self.render_config, readback_rgba)?;

        let outcome = FrameOutcome {
            rendered_view,
            time,
            query_stamp,
            simulation_stamp,
            timings: frame.timings,
            metrics,
            gt_ms,
            rgba8,
            contacts_this_frame: frame.contacts,
        };
        if let Some(bridge) = bridge {
            self.publish_telemetry(bridge, &frame, &outcome, active_lights, celestial_phase);
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod controller_tests {
    use super::*;
    use std::thread;

    struct MoveOnce {
        parallel: bool,
        caller: thread::ThreadId,
        expect_worker: bool,
    }
    impl AgentBehavior for MoveOnce {
        fn parallel_safe(&self) -> bool {
            self.parallel
        }
        /// Low-rate planning for actors outside simulation. This callback has no
        /// mutable access to the Mover or to physics.
        fn background(&mut self, _feet: DVec3, _elapsed_s: f32, _dt: f32) {}
        fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
            assert_eq!(thread::current().id() != self.caller, self.expect_worker);
            AgentMotion {
                teleport: Some(agent.mover.state.position + DVec3::X * f64::from(agent.impact)),
                ..Default::default()
            }
        }
    }

    #[test]
    fn paired_checkpoint_restores_both_components_or_neither() {
        let id = EntityId::new(3, 1);
        let mut mover = MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY);
        let mut uaf = UafInstance::new(id, 1, 0., false);
        let checkpoint = AgentView {
            entity: id,
            mover: &mover,
            uaf: &uaf,
        }
        .checkpoint();
        mover.teleport(DVec3::Y);
        uaf.current_sample = 42;
        uaf.entity = EntityId::new(3, 2);
        assert!(!checkpoint.restore(&mut mover, &mut uaf));
        assert_eq!(mover.state.position, DVec3::Y);
        assert_eq!(uaf.current_sample, 42);
        uaf.entity = id;
        assert!(checkpoint.restore(&mut mover, &mut uaf));
        assert_eq!(mover.state.position, DVec3::ZERO);
        assert_eq!(uaf.current_sample, 0);
    }

    #[test]
    fn controller_batch_preserves_actor_order_and_honors_serial_behaviors() {
        let pool = WorkerPool::new("controllers-test", 2);
        let simulate = |all_safe: bool| {
            let mut actors: Vec<_> = (0..128)
                .map(|i| {
                    let entity = EntityId::new(i, 1);
                    NpcAgent {
                        entity,
                        mover: MoverComponent::new(entity, DVec3::ZERO, Quat::IDENTITY),
                        uaf: UafInstance::new(entity, 1, 0., false),
                        mesh_root_rot: Quat::IDENTITY,
                        behavior: Box::new(MoveOnce {
                            parallel: all_safe || i != 1,
                            caller: thread::current().id(),
                            expect_worker: all_safe || i != 1,
                        }),
                        warp_targets: Vec::new(),
                    }
                })
                .collect();
            let mut outputs: Vec<_> = (0..actors.len())
                .map(|npc_idx| MovementResult {
                    npc_idx,
                    skeleton: AssetId::INVALID,
                    prediction: TrajectoryPrediction::default(),
                    impact_now: npc_idx as f32,
                    impact_end: None,
                    active: npc_idx % 5 != 0,
                    systems: engine_world::SystemActivity::ALL,
                    pose_reset: false,
                    reset: false,
                    motion: AgentMotion::default(),
                    ground_offset: 0.,
                    fixed_targets: None,
                })
                .collect();
            let mut jobs: Vec<_> = actors
                .iter_mut()
                .zip(&mut outputs)
                .map(|(a, output)| ControllerJob {
                    mover: &mut a.mover,
                    behavior: a.behavior.as_mut(),
                    motion_bank: None,
                    fixed: None,
                    output,
                })
                .collect();
            NpcMoverSystem::run(
                &pool,
                &mut jobs,
                engine_physics::QueryWorld::default().view(),
                EngineClock::default().advance(FrameInput::BENCHMARK),
                None,
            );
            jobs.into_iter()
                .map(|j| {
                    assert_eq!(j.output.reset, j.output.active);
                    (
                        j.mover.entity,
                        j.mover.state.position,
                        j.output.motion.teleport,
                    )
                })
                .collect::<Vec<_>>()
        };
        let serial = simulate(false);
        assert_eq!(serial[1].1, DVec3::X);
        assert_eq!(serial[5].2, None);
        assert_eq!(serial, simulate(true));
    }
}
