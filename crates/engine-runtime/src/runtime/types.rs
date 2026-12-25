use super::*;
use engine_render_core::reconstruction::ReconstructionFactory;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub trace: crate::Trace,
    pub validation: crate::ResourceValidation,
    pub pipeline: fn() -> engine_render_core::RenderSystemGraph,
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

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            trace: Default::default(),
            validation: Default::default(),
            pipeline: crate::default_render_systems,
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

/// Atomic opt-in rollback checkpoint uniting a character's `MoverComponent` (including
/// `SimBlackboard`, `TrajectoryHistory`, `MovementModifier`s, `LayeredMove`s, and pending effects)
/// with its `UafInstance` (graph node state, pose history, and dual fixed-step endpoints).
/// Validates compatibility before mutating either component so rollback is strictly all-or-nothing.
#[derive(Clone)]
pub struct MoverUafCheckpoint {
    mover: engine_mover::MoverCheckpoint,
    animation: UafInstance,
    step_id: Option<u64>,
}

/// Backwards-compatible alias for [`MoverUafCheckpoint`].
pub type AgentCheckpoint = MoverUafCheckpoint;

impl AgentView<'_> {
    pub fn checkpoint(&self) -> MoverUafCheckpoint {
        MoverUafCheckpoint {
            step_id: self.mover.last_step_id(),
            mover: self.mover.checkpoint(),
            animation: self.uaf.clone(),
        }
    }
}
impl MoverUafCheckpoint {
    #[inline]
    pub fn step_id(&self) -> Option<u64> {
        self.step_id
    }

    #[inline]
    pub fn can_restore(&self, mover: &MoverComponent, animation: &UafInstance) -> bool {
        mover.entity == animation.entity
            && mover.entity == self.animation.entity
            && animation.can_restore(&self.animation)
    }

    pub fn restore(&self, mover: &mut MoverComponent, animation: &mut UafInstance) -> bool {
        if !self.can_restore(mover, animation) {
            return false;
        }
        let restored = mover.restore(&self.mover);
        debug_assert!(restored);
        animation.clone_from(&self.animation);
        true
    }
}

pub(super) struct RigBinding {
    pub(super) skeleton: Arc<SkeletonAsset>,
    pub(super) bank: Arc<MotionBank>,
    pub(super) binding: SkeletonBankBinding,
}

pub(super) struct ActorInput {
    pub(super) index: usize,
    pub(super) position: DVec3,
    pub(super) rotation: Quat,
    pub(super) mesh_rotation: Quat,
    pub(super) clip: Option<(&'static str, f32)>,
    pub(super) cold: bool,
    pub(super) mover_active: bool,
    pub(super) skeleton: AssetId,
    pub(super) prediction: TrajectoryPrediction,
    pub(super) physics: PhysicsAnimFeedback,
    pub(super) targets: std::ops::Range<usize>,
    pub(super) interval: f32,
    pub(super) reset: bool,
}

/// Stable per-frame output, grouped by entity then ordered by sub-frame crossing time.
#[derive(Default)]
pub struct AnimationEvents {
    pub frame_id: u64,
    pub entries: Vec<(EntityId, engine_uaf::AnimationNotify)>,
}

#[derive(Default)]
pub(super) struct AnimationScratch {
    pub(super) fixed_evaluations: usize,
    pub(super) events: Vec<(EntityId, engine_uaf::AnimationNotify)>,
    pub(super) physical: HashMap<EntityId, crate::physical::PhysicalPose>,
    pub(super) binding_tick: u64,
    pub(super) physics_activity_cursor:
        engine_world::MessageCursor<engine_world::PhysicsActivityEvent>,
    pub(super) inputs: Vec<ActorInput>,
    pub(super) selection: Vec<EntityId>,
    pub(super) movement: Vec<MovementResult>,
    pub(super) warps: Vec<WarpTarget>,
    pub(super) children: Vec<EntityId>,
    pub(super) crowd_leaders: HashMap<animation::CrowdBucketKey, (usize, EntityId)>,
    pub(super) crowd_aliases: Vec<(usize, EntityId, usize)>,
    pub(super) publication: animation::PosePublication,
    pub(super) rigs: animation::RigCache,
}

/// Screen-height hysteresis for distant pose cadence tiers (`Full / 30 Hz / 15 Hz`)
/// preventing single-pixel boundary oscillation while preserving immediate wake on critical moves.
pub(super) fn pose_interval(projected_height: f32, critical: bool, prev_interval: f32) -> f32 {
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

pub(super) struct ControllerJob<'a> {
    pub(super) mover: &'a mut MoverComponent,
    pub(super) behavior: &'a mut dyn AgentBehavior,
    pub(super) output: &'a mut MovementResult,
    pub(super) motion_bank: Option<&'a engine_uaf::MotionBank>,
    pub(super) fixed: Option<&'a mut movement::FixedJob<'a>>,
}

pub(super) struct MovementResult {
    pub(super) npc_idx: usize,
    pub(super) skeleton: AssetId,
    pub(super) prediction: TrajectoryPrediction,
    pub(super) impact_now: f32,
    pub(super) impact_end: Option<f32>,
    pub(super) active: bool,
    pub(super) systems: engine_world::SystemActivity,
    pub(super) pose_reset: bool,
    pub(super) reset: bool,
    pub(super) motion: AgentMotion,
    pub(super) ground_offset: f32,
    pub(super) fixed_targets: Option<std::ops::Range<usize>>,
    pub(super) reactions: Vec<(EntityId, Vec3)>,
}

pub struct NpcMoverSystem;

impl NpcMoverSystem {
    pub(super) fn run(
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
            workers.count_chunks_mut_with_priority(
                engine_jobs::JobPriority::Normal,
                &mut parallel_jobs,
                grain,
                run_refs,
            );
        } else {
            run_refs(&mut parallel_jobs);
        }
        if !serial_jobs.is_empty() {
            run_refs(&mut serial_jobs);
        }
    }
}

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

/// Thread-safe initialized graphics device + swapchain created on the UI thread owning the native window.
/// Eliminates any need to send `!Send` `RawWindowHandle`/`RawDisplayHandle` values across threads.
pub struct PreparedSurface {
    pub(super) device: Arc<VulkanDevice>,
    pub(super) swapchain: VulkanSwapchain,
    pub(super) reconstruction: Reconstruction,
}
