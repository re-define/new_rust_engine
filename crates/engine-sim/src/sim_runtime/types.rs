use super::*;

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
    pub(super) socket_updates: Vec<(EntityId, DVec3, Quat, Vec3)>,
    pub(super) crowd_candidates: Vec<(usize, EntityId)>,
    pub(super) crowd_aliases: Vec<(usize, EntityId, usize)>,
    pub(super) publication: animation::PosePublication,
    pub(super) rigs: animation::RigCache,
}

/// The scene radius gates automatic throttling even at low render resolutions.
/// Beyond it, retain screen-height hysteresis and immediate wake on critical moves.
pub(super) fn pose_interval(
    projected_height: f32,
    distance_m: f32,
    reduced_rate_m: f32,
    critical: bool,
    prev_interval: f32,
) -> f32 {
    if critical || distance_m <= reduced_rate_m {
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
    pub(super) smoothed_ground_offset: &'a mut f32,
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
