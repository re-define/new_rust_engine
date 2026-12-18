//! Per-actor state and policies shared by serial and parallel animation entry points.
mod matching;
mod modifiers;
pub(crate) mod presentation;
#[cfg(test)]
mod tests;

use crate::motion_bank::MotionBank;
use crate::program::EvaluationStats;
use crate::warping::{MotionWarpingTrait, WarpTarget};
use engine_core::EntityId;
use engine_core::motion::{RootMotionDelta, TrajectoryPrediction};
use glam::{DVec3, Mat4, Quat, Vec3};

pub(crate) use matching::sample_pose;
pub use matching::{
    InertializationTrait, MotionDecision, MotionMatchingTrait, SearchOutcome, SelectionReason,
};
pub use modifiers::{FootIkTrait, UpperBodyOverlayTrait};
use presentation::PoseCadence;
pub use presentation::{PoseJob, bake_skin_matrices_bound, evaluate_pose_jobs};

/// Current Mover state plus contacts from the last completed physics step.
#[derive(Clone, Copy, Debug, Default)]
pub struct PhysicsAnimFeedback {
    pub grounded: bool,
    pub landed: bool,
    pub jumps: u8,
    pub jump_speed: f32,
    pub traversal: Option<crate::TraversalPose>,
    pub traversal_root: RootMotionDelta,
    pub motion: Option<engine_core::motion::MotionSample>,
    pub motion_root: Option<RootMotionDelta>,
    pub slide_phase: Option<f32>,
    pub dashing: bool,
    pub landing_speed: f32,
    pub ground_height_offset: f32,
    /// Peak of the per-step sums. None at the end means no solver tick was observed.
    pub impact_impulse: f32,
    pub impact_end: Option<f32>,
    pub velocity: Vec3,
}

/// Read-only inputs for one graph update or pose evaluation.
pub struct UafEvalContext<'a> {
    pub dt: f32,
    pub world_pos: DVec3,
    /// Mover orientation used for root motion and warping.
    pub world_rot: Quat,
    /// Display orientation including the authored skeleton mount.
    pub mesh_to_world: Quat,
    pub trajectory: TrajectoryPrediction,
    pub warp_targets: &'a [WarpTarget],
    pub physics: PhysicsAnimFeedback,
    pub bank: &'a MotionBank,
    /// Bind-pose leg lengths `[[r_upper, r_lower], [l_upper, l_lower]]` derived from `SkeletonBankBinding`.
    pub leg_bone_lengths: [[f32; 2]; 2],
}

#[derive(Clone, Debug)]
pub struct CompactPose {
    pub hip: Vec3,
    pub rotations: Vec<Quat>,
    pub values: crate::PoseValues,
}

impl CompactPose {
    pub(crate) fn copy_from(&mut self, other: &Self) {
        self.hip = other.hip;
        self.rotations.clone_from(&other.rotations);
        self.values.clone_from(&other.values);
    }

    pub fn identity(bone_count: usize) -> Self {
        Self {
            hip: Vec3::new(0.0, 0.9, 0.0),
            rotations: vec![Quat::IDENTITY; bone_count],
            values: Default::default(),
        }
    }
}

/// Animation state retained for one actor across frames.
#[derive(Clone, Debug)]
pub struct UafInstance {
    pub graph: crate::GraphPlayer,
    pub entity: EntityId,
    pub current_sample: usize,
    pub sample_fraction: f32,
    pub search_cooldown_s: f32,
    pub time_since_last_jump_s: f32,
    pub clip_time_s: f32,
    pub upper_body_overlay: bool,
    pub mirrored: bool,
    pub phase_offset: f32,
    pub(crate) databases: Option<crate::DatabaseSet>,
    pub(crate) databases_changed: bool,
    /// Optional action-family sample range constraining Motion Matching.
    pub desired_clip_range: Option<std::ops::Range<usize>>,
    /// Planar speed relative to the authored gait.
    pub playback_speed: f32,
    pub current_pose: CompactPose,
    /// Previous evaluated pose. The pose interval can span multiple display frames.
    pub prev_pose: CompactPose,
    pub prev_dt: f32,
    pub hermite_rot_x0: Vec<Vec3>,
    pub hermite_rot_v0: Vec<Vec3>,
    pub hermite_hip_x0: Vec3,
    pub hermite_hip_v0: Vec3,
    pub hermite_elapsed_s: f32,
    pub hermite_duration_s: f32,
    /// Penalize recently selected samples to avoid oscillation between clips.
    pub reselect_history: [usize; 8],
    pub reselect_cursor: usize,
    /// Planted foot world-space anchors `[right, left]` + blend weights for 2-Bone Leg IK foot locking.
    pub foot_lock_world: [Option<DVec3>; 2],
    pub foot_lock_blend: [f32; 2],
    pub last_root_motion: RootMotionDelta,
    pub contacts: crate::ContactReport,
    pub decision: MotionDecision,
    pub palette: Vec<Mat4>,
    /// FK work on the last displayed frame, independent of VM cadence.
    pub solved_joints: usize,
    pub last_evaluation: EvaluationStats,
    pub last_update: crate::UpdateStats,
    pub history: crate::PoseHistory,
    pub(crate) program: crate::program::ProgramState,
    pub(crate) simulation: Option<Box<crate::SimulationState>>,
    pub(crate) cadence: PoseCadence,
}

impl UafInstance {
    pub fn new(
        entity: EntityId,
        bone_count: usize,
        phase_offset: f32,
        upper_body_overlay: bool,
    ) -> Self {
        Self {
            entity,
            graph: Default::default(),
            current_sample: 0,
            sample_fraction: 0.0,
            search_cooldown_s: 0.0,
            time_since_last_jump_s: 1.0,
            clip_time_s: 0.0,
            upper_body_overlay,
            mirrored: false,
            phase_offset,
            databases: None,
            databases_changed: false,
            desired_clip_range: None,
            playback_speed: 1.0,
            current_pose: CompactPose::identity(bone_count),
            prev_pose: CompactPose::identity(bone_count),
            prev_dt: 1.0 / 60.0,
            hermite_rot_x0: vec![Vec3::ZERO; bone_count],
            hermite_rot_v0: vec![Vec3::ZERO; bone_count],
            hermite_hip_x0: Vec3::ZERO,
            hermite_hip_v0: Vec3::ZERO,
            hermite_elapsed_s: 1.0,
            hermite_duration_s: 0.,
            reselect_history: [usize::MAX; 8],
            reselect_cursor: 0,
            foot_lock_world: [None; 2],
            foot_lock_blend: [0.0; 2],
            last_root_motion: RootMotionDelta::default(),
            contacts: Default::default(),
            decision: Default::default(),
            palette: Vec::new(),
            solved_joints: 0,
            last_evaluation: EvaluationStats::default(),
            last_update: Default::default(),
            history: Default::default(),
            program: Default::default(),
            simulation: None,
            cadence: PoseCadence::default(),
        }
    }

    fn record_reselect(&mut self, sample_idx: usize) {
        self.reselect_history[self.reselect_cursor] = sample_idx;
        self.reselect_cursor = (self.reselect_cursor + 1) % self.reselect_history.len();
        self.time_since_last_jump_s = 0.0;
    }
}

/// Shared policies. Stateless pose modifiers and their links are compiled
/// from the bank's evaluation graph, independently of per-actor state.
#[derive(Default)]
pub struct TraitStack {
    pub matching: MotionMatchingTrait,
    pub inertialization: InertializationTrait,
    pub warping: MotionWarpingTrait,
}

impl TraitStack {
    pub fn default_locomotion(warper: MotionWarpingTrait) -> Self {
        Self {
            warping: warper,
            ..Self::default()
        }
    }

    /// Advance state and events once per simulation frame, even at reduced pose rates.
    pub fn update(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> bool {
        inst.simulation.is_none() && ctx.bank.graph.evaluation().update(self, ctx, inst)
    }

    pub fn tick(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> RootMotionDelta {
        self.update(ctx, inst);
        self.evaluate(ctx, inst)
    }

    /// Evaluate an updated instance. Repeated calls do not re-run graph transitions.
    pub fn evaluate(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> RootMotionDelta {
        if inst.simulation.is_some() {
            return inst.last_root_motion;
        }
        presentation::evaluate(self, ctx, inst)
    }
}
