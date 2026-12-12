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
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_jobs::WorkerPool;
use engine_mover::{MoverComponent, TrajectoryPrediction};
use engine_physics::{
    PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsThread, RapierBackend,
};
use engine_render_core::{
    CameraSnapshot, RenderConfig,
    snapshot::{
        ExtractionCache, SkinLookup, SkinSlices, extract_snapshot_cached, foliage_wind_variant,
    },
};
use engine_rhi_vulkan::{VulkanDevice, VulkanSwapchain};
use engine_uaf::{
    MotionBank, MotionWarpingTrait, PhysicsAnimFeedback, PoseJob, SkeletonBankBinding, TraitStack,
    UafEvalContext, UafInstance, WarpTarget, evaluate_pose_jobs,
};
use engine_world::{Phase, Schedule, StreamingConfig, SystemContext, World};
use glam::{DVec3, Mat4, Quat, Vec3};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub pipeline: fn() -> engine_render_core::ModularRenderPipeline,
    pub render: engine_render_core::modules::RenderOptions,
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
            pipeline: crate::render_thread::build_default_modular_pipeline,
            render: Default::default(),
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

/// The Mover owns the root. Physics receives only a kinematic collision proxy.
pub struct NpcAgent {
    pub entity: EntityId,
    pub mover: MoverComponent,
    pub uaf: UafInstance,
    pub mesh_root_rot: Quat,
    pub behavior: Box<dyn AgentBehavior>,
    pub warp_targets: Vec<WarpTarget>,
}

struct RigBinding {
    skeleton: Arc<SkeletonAsset>,
    bank: Arc<MotionBank>,
    binding: SkeletonBankBinding,
}

struct ActorInput {
    index: usize,
    skeleton: AssetId,
    prediction: TrajectoryPrediction,
    physics: PhysicsAnimFeedback,
    targets: std::ops::Range<usize>,
    interval: f32,
    reset: bool,
}

#[derive(Default)]
struct AnimationScratch {
    physical: HashMap<EntityId, crate::physical::PhysicalPose>,
    binding_tick: u64,
    contact_impulses: HashMap<EntityId, f32>,
    inputs: Vec<ActorInput>,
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
    pub elapsed_s: f32,
    pub dt: f32,
    pub impact: f32,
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
    npc_idx: usize,
    npc: &'a mut NpcAgent,
    skeleton: AssetId,
    bank: Option<&'a MotionBank>,
    prediction: TrajectoryPrediction,
    impact_now: f32,
    active: bool,
    reset: bool,
    motion: AgentMotion,
    ground_offset: f32,
}

pub struct NpcMoverSystem;

impl NpcMoverSystem {
    fn run(
        workers: &WorkerPool,
        jobs: &mut [ControllerJob<'_>],
        query: Option<&dyn engine_physics::PhysicsSceneQuery>,
        elapsed_s: f32,
        dt: f32,
    ) {
        // Only disjoint character state is mutable. Every job reads the same query snapshot.
        let run = |batch: &mut [ControllerJob<'_>]| {
            for job in batch.iter_mut().filter(|job| job.active) {
                let npc = &mut job.npc;
                if job.reset {
                    npc.mover.reset_frame();
                }
                let old_style = npc.uaf.desired_clip_range.clone();
                job.motion = npc.behavior.update(AgentUpdate {
                    mover: &npc.mover,
                    query,
                    elapsed_s,
                    dt,
                    impact: job.impact_now,
                });
                if let Some(feet) = job.motion.teleport {
                    npc.mover.teleport(feet);
                }
                if let Some((walk, run)) = job.motion.speeds {
                    npc.mover.set_speeds(walk, run);
                }
                if let Some(dash) = job.motion.dash.take() {
                    npc.mover.queue_layered_move(Box::new(dash));
                }
                job.prediction = npc.mover.simulate_frame(&job.motion.input, query, dt);
                let velocity = npc.mover.state.velocity;
                let speed = Vec3::new(velocity.x, 0., velocity.z).length();
                if let Some(bank) = job.bank {
                    let (style, natural) = job
                        .motion
                        .clip
                        .unwrap_or_else(|| bank.graph.locomotion(speed));
                    npc.uaf.desired_clip_range = bank.sample_range_by_prefix(style);
                    npc.uaf.playback_speed = if style == "idle" {
                        1.
                    } else {
                        (speed / natural.max(0.4)).clamp(0.70, 1.65)
                    };
                }
                job.reset |=
                    job.motion.teleport.is_some() || old_style != npc.uaf.desired_clip_range;
                let pos = npc.mover.state.position;
                job.ground_offset = query
                    .filter(|_| npc.mover.state.grounded)
                    .and_then(|q| q.support(pos, 0.28, 0.35, npc.entity))
                    .map_or(0., |h| (h.point.y - pos.y).clamp(-0.35, 0.35) as f32);
            }
            batch.len()
        };
        let grain = jobs.len().div_ceil(workers.total_slots() * 2).max(16);
        if jobs.len() >= 64
            && workers.total_slots() > 1
            && jobs
                .iter()
                .all(|j| !j.active || j.npc.behavior.parallel_safe())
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
    pub physics_query_clone: f32,
    pub streaming: f32,
    pub movement: f32,
    pub animation: f32,
    pub migration: f32,
    pub extraction: f32,
}

pub struct FrameOutcome {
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
    pub workers: Arc<WorkerPool>,
    pub render_workers: Arc<WorkerPool>,
    pub physics_thread: PhysicsThread,
    pub render_thread: RenderThread,
    pub render_config: RenderConfig,
    /// Optional scene-authored dynamic prop respawn bounds (`None` = no automatic respawn).
    pub respawn_policy: Option<RespawnPolicy>,
    pub frame_index: u64,
    pub elapsed_s: f32,
    pub(crate) npcs: Vec<NpcAgent>,
    agents: simulation::AgentSets,
    pub systems: Schedule,
    fixed_clock: FixedClock,
    pub motion_bank: Option<Arc<MotionBank>>,
    pub shared_skeleton: Option<AssetHandle<SkeletonAsset>>,
    animation: AnimationScratch,
    pub(crate) locomotion_sets: HashMap<AssetId, (Arc<MotionBank>, TraitStack)>,
    pub evaluated_poses: usize,
    pub uaf_stack: TraitStack,
    bodies: BodyBindings,
    last_physics_output: PhysicsOutputBuffer,
    pub extraction_cache: ExtractionCache,
    prev_world_models: HashMap<EntityId, (DVec3, Mat4)>,
    prev_view_proj: Mat4,
    prev_camera_world_pos: DVec3,
    last_foliage_pose: Vec<Mat4>,
    pub selected_entity: Option<EntityId>,
    /// Currently inspected chunk in the `gpui` World Partition Visualizer (`None` = closed, `Some(None)` = Persistent Layer, `Some(Some([gx,gz]))` = spatial chunk).
    pub inspected_chunk_target: Option<Option<[i32; 2]>>,
    cached_chunk_summary: Vec<ChunkSummaryItem>,
    pub day_cycle_enabled: bool,
    pub tour_enabled: bool,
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
        let device = VulkanDevice::new(enable_surface)?;
        Self::new_with_device(cfg, device, swapchain)
    }

    /// Create an interactive `EngineRuntime` bound to a live native `ViewportSurface` (`VulkanSwapchain`).
    pub fn new_with_surface(
        cfg: EngineConfig,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
    ) -> Result<Self> {
        let device = VulkanDevice::new(true)?;
        let swapchain = VulkanSwapchain::new(
            Arc::clone(&device),
            window_handle,
            display_handle,
            [cfg.width, cfg.height],
        )?;
        Self::new_with_device(cfg, device, Some(swapchain))
    }

    fn new_with_device(
        cfg: EngineConfig,
        device: Arc<VulkanDevice>,
        swapchain: Option<VulkanSwapchain>,
    ) -> Result<Self> {
        let assets = AssetRegistry::new();
        // Dedicated Game WorkerPool & Render WorkerPool eliminate cross-stealing onto Vulkan CommandPools
        // when GT(N+1) UAF evaluation overlaps concurrently with RT(N) Secondary Command Buffer recording!
        let workers = Arc::new(WorkerPool::new("engine-game-worker", cfg.worker_threads));
        let render_workers = Arc::new(WorkerPool::new(
            "engine-render-worker",
            cfg.worker_threads.clamp(2, 6),
        ));
        let world = World::new(cfg.streaming, cfg.world_arena_mib)?;
        let physics_thread = PhysicsThread::spawn(RapierBackend::new())?;
        let render_thread = RenderThread::spawn(
            Arc::clone(&device),
            Arc::clone(&assets),
            Arc::clone(&render_workers),
            [cfg.width, cfg.height],
            cfg.pipeline,
            swapchain,
            cfg.dag_cache_dir.clone(),
        )?;

        let uaf_stack = TraitStack::default_locomotion(MotionWarpingTrait::default());

        let gpu_name = render_thread.device_name.clone();
        Ok(Self {
            world,
            simulation_origin: None,
            synchronous_streaming: false,
            assets,
            workers,
            render_workers,
            physics_thread,
            render_thread,
            render_config: RenderConfig {
                options: cfg.render,
                ..Default::default()
            },
            respawn_policy: None,
            frame_index: 0,
            elapsed_s: 0.0,
            npcs: Vec::new(),
            agents: Default::default(),
            fixed_clock: FixedClock::default(),
            systems: {
                let mut systems = Schedule::default();
                systems.add_write(simulation::advance_motors);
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
            prev_world_models: HashMap::new(),
            prev_view_proj: Mat4::IDENTITY,
            prev_camera_world_pos: DVec3::ZERO,
            last_foliage_pose: Vec::new(),
            selected_entity: None,
            inspected_chunk_target: None,
            cached_chunk_summary: Vec::new(),
            day_cycle_enabled: true,
            tour_enabled: true,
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
                UiCommand::SetDenoiseMode(m) => self.render_config.denoise_mode = m,
                UiCommand::SetTaaEnabled(v) => self.render_config.enable_taa = v,
                UiCommand::SetDayCycleEnabled(v) => self.day_cycle_enabled = v,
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
                self.render_config.denoise_mode = engine_render_core::DenoiseMode::Off;
                self.console_log.push("denoise -> off".into());
            }
            ["denoise", "relax"] => {
                self.render_config.denoise_mode = engine_render_core::DenoiseMode::RelaxAtrous;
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
    pub fn npcs(&self) -> &[NpcAgent] {
        &self.npcs
    }
    pub fn agent_counts(&self) -> crate::AgentCounts {
        self.agents.counts
    }
    pub fn agent(&self, id: EntityId) -> Option<&NpcAgent> {
        let a = self
            .npcs
            .get(self.world.component::<AgentActivity>(id)?.slot)?;
        (a.entity == id).then_some(a)
    }
    /// Execute one full end-to-end engine tick across GT -> Physics -> Workers -> RT -> RHI!
    pub fn step_frame(
        &mut self,
        camera: CameraSnapshot,
        dt: f32,
        readback_rgba: bool,
        mut bridge: Option<&mut EngineBridgeEnd>,
        celestial_phase: &str,
    ) -> Result<FrameOutcome> {
        let gt_start = Instant::now();
        self.frame_index += 1;
        self.elapsed_s += dt;

        // 1. Frame N start: harvest previous frame's asynchronous Rapier3D physics outputs
        //    (recycles old output buffer cleanly + exposes lock-free `Arc<dyn PhysicsSceneQuery>`!)
        if let Some(out) = self.physics_thread.collect_previous_output() {
            let prev = std::mem::replace(&mut self.last_physics_output, out);
            self.physics_thread.recycle_output(prev);
        }
        let mut timings = FrameTimings {
            physics_receive: gt_start.elapsed().as_secs_f32() * 1000.0,
            physics_solve: self.last_physics_output.step_ms,
            physics_query_clone: self.last_physics_output.query_clone_ms,
            ..Default::default()
        };
        let anim = &mut self.animation;
        let contact_impulses = &mut anim.contact_impulses;
        contact_impulses.clear();
        for c in &self.last_physics_output.contacts {
            for id in [c.entity_a, c.entity_b] {
                let owner = self
                    .world
                    .component::<crate::BoneCollider>(id)
                    .map_or(id, |b| b.owner);
                *contact_impulses.entry(owner).or_default() += c.impulse;
            }
        }
        let mut phys_in = PhysicsInputBuffer {
            viewer_origin: Some(self.simulation_origin.unwrap_or(camera.world_pos)),
            ..Default::default()
        };
        self.extraction_cache.display.clear();
        for (i, &(entity, pos, rot, _)) in self
            .last_physics_output
            .dynamic_transforms
            .iter()
            .enumerate()
        {
            let pose = self.last_physics_output.display_pose(i);
            if let Some(reset_pos) = self
                .respawn_policy
                .as_ref()
                .and_then(|policy| policy(entity, pos))
            {
                self.prev_world_models.remove(&entity);
                phys_in.teleports.push((entity, reset_pos));
                self.world.set_world_transform(entity, reset_pos, rot, None);
            } else {
                self.extraction_cache.display.insert(entity, pose);
                self.world.set_world_transform(entity, pos, rot, None);
            }
        }

        let ctx = SystemContext {
            frame: self.frame_index,
            dt,
            simulation_origin: self.simulation_origin.unwrap_or(camera.world_pos),
        };
        self.systems
            .run_phase(Phase::PostPhysics, &mut self.world, ctx, &self.workers)?;
        // 2. Advance CPU 4-state Streaming Rings around current camera streaming source
        //    AND synchronize World Partition `ActiveSim` physics lifecycle -> PhysicsThread!
        let start = Instant::now();
        self.systems
            .run_phase(Phase::PreStreaming, &mut self.world, ctx, &self.workers)?;
        let cam_pos = ctx.simulation_origin;
        let cfg = self.world.config();
        let view = camera.world_pos;
        let delta = view - self.prev_camera_world_pos;
        let lead = if self.frame_index > 1 && delta.length() < cfg.chunk_size_m as f64 {
            (delta * f64::from(cfg.lookahead_s / dt.max(0.001)))
                .clamp_length_max(cfg.chunk_size_m as f64)
        } else {
            DVec3::ZERO
        };
        let sources = engine_world::StreamSources {
            simulation: cam_pos,
            view,
            predicted: if self.synchronous_streaming {
                view
            } else {
                view + lead
            },
        };
        let stream_stats = if self.synchronous_streaming {
            self.world.stream_sync(sources)?
        } else {
            self.world.stream_frame(sources)?
        };
        self.systems
            .run_phase(Phase::StreamingCommit, &mut self.world, ctx, &self.workers)?;
        self.systems
            .run_phase(Phase::PreSimulation, &mut self.world, ctx, &self.workers)?;
        if self.systems.has_phase(Phase::FixedSimulation) {
            for _ in 0..self.fixed_clock.advance(dt) {
                self.systems.run_phase(
                    Phase::FixedSimulation,
                    &mut self.world,
                    SystemContext {
                        dt: FixedClock::STEP,
                        ..ctx
                    },
                    &self.workers,
                )?;
            }
        }
        self.agents
            .refresh(&mut self.world, &mut self.npcs, cam_pos);
        crate::physical::reconcile(
            &mut self.world,
            &mut anim.physical,
            &mut anim.binding_tick,
            &self.agents.changed,
        );
        self.bodies.sync(
            &mut self.world,
            &self.assets,
            &self.last_physics_output,
            &mut phys_in,
        );
        for (entity, motor) in self.world.query::<RotationMotor>() {
            if motor.is_kinematic_physics
                && let Some(row) = self.world.get_row(entity)
                && row.tags.contains(EntityTags::PHYSICS_ACTIVE)
            {
                phys_in
                    .kinematic_targets
                    .push((entity, motor.center, motor.rotation()));
            }
        }
        timings.streaming = start.elapsed().as_secs_f32() * 1000.0;
        let start = Instant::now();
        // Controllers and pose jobs consume the same activity decision as physics.
        anim.inputs.clear();
        anim.warps.clear();
        anim.previous.clear();
        anim.current.clear();
        let revision = self.assets.revision();
        if revision != anim.revision {
            anim.rigs.clear();
            anim.revision = revision;
        }
        let projected_scale = camera.height as f32 / (0.5 * camera.fov_y_rad).tan();
        let phys_query = self.last_physics_output.query_snapshot.as_deref();
        let t_now = self.elapsed_s;
        let mut active_npc_count = 0_u32;
        self.agents.tick_background(&mut self.npcs, t_now, dt);
        let mut controllers = Vec::with_capacity(self.agents.work.len());
        for (npc_idx, npc) in
            simulation::selected_mut(&mut self.npcs, self.agents.work.iter().copied())
        {
            let Some(activity) = self.world.component::<AgentActivity>(npc.entity) else {
                continue;
            };
            let ready = activity.active
                && phys_query.is_some()
                && self
                    .bodies
                    .query_ready(&self.world, npc.mover.state.position, activity.support);
            if !ready && !npc.uaf.palette.is_empty() {
                continue;
            }
            let Some(row) = self.world.get_row(npc.entity) else {
                continue;
            };
            let skeleton = if row.skeleton.is_valid() {
                row.skeleton
            } else {
                self.shared_skeleton.map_or(AssetId::INVALID, |h| h.id)
            };
            let bank = self
                .locomotion_sets
                .get(&skeleton)
                .map(|s| &s.0)
                .or(self.motion_bank.as_ref());
            if let Some(bank) = bank
                && skeleton.is_valid()
                && anim
                    .rigs
                    .get(&skeleton)
                    .is_none_or(|rig| !Arc::ptr_eq(&rig.bank, bank))
                && let Some(asset) = self.assets.get(AssetHandle::<SkeletonAsset>::new(skeleton))
            {
                anim.rigs.insert(
                    skeleton,
                    RigBinding {
                        binding: SkeletonBankBinding::build(&asset, bank),
                        bank: Arc::clone(bank),
                        skeleton: asset,
                    },
                );
            }
            controllers.push(ControllerJob {
                npc_idx,
                skeleton,
                active: ready,
                reset: activity.resumed,
                bank: bank.map(Arc::as_ref),
                prediction: TrajectoryPrediction::default(),
                impact_now: contact_impulses.get(&npc.entity).copied().unwrap_or(0.),
                npc,
                motion: AgentMotion::default(),
                ground_offset: 0.,
            });
        }
        NpcMoverSystem::run(&self.workers, &mut controllers, phys_query, t_now, dt);
        // Apply outputs on the game thread in scene order, including warp anchors.
        for ControllerJob {
            npc_idx,
            skeleton,
            active,
            reset,
            npc,
            motion,
            prediction,
            impact_now,
            ground_offset,
            ..
        } in controllers
        {
            if !active {
                if let Some(rig) = anim.rigs.get(&skeleton) {
                    // Cold display poses must start on a valid clip. A free KD
                    // search here would blend from an uninitialized rest pose.
                    if npc.uaf.desired_clip_range.is_none() {
                        npc.uaf.desired_clip_range = rig.bank.sample_range_by_prefix("idle");
                    }
                    anim.inputs.push(ActorInput {
                        index: npc_idx,
                        skeleton,
                        prediction: TrajectoryPrediction::default(),
                        targets: 0..0,
                        interval: 0.,
                        reset: true,
                        physics: PhysicsAnimFeedback {
                            grounded: npc.mover.state.grounded,
                            ..Default::default()
                        },
                    });
                }
                continue;
            }
            active_npc_count += 1;
            if let Some(feet) = motion.teleport {
                // A discontinuity invalidates reprojection on the entire character.
                self.prev_world_models.remove(&npc.entity);
                for child in self.world.children(npc.entity) {
                    self.prev_world_models.remove(&child);
                }
                phys_in
                    .teleports
                    .push((npc.entity, feet + npc.mover.body_offset()));
            }
            let pos = npc.mover.state.position;
            let rot = npc.mover.state.orientation;
            let visual_rot = rot * npc.mesh_root_rot;
            self.world
                .set_world_transform(npc.entity, pos, visual_rot, None);
            let display = npc
                .mover
                .display_pose()
                .map(|(p, q)| (p, q * npc.mesh_root_rot));
            if let Some(pose) = display {
                self.extraction_cache.display.insert(npc.entity, pose);
            }
            anim.children.clear();
            anim.children.extend(self.world.children(npc.entity));
            for &child in &anim.children {
                if let Some(pose) = display {
                    self.extraction_cache.display.insert(child, pose);
                }
                self.world.set_world_transform(child, pos, visual_rot, None);
            }
            phys_in
                .kinematic_targets
                .push((npc.entity, pos + npc.mover.body_offset(), rot));

            let first = anim.warps.len();
            anim.warps.extend_from_slice(&npc.warp_targets);
            for wt in &mut anim.warps[first..] {
                if let Some(anchor) = wt.anchor_entity
                    && let Some(anchor_pos) = self.world.world_position(anchor)
                {
                    wt.world_pos = anchor_pos;
                }
            }
            let physics = PhysicsAnimFeedback {
                grounded: npc.mover.state.grounded,
                velocity: npc.mover.state.velocity,
                landed: npc.mover.events.landed,
                landing_speed: npc.mover.events.landing_speed,
                jumps: npc.mover.state.jumps,
                jump_speed: npc.mover.jump_speed,
                vault_phase: npc
                    .mover
                    .state
                    .vault
                    .map(|_| (npc.mover.state.mode_time / npc.mover.vault_duration()).min(1.)),
                vault_contact: npc.mover.state.vault.map(|path| {
                    let inverse = visual_rot.inverse();
                    engine_uaf::traits::VaultContact {
                        point: inverse * (path.support - pos).as_vec3(),
                        up: inverse * Vec3::Y,
                        forward: inverse
                            * (path.end - path.start)
                                .as_vec3()
                                .with_y(0.)
                                .normalize_or_zero(),
                    }
                }),
                ground_height_offset: ground_offset,
                impact_impulse: impact_now,
            };
            // The animation worker handles transitions and hit/landing deadlines.
            let critical = self.selected_entity == Some(npc.entity)
                || !npc.warp_targets.is_empty()
                || !npc.mover.state.grounded
                || impact_now > 2.0
                || npc.uaf.last_root_motion.ignore_obstacles;
            let projected = projected_scale / pos.distance(camera.world_pos).max(0.1) as f32;
            let interval = self
                .world
                .component::<crate::AgentPolicy>(npc.entity)
                .copied()
                .unwrap_or_default()
                .interval(pose_interval(projected, critical), critical);
            if interval > 0. {
                self.agents.reduced();
            }
            anim.inputs.push(ActorInput {
                index: npc_idx,
                skeleton,
                prediction,
                targets: first..anim.warps.len(),
                interval,
                reset,
                physics,
            });
        }

        timings.movement = start.elapsed().as_secs_f32() * 1000.0;
        let start = Instant::now();
        self.systems
            .run_phase(Phase::Animation, &mut self.world, ctx, &self.workers)?;
        let palette_size = anim.palette_capacity;
        // Keep both foliage palettes at fixed offsets before character data.
        // Keep the actual wind pose, including the previous wind strength.
        let foliage = self
            .world
            .has_foliage_entities()
            .then(|| evaluate_foliage_wind_palettes(self.elapsed_s, camera.wind_strength));
        let foliage_size = foliage.as_ref().map_or(0, |m| m.len() * 2);
        let mut skin_matrices = self.extraction_cache.begin_frame(
            self.render_thread.take_buffers(),
            palette_size + foliage_size,
        );
        let (foliage_skin_base, prev_foliage_skin_base) = if let Some(curr) = foliage {
            let curr_len = curr.len() as u32;
            skin_matrices.extend_from_slice(&curr);
            let previous = if self.last_foliage_pose.len() == curr.len() {
                &self.last_foliage_pose
            } else {
                &curr
            };
            skin_matrices.extend_from_slice(previous);
            self.last_foliage_pose = curr;
            (Some(0), Some(curr_len))
        } else {
            self.last_foliage_pose.clear();
            (None, None)
        };

        // Copy the last displayed palettes directly into the immutable frame before
        // workers overwrite the actors' persistent palettes. Dormant actors need only one copy.
        let entity_prev_skin_slices = &mut anim.previous;
        let entity_skin_slices = &mut anim.current;
        let mut jobs = Vec::with_capacity(anim.inputs.len());
        let selected =
            simulation::selected_mut(&mut self.npcs, anim.inputs.iter().map(|a| a.index));
        for (input, (_, npc)) in anim.inputs.iter().zip(selected) {
            let Some(rig) = anim.rigs.get(&input.skeleton) else {
                continue;
            };
            // Pose cadence resets on state/clip changes. The last displayed
            // palette is still the source of vertex motion on those frames.
            if !npc.uaf.palette.is_empty()
                && npc.uaf.palette.len() == rig.skeleton.joint_names.len()
            {
                let slice = (skin_matrices.len() as u32, npc.uaf.palette.len() as u32);
                let previous = anim
                    .physical
                    .get(&npc.entity)
                    .map(|p| p.previous.as_slice())
                    .filter(|p| p.len() == npc.uaf.palette.len())
                    .unwrap_or(&npc.uaf.palette);
                skin_matrices.extend_from_slice(previous);
                entity_prev_skin_slices.insert(npc.entity, slice);
            }
            let stack = self
                .locomotion_sets
                .get(&input.skeleton)
                .map_or(&self.uaf_stack, |s| &s.1);
            jobs.push(PoseJob {
                instance: &mut npc.uaf,
                skeleton: &rig.skeleton,
                binding: &rig.binding,
                stack,
                interval: input.interval,
                reset: input.reset,
                ctx: UafEvalContext {
                    dt,
                    world_pos: npc.mover.state.position,
                    world_rot: npc.mover.state.orientation,
                    trajectory: input.prediction,
                    warp_targets: &anim.warps[input.targets.clone()],
                    physics: input.physics,
                    bank: &rig.bank,
                    leg_bone_lengths: rig.binding.leg_bone_lengths,
                },
            });
        }
        if anim.rigs.len() > 1 {
            jobs.sort_unstable_by_key(|job| job.skeleton as *const SkeletonAsset);
        }
        self.evaluated_poses = evaluate_pose_jobs(&self.workers, &mut jobs);
        let mut inputs = anim.inputs.iter().peekable();
        for (index, npc) in self.npcs.iter().enumerate() {
            let current = inputs.next_if(|a| a.index == index);
            let dormant = current.is_none();
            if npc.uaf.palette.is_empty() || !self.world.is_alive(npc.entity) {
                continue;
            }
            let slice = (skin_matrices.len() as u32, npc.uaf.palette.len() as u32);
            skin_matrices.extend_from_slice(&npc.uaf.palette);
            if let Some(state) = anim.physical.get_mut(&npc.entity) {
                let palette = &mut skin_matrices[slice.0 as usize..];
                if let Some(rig) = current.and_then(|input| anim.rigs.get(&input.skeleton)) {
                    state.apply(&self.world, &rig.skeleton, palette, &mut phys_in);
                } else if state.previous.len() == palette.len() {
                    palette.copy_from_slice(&state.previous);
                }
            }
            entity_skin_slices.insert(npc.entity, slice);
            // Dormant poses did not change. A first evaluation or a changed
            // skeleton, however, has no compatible history for any of its parts.
            if dormant {
                entity_prev_skin_slices.insert(npc.entity, slice);
            }
            let previous = entity_prev_skin_slices.get(&npc.entity).copied();
            for child in self.world.children(npc.entity) {
                entity_skin_slices.insert(child, slice);
                if let Some(prev) = previous {
                    entity_prev_skin_slices.insert(child, prev);
                }
            }
        }

        anim.palette_capacity = skin_matrices.len() - foliage_size;
        if !anim.physical.is_empty() {
            for &(id, pos, rot) in &phys_in.kinematic_targets {
                if self.world.component::<crate::BoneCollider>(id).is_some() {
                    self.world.set_world_transform(id, pos, rot, None);
                }
            }
        }
        // 4B. Generic Bone-Socket Attachment Evaluation (`World.bone_attachments`):
        // Locks ANY attached entity (Nanite Assembly boughs, character equipment, props) cleanly
        // onto its parent entity's animated bone matrix (`child = parent_world * bone[idx] * local`).
        if !self.world.bone_attachments().is_empty() {
            let mut socket_updates: Vec<(EntityId, DVec3, Quat, Vec3)> =
                Vec::with_capacity(self.world.bone_attachments().len());
            for (&child, att) in self.world.bone_attachments() {
                let (Some(parent_pos), Some(parent_row)) = (
                    self.world.world_position(att.parent),
                    self.world.get_row(att.parent),
                ) else {
                    continue;
                };
                let bone_mat = if let Some(&(off, cnt)) = entity_skin_slices.get(&att.parent)
                    && cnt > 0
                {
                    let b = (att.bone_index as u32).min(cnt - 1);
                    skin_matrices
                        .get((off + b) as usize)
                        .copied()
                        .unwrap_or(Mat4::IDENTITY)
                } else if parent_row.tags.contains(EntityTags::WIND_ANIMATED)
                    || parent_row.tags.contains(EntityTags::VOXEL_FOLIAGE)
                {
                    let variant = foliage_wind_variant(parent_pos);
                    let b = (att.bone_index as usize).min(FOLIAGE_BONE_COUNT - 1);
                    skin_matrices
                        .get(variant * FOLIAGE_BONE_COUNT + b)
                        .copied()
                        .unwrap_or(Mat4::IDENTITY)
                } else {
                    Mat4::IDENTITY
                };
                let parent_rs = Mat4::from_scale_rotation_translation(
                    parent_row.transform.scl(),
                    parent_row.transform.rot(),
                    Vec3::ZERO,
                );
                let combined = parent_rs * bone_mat * att.local_transform;
                let (scl, rot, off_rel) = combined.to_scale_rotation_translation();
                if let Some(&(display_pos, display_rot)) =
                    self.extraction_cache.display.get(&att.parent)
                {
                    let delta = display_rot * parent_row.transform.rot().inverse();
                    self.extraction_cache.display.insert(
                        child,
                        (display_pos + (delta * off_rel).as_dvec3(), delta * rot),
                    );
                }
                socket_updates.push((child, parent_pos + off_rel.as_dvec3(), rot, scl));
            }
            for (child, wpos, rot, scl) in socket_updates {
                self.world.set_world_transform(child, wpos, rot, Some(scl));
            }
        }

        timings.animation = start.elapsed().as_secs_f32() * 1000.0;
        let start = Instant::now();
        self.systems
            .run_phase(Phase::LateTransform, &mut self.world, ctx, &self.workers)?;
        // 5. Cross-Chunk Entity Migration Sync Point (zero-fragmentation 64 KiB SoA relocation)
        let late_migrations = self.world.migrate_dirty()?;
        self.world.last_streaming_stats.migrations_this_frame =
            stream_stats.migrations_this_frame + late_migrations;

        timings.migration = start.elapsed().as_secs_f32() * 1000.0;
        // 6. Launch asynchronous Rapier3D physics step for Frame N+1 while RT + RHI render Frame N
        self.physics_thread.submit_step(phys_in, dt)?;

        let start = Instant::now();
        self.systems
            .run_phase(Phase::RenderExtraction, &mut self.world, ctx, &self.workers)?;
        // 7. Extract completely immutable RenderSnapshot (Camera-Relative + 64B GpuLight + Skin palettes)
        // Store UNJITTERED view_proj AND rebase previous frame's view_proj into CURRENT camera-relative
        // coordinates so TAA motion vectors are 100% exact during camera translation!
        let cur_vp_unjittered = camera.proj_matrix_unjittered() * camera.view_matrix();
        let prev_vp = if self.frame_index == 1 {
            cur_vp_unjittered
        } else {
            let cam_delta = (camera.world_pos - self.prev_camera_world_pos).as_vec3();
            self.prev_view_proj * Mat4::from_translation(cam_delta)
        };
        let snapshot = extract_snapshot_cached(
            self.frame_index,
            dt,
            &self.world,
            &self.assets,
            camera.clone(),
            prev_vp,
            &mut self.prev_world_models,
            entity_skin_slices,
            entity_prev_skin_slices,
            foliage_skin_base,
            prev_foliage_skin_base,
            skin_matrices,
            self.selected_entity,
            &mut self.extraction_cache,
        );
        self.systems
            .run_phase(Phase::EndFrame, &mut self.world, ctx, &self.workers)?;
        self.prev_view_proj = cur_vp_unjittered;
        self.prev_camera_world_pos = camera.world_pos;
        let active_lights = snapshot.scene.lights.len() as u32;
        timings.extraction = start.elapsed().as_secs_f32() * 1000.0;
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
                || self.frame_index.is_multiple_of(4)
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
            let cam_cc = self.world.chunk_coord_for_pos(camera.world_pos);
            let inspected_chunk = self.build_inspected_chunk_snapshot();
            let slot = br.telemetry_tx.write_slot_mut();
            let frame_ms = self.smoothed_wall_ms.max(0.1);
            *slot = TelemetrySnapshot {
                frame_index: self.frame_index,
                fps: 1000.0 / frame_ms,
                gt_ms,
                rt_ms: metrics.rt_ms,
                rhi_ms: metrics.rhi.last_submit_ms,
                gpu_profile: self.render_thread.gpu_profiler.latest(),
                phys_ms: self.last_physics_output.step_ms,
                cpu_blocks_used: self.world.arena().used_blocks_count(),
                cpu_blocks_total: self.world.arena().total_blocks(),
                active_chunks: stream_stats.active_chunks,
                dormant_chunks: stream_stats.dormant_chunks,
                proxy_chunks: stream_stats.proxy_chunks,
                unloaded_chunks: stream_stats.unloaded_blueprints,
                chunk_size_m: self.world.config().chunk_size_m,
                camera_chunk: [cam_cc.x, cam_cc.z],
                camera_world_pos: camera.world_pos.to_array(),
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
            timings,
            metrics,
            gt_ms,
            rgba8,
            contacts_this_frame: self.last_physics_output.contacts.len(),
        })
    }

    fn format_tags_short(tags: EntityTags) -> String {
        let mut parts: Vec<&'static str> = Vec::with_capacity(6);
        if tags.contains(EntityTags::HLOD_PROXY) {
            parts.push("PROXY");
        }
        if tags.contains(EntityTags::VOXEL_FOLIAGE) {
            parts.push("VOX");
        } else if tags.contains(EntityTags::WIND_ANIMATED) {
            parts.push("SKEL-FOL");
        }
        if tags.contains(EntityTags::UAF_ACTIVE) || tags.contains(EntityTags::HAS_SKELETON) {
            parts.push("UAF");
        }
        if tags.contains(EntityTags::PHYSICS_ACTIVE) || tags.contains(EntityTags::DYNAMIC_BODY) {
            parts.push("PHYS");
        }
        if tags.contains(EntityTags::LIGHT) {
            parts.push("LIGHT");
        }
        if tags.contains(EntityTags::CLUSTER_LOD) {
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
                tags_summary: Self::format_tags_short(row.tags),
                world_pos: wpos.to_array(),
                has_mesh: row.mesh.is_valid(),
                has_physics: row.tags.contains(EntityTags::PHYSICS_ACTIVE)
                    || row.tags.contains(EntityTags::PHYSICS_CAPABLE),
                has_skeleton: row.tags.contains(EntityTags::HAS_SKELETON)
                    || row.tags.contains(EntityTags::WIND_ANIMATED),
                is_light: row.tags.contains(EntityTags::LIGHT),
                is_proxy: row.tags.contains(EntityTags::HLOD_PROXY),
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
                Self::format_tags_short(row.tags),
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
                row.mesh.0, row.material.0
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
            let mut jobs: Vec<_> = actors
                .iter_mut()
                .enumerate()
                .map(|(npc_idx, npc)| ControllerJob {
                    npc_idx,
                    npc,
                    skeleton: AssetId::INVALID,
                    bank: None,
                    prediction: TrajectoryPrediction::default(),
                    impact_now: npc_idx as f32,
                    active: npc_idx % 5 != 0,
                    reset: false,
                    motion: AgentMotion::default(),
                    ground_offset: 0.,
                })
                .collect();
            NpcMoverSystem::run(&pool, &mut jobs, None, 1., 1. / 60.);
            jobs.into_iter()
                .map(|j| {
                    assert_eq!(j.reset, j.active);
                    (j.npc.entity, j.npc.mover.state.position, j.motion.teleport)
                })
                .collect::<Vec<_>>()
        };
        let serial = simulate(false);
        assert_eq!(serial[1].1, DVec3::X);
        assert_eq!(serial[5].2, None);
        assert_eq!(serial, simulate(true));
    }
}

// Gameplay fixed updates are independent of the asynchronous physics solver.
#[derive(Default)]
struct FixedClock {
    remainder: f64,
}
impl FixedClock {
    const STEP: f32 = 1. / 60.;
    fn advance(&mut self, dt: f32) -> usize {
        if !dt.is_finite() || dt <= 0. {
            return 0;
        }
        self.remainder += f64::from(dt) * 60.;
        let steps = self.remainder.floor();
        self.remainder -= steps;
        (steps as usize).min(4)
    }
}
#[test]
fn fixed_clock_preserves_fraction_and_limits_catchup() {
    let mut c = FixedClock::default();
    assert_eq!(c.advance(1. / 120.), 0);
    assert_eq!(c.advance(1. / 120.), 1);
    assert_eq!(c.advance(1. / 30.), 2);
    assert_eq!(c.advance(2.), 4);
    assert_eq!(c.advance(1. / 120.), 0);
    assert_eq!(c.advance(f32::NAN), 0);
}
