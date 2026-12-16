mod animation;
mod frame;
mod graph;
mod movement;
mod physics;
use crate::render_thread::{RenderThread, RenderThreadMetrics};
use crate::simulation::{self, AgentActivity, BodyBindings};
use crate::telemetry::{
    ChunkEntityEntry, ChunkInspectorSnapshot, ChunkSummaryItem, EngineBridgeEnd, TelemetrySnapshot,
    UiCommand,
};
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
use engine_rhi_vulkan::{VulkanDevice, VulkanSwapchain};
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
    events: Vec<(EntityId, engine_uaf::AnimationNotify)>,
    physical: HashMap<EntityId, crate::physical::PhysicalPose>,
    binding_tick: u64,
    inputs: Vec<ActorInput>,
    selection: Vec<EntityId>,
    movement: Vec<MovementResult>,
    warps: Vec<WarpTarget>,
    children: Vec<EntityId>,
    current: SkinSlices,
    previous: SkinSlices,
    palette_capacity: usize,
    rigs: HashMap<AssetId, RigBinding>,
    revision: u64,
}

fn pose_interval(projected_height: f32, critical: bool) -> f32 {
    if critical || projected_height > 48.0 {
        0.0
    } else if projected_height > 20.0 {
        1.0 / 30.0
    } else {
        1.0 / 15.0
    }
}

/// Constant angular velocity around a fixed axis.
pub struct RotationMotor {
    pub entity: EntityId,
    pub center: DVec3,
    pub axis: Vec3,
    pub base_rot: Quat,
    pub omega: f32,
    pub angle: f32,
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
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion;
}

pub struct AgentUpdate<'a> {
    pub mover: &'a MoverComponent,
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
    motion_graph: Option<&'a engine_uaf::AnimationGraph>,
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
        // Only disjoint character state is mutable. Every job borrows the same query tree.
        let run = |batch: &mut [ControllerJob<'_>]| {
            for controller in batch.iter_mut().filter(|job| job.output.active) {
                let job = &mut *controller.output;
                let mover = &mut *controller.mover;
                if job.reset {
                    mover.reset_frame();
                }
                if time.input.dt() == 0. {
                    mover.events = Default::default();
                    continue;
                }
                let player_input = player
                    .filter(|(actor, _)| *actor == mover.entity)
                    .map(|(_, p)| p);
                if job.systems.ai || player_input.is_some() {
                    job.motion = controller.behavior.update(AgentUpdate {
                        mover,
                        query: Some(&query),
                        time,
                        impact: job.impact_now,
                        player: player_input,
                    });
                }
                if let Some(feet) = job.motion.teleport {
                    mover.teleport(feet);
                    // The new cell may not be resident until the next streaming
                    // commit. Never integrate gravity against the old query area.
                    job.reset = true;
                    continue;
                }
                if let Some((walk, run)) = job.motion.speeds {
                    mover.set_speeds(walk, run);
                }
                if let Some(dash) = job.motion.dash.take() {
                    mover.queue_layered_move(Box::new(dash));
                }
                job.prediction = mover.simulate_with_motion(
                    &job.motion.input,
                    Some(query),
                    time.steps,
                    controller
                        .motion_graph
                        .map(|g| g as &dyn engine_mover::TraversalMotion),
                );
                let pos = mover.state.position;
                job.ground_offset = mover
                    .state
                    .grounded
                    .then(|| query.support(pos, 0.28, 0.35, mover.entity))
                    .flatten()
                    .map_or(0., |h| (h.point.y - pos.y).clamp(-0.35, 0.35) as f32);
            }
            batch.len()
        };
        let grain = jobs.len().div_ceil(workers.total_slots() * 2).max(16);
        if jobs.len() >= 64
            && workers.total_slots() > 1
            && jobs
                .iter()
                .all(|j| !j.output.active || j.behavior.parallel_safe())
        {
            workers.count_chunks_mut(jobs, grain, run);
        } else {
            run(jobs);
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
    pub evaluated_poses: usize,
    pub uaf_stack: TraitStack,
    bodies: BodyBindings,
    last_physics_output: PhysicsOutputBuffer,
    pub extraction_cache: ExtractionCache,
    prev_view_proj: Mat4,
    prev_camera_world_pos: DVec3,
    prev_stream_view: DVec3,
    last_foliage_pose: Vec<Mat4>,
    pub selected_entity: Option<EntityId>,
    /// Currently inspected chunk in the `gpui` World Partition Visualizer (`None` = closed, `Some(None)` = Persistent Layer, `Some(Some([gx,gz]))` = spatial chunk).
    pub inspected_chunk_target: Option<Option<[i32; 2]>>,
    cached_chunk_summary: Vec<ChunkSummaryItem>,
    pub day_cycle_enabled: bool,
    pub tour_enabled: bool,
    /// Use the scene's current follow view for extraction. External shots keep
    /// the supplied camera by default, including while blending back to follow.
    pub use_scene_camera: bool,
    pub hour_override: Option<f32>,
    pub viewport_extent: [u32; 2],
    pub camera_fly_speed: f32,
    pub console_log: Vec<String>,
    last_frame_instant: Option<Instant>,
    smoothed_wall_ms: f32,
}

impl EngineRuntime {
    pub fn new(cfg: EngineConfig, swapchain: Option<VulkanSwapchain>) -> Result<Self> {
        let enable_surface = swapchain.is_some();
        let (device, resolve) = Self::create_device(&cfg, enable_surface)?;
        Self::new_with_device(cfg, device, swapchain, resolve)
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

        let gpu_name = render_thread.device_name.clone();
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
            extraction_cache: ExtractionCache::default(),
            prev_view_proj: Mat4::IDENTITY,
            prev_camera_world_pos: DVec3::ZERO,
            prev_stream_view: DVec3::ZERO,
            last_foliage_pose: Vec::new(),
            selected_entity: None,
            inspected_chunk_target: None,
            cached_chunk_summary: Vec::new(),
            day_cycle_enabled: true,
            tour_enabled: true,
            use_scene_camera: false,
            hour_override: None,
            viewport_extent: [cfg.width, cfg.height],
            camera_fly_speed: 24.0,
            console_log: vec![format!("Engine initialized on {gpu_name}")],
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

    pub fn drain_ui_commands(&mut self, bridge: &mut EngineBridgeEnd) -> bool {
        while let Ok(cmd) = bridge.cmd_rx.try_recv() {
            match cmd {
                UiCommand::Shutdown => return false,
                UiCommand::SelectEntity(e) => self.selected_entity = e,
                UiCommand::InspectChunk(c) => {
                    self.inspected_chunk_target = c.map(Some);
                }
                UiCommand::InspectPersistentLayer => {
                    self.inspected_chunk_target = Some(None);
                }
                UiCommand::SetGpuProfile(n, mode) => {
                    self.render_thread.gpu_profiler.configure(n, mode)
                }
                UiCommand::SetShadowsEnabled(v) => self.render_config.enable_shadows = v,
                UiCommand::SetDenoiseMode(m) => self.render_config.options.denoise = m,
                UiCommand::SetTaaEnabled(v) => self.render_config.enable_taa = v,
                UiCommand::SetDayCycleEnabled(v) => {
                    self.day_cycle_enabled = v;
                    if v {
                        self.hour_override = None;
                    }
                }
                UiCommand::SetHourOfDay(h) => self.hour_override = Some(h.rem_euclid(24.0)),
                UiCommand::ExecuteConsole(line) => {
                    self.execute_console(&line);
                }
                UiCommand::SetViewportExtent(ext) => {
                    if ext[0] > 0 && ext[1] > 0 {
                        self.viewport_extent = ext;
                        self.render_thread.resize_swapchain(ext);
                    }
                }
            }
        }
        true
    }

    fn execute_console(&mut self, line: &str) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["denoise", "off"] => {
                self.render_config.options.denoise = engine_render_core::DenoiseMode::Off;
                self.console_log.push("denoise -> off".into());
            }
            ["denoise", "relax"] => {
                self.render_config.options.denoise = engine_render_core::DenoiseMode::RelaxAtrous;
                self.console_log.push("denoise -> relax".into());
            }
            ["shadows", "off"] => {
                self.render_config.enable_shadows = false;
                self.console_log.push("shadows -> off".into());
            }
            ["shadows", "on"] => {
                self.render_config.enable_shadows = true;
                self.console_log.push("shadows -> on".into());
            }
            ["time", h] => {
                if let Ok(val) = h.parse::<f32>() {
                    self.hour_override = Some(val.rem_euclid(24.0));
                    self.console_log.push(format!("time of day -> {:.2}", val));
                }
            }
            _ => {
                self.console_log.push(format!("cmd: {line}"));
            }
        }
        if self.console_log.len() > 24 {
            self.console_log.remove(0);
        }
    }

    pub fn physics_output(&self) -> &PhysicsOutputBuffer {
        &self.last_physics_output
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
        mut bridge: Option<&mut EngineBridgeEnd>,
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
        let mut frame = Frame::new(ctx, &camera);
        self.run_world(&mut frame)?;
        if let Some(controls) = self.world.resource_mut::<crate::SceneControls>() {
            controls.finish_frame(time.input.dt() > 0.);
        }
        let Frame {
            timings,
            stream: stream_stats,
            active: active_npc_count,
            contacts,
            query_stamp,
            simulation_stamp,
            snapshot,
            ..
        } = frame;
        let snapshot =
            snapshot.ok_or_else(|| anyhow::anyhow!("ExtractSnapshot did not publish a frame"))?;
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

        // 8. Dispatch immutable RenderSnapshot to dedicated Render Thread -> RHI Thread -> GPU
        //    In interactive / benchmark mode (`!readback_rgba`), this returns immediately after
        //    harvesting Frame N-1's RT reply, so GT(N+1) runs in parallel with RT(N) & GPU(N-1)!
        let (metrics, rgba8) =
            self.render_thread
                .render_frame(snapshot, self.render_config, readback_rgba)?;

        let now = Instant::now();
        if let Some(prev) = self.last_frame_instant.replace(now) {
            let wall_ms = (prev.elapsed().as_secs_f32() * 1000.0).clamp(0.5, 250.0);
            self.smoothed_wall_ms = self.smoothed_wall_ms * 0.85 + wall_ms * 0.15;
        }

        // 9. Publish wait-free TripleBuffer TelemetrySnapshot to gpui UI if attached
        if let Some(ref mut br) = bridge {
            // Refresh the full World Partition grid summary every 4 frames or on chunk transition
            if self.cached_chunk_summary.is_empty()
                || time.frame_id.is_multiple_of(4)
                || stream_stats.chunks_loaded_this_frame > 0
                || stream_stats.chunks_unloaded_this_frame > 0
            {
                self.cached_chunk_summary = self
                    .world
                    .chunk_grid_summary()
                    .into_iter()
                    .map(|(coord, res, entity_count, block_count)| ChunkSummaryItem {
                        coord: [coord.x, coord.z],
                        residency: res as u8,
                        entity_count,
                        block_count,
                    })
                    .collect();
            }
            let cam_cc = self.world.chunk_coord_for_pos(rendered_view.0);
            let inspected_chunk = self.build_inspected_chunk_snapshot();
            let slot = br.telemetry_tx.write_slot_mut();
            let frame_ms = self.smoothed_wall_ms.max(0.1);
            *slot = TelemetrySnapshot {
                time,
                query_stamp,
                simulation_stamp,
                fps: 1000.0 / frame_ms,
                gt_ms,
                rt_ms: metrics.rt_ms,
                rhi_ms: metrics.rhi.last_submit_ms,
                gpu_profile: self.render_thread.gpu_profiler.latest(),
                gpu_memory: metrics.gpu_memory,
                phys_ms: self.last_physics_output.step_ms,
                cpu_blocks_used: self.world.arena().used_blocks_count(),
                cpu_blocks_total: self.world.arena().total_blocks(),
                active_chunks: stream_stats.active_chunks,
                dormant_chunks: stream_stats.dormant_chunks,
                proxy_chunks: stream_stats.proxy_chunks,
                proxy_horizon_m: stream_stats.proxy_horizon_m,
                unloaded_chunks: stream_stats.unloaded_blueprints,
                chunk_size_m: self.world.config().chunk_size_m,
                camera_chunk: [cam_cc.x, cam_cc.z],
                camera_world_pos: rendered_view.0.to_array(),
                persistent_entities: self.world.persistent_entity_count(),
                total_entities: stream_stats.total_entities,
                migrations_this_frame: self.world.last_streaming_stats.migrations_this_frame,
                svt_tiles_resident: metrics.gpu_stream.svt_tiles_resident,
                svt_tiles_uploaded: metrics.gpu_stream.svt_tiles_uploaded_this_frame,
                active_lights,
                active_npcs: active_npc_count,
                active_physics_bodies: self.last_physics_output.active_body_count,
                rdg_executed_passes: metrics.rdg.executed_passes as u32,
                rdg_culled_passes: metrics.rdg.culled_dead_passes as u32,
                secondary_cmdbufs: metrics.rhi.secondary_cmdbufs_executed,
                hour_of_day: camera.hour_of_day,
                celestial_phase: celestial_phase.to_owned(),
                gpu_name: self.render_thread.device_name.clone(),
                tour_enabled: self.tour_enabled,
                scene_hints: self
                    .world
                    .resource::<crate::SceneControls>()
                    .map(|c| c.hints),
                scene_status: self
                    .world
                    .resource::<crate::SceneControls>()
                    .map(|c| c.status),
                camera_fly_speed: self.camera_fly_speed,
                chunks: self.cached_chunk_summary.clone(),
                inspected_chunk,
                selected_entity: self.selected_entity,
                selected_details: self.describe_selected_entity(),
                console_log: self.console_log.clone(),
            };
            br.telemetry_tx.publish();
        }

        Ok(FrameOutcome {
            rendered_view,
            time,
            query_stamp,
            simulation_stamp,
            timings,
            metrics,
            gt_ms,
            rgba8,
            contacts_this_frame: contacts,
        })
    }

    fn format_tags_short(&self, id: EntityId, tags: EntityTags) -> String {
        let mut parts: Vec<&'static str> = Vec::with_capacity(6);
        if tags.contains(EntityTags::PROXY_LAYER) {
            parts.push("PROXY");
        }
        if tags.contains(EntityTags::VOXEL_FOLIAGE) {
            parts.push("VOX");
        } else if tags.contains(EntityTags::WIND_ANIMATED) {
            parts.push("SKEL-FOL");
        }
        if tags.contains(EntityTags::UAF_ACTIVE)
            || self
                .world
                .component::<engine_world::SkeletonComponent>(id)
                .is_some()
        {
            parts.push("UAF");
        }
        if tags.contains(EntityTags::PHYSICS_ACTIVE) || tags.contains(EntityTags::DYNAMIC_BODY) {
            parts.push("PHYS");
        }
        if tags.contains(EntityTags::LIGHT) {
            parts.push("LIGHT");
        }
        if self
            .world
            .component::<engine_world::ClusterGeometryComponent>(id)
            .is_some_and(|c| c.mode == engine_world::GeometryMode::ClusterLod)
        {
            parts.push("DAG");
        }
        if parts.is_empty() {
            "STATIC".to_owned()
        } else {
            parts.join("·")
        }
    }

    fn build_inspected_chunk_snapshot(&self) -> Option<ChunkInspectorSnapshot> {
        let target = self.inspected_chunk_target?;
        let (coord_ivec, coord_arr, is_persistent) = match target {
            Some([gx, gz]) => (Some(glam::IVec3::new(gx, 0, gz)), [gx, gz], false),
            None => (None, [0, 0], true),
        };
        let (residency, block_count, total_entities, rows) =
            self.world.inspect_chunk_entities(coord_ivec, 160);
        let entities = rows
            .into_iter()
            .map(|(row, wpos, name)| ChunkEntityEntry {
                id: row.id,
                name,
                tags_summary: self.format_tags_short(row.id, row.tags),
                world_pos: wpos.to_array(),
                has_mesh: self
                    .world
                    .component::<engine_world::MeshComponent>(row.id)
                    .is_some()
                    || self
                        .world
                        .component::<engine_world::AssemblyComponent>(row.id)
                        .is_some(),
                has_physics: row.tags.contains(EntityTags::PHYSICS_ACTIVE)
                    || row.tags.contains(EntityTags::PHYSICS_CAPABLE),
                has_skeleton: self
                    .world
                    .component::<engine_world::SkeletonComponent>(row.id)
                    .is_some()
                    || row.tags.contains(EntityTags::WIND_ANIMATED),
                is_light: row.tags.contains(EntityTags::LIGHT),
                is_proxy: row.tags.contains(EntityTags::PROXY_LAYER),
            })
            .collect();
        Some(ChunkInspectorSnapshot {
            coord: coord_arr,
            is_persistent,
            residency: residency as u8,
            block_count,
            total_entities,
            entities,
        })
    }

    fn describe_selected_entity(&self) -> Vec<String> {
        let Some(id) = self.selected_entity else {
            return vec!["Click any entity in a chunk to inspect".into()];
        };
        let mut lines = Vec::new();
        if let Some(name) = self.world.name(id) {
            lines.push(format!("Entity: {name} (#{}:g{})", id.index, id.generation));
        }
        if let Some(pos) = self.world.world_position(id) {
            lines.push(format!(
                "WorldPos: ({:.2}, {:.2}, {:.2})",
                pos.x, pos.y, pos.z
            ));
        }
        if let Some(loc) = self.world.location(id) {
            if loc.persistent {
                lines.push(format!(
                    "Layer: Persistent | Block#{} Row#{}",
                    loc.block_id.0, loc.row_index
                ));
            } else {
                lines.push(format!(
                    "Chunk: ({}, {}) | Block#{} Row#{}",
                    loc.chunk_coord.x, loc.chunk_coord.z, loc.block_id.0, loc.row_index
                ));
            }
        }
        if let Some(row) = self.world.get_row(id) {
            lines.push(format!(
                "Tags: {} ({:#x})",
                self.format_tags_short(row.id, row.tags),
                row.tags.0
            ));
            lines.push(format!(
                "Scale: ({:.2}, {:.2}, {:.2}) | BoundsR: {:.1}m",
                row.transform.scl().x,
                row.transform.scl().y,
                row.transform.scl().z,
                row.bounds[3]
            ));
            lines.push(format!(
                "Mesh: {:#x} | Mat: {:#x}",
                self.world
                    .component::<engine_world::MeshComponent>(id)
                    .map_or(0, |v| v.0.0),
                self.world
                    .component::<engine_world::MaterialComponent>(id)
                    .map_or(0, |v| v.0.0)
            ));
        }
        lines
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
                            expect_worker: all_safe,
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
                })
                .collect();
            let mut jobs: Vec<_> = actors
                .iter_mut()
                .zip(&mut outputs)
                .map(|(a, output)| ControllerJob {
                    mover: &mut a.mover,
                    behavior: a.behavior.as_mut(),
                    motion_graph: None,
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
