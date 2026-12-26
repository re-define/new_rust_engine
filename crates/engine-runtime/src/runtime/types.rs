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

pub use engine_sim::agent::{
    AgentBehavior, AgentController, AgentMotion, AgentUpdate, AgentView, AnimationEvents,
    FrameTimings, MoverUafCheckpoint, NpcAgent,
};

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

/// Stable per-frame output re-exported from `engine-sim`.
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
