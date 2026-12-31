//! Root motion warping produces a delta for the caller. The Mover remains
//! responsible for capsule travel, collision tests and traversal.

mod traits;
pub use traits::{
    OffsetRootBoneConfig, OffsetRootMode, OffsetRootState, SteeringConfig, SteeringTrait,
    StrafeWarpingConfig,
};
pub(crate) use traits::{OffsetRootBoneTrait, StrafeWarpingTrait};

use crate::{InteractionAlignTarget, UafEvalContext, UafInstance};
use engine_core::motion::RootMotionDelta;
use glam::{DVec3, Quat, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarpMode {
    /// Non-linearly distributes `(target - predicted_end)` proportionally to authored travel,
    /// preserving original clip acceleration/deceleration cadence.
    #[default]
    SkewWarp,
}

#[derive(Clone, Copy, Debug)]
pub struct WarpTarget {
    pub name_hash: u64,
    pub world_pos: DVec3,
    pub world_rot: Quat,
}

impl WarpTarget {
    pub fn new(name: &str, world_pos: DVec3, world_rot: Quat) -> Self {
        Self {
            name_hash: hash_name(name),
            world_pos,
            world_rot: world_rot.normalize(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WarpWindow {
    pub target_name_hash: u64,
    pub start_s: f32,
    pub end_s: f32,
    pub mode: WarpMode,
}

impl WarpWindow {
    pub fn new(target_name: &str, start_s: f32, end_s: f32, mode: WarpMode) -> Self {
        Self {
            target_name_hash: hash_name(target_name),
            start_s,
            end_s,
            mode,
        }
    }
}

pub fn hash_name(name: &str) -> u64 {
    engine_core::fnv1a_64(name.as_bytes())
}

/// Evaluates active `WarpWindow`s against registered `WarpTarget`s and skews/scales
/// `RootMotionDelta` to land smoothly on the target transform.
#[derive(Clone, Debug, Default)]
pub struct MotionWarpingTrait {
    pub windows: Vec<WarpWindow>,
}

impl MotionWarpingTrait {
    pub fn warp_root_motion(
        &self,
        ctx: &UafEvalContext,
        inst: &UafInstance,
        authored_step: RootMotionDelta,
    ) -> RootMotionDelta {
        if ctx.dt <= 0. || ctx.warp_targets.is_empty() {
            return authored_step;
        }
        let mut out = authored_step;
        let dt = ctx.dt;
        for w in &self.windows {
            if !(w.start_s..=w.end_s).contains(&inst.clip_time_s) {
                continue;
            }
            let Some(target) = ctx
                .warp_targets
                .iter()
                .find(|t| t.name_hash == w.target_name_hash)
            else {
                continue;
            };
            // Resolve travel against this target's window, even if an earlier
            // overlapping window has no corresponding target this frame.
            let rem_time = (w.end_s - inst.clip_time_s).max(dt);
            let authored_remaining_travel =
                ctx.bank
                    .remaining_authored_travel(inst.current_sample, rem_time, ctx.world_rot);
            let frac = (dt / rem_time).clamp(0.0, 1.0);
            let remaining_world = (target.world_pos - ctx.world_pos).as_vec3();

            match w.mode {
                WarpMode::SkewWarp => {
                    // Preserve authored progress along the travel axis, then shear toward the target.
                    let predicted_end = authored_remaining_travel;
                    let pred_len = predicted_end.length();
                    if pred_len > 0.05 {
                        let sync_axis = predicted_end / pred_len;
                        // Parallel progress along authored motion curve
                        let step_par = authored_step.translation.dot(sync_axis);
                        let step_perp = authored_step.translation - sync_axis * step_par;
                        let target_par = remaining_world.dot(sync_axis);
                        let target_perp = remaining_world - sync_axis * target_par;

                        let scale_par = (target_par / pred_len).clamp(0.25, 3.25);
                        let shear_progress =
                            (step_par.abs() / pred_len).clamp(frac * 0.45, (frac * 1.65).min(1.0));
                        out.translation = sync_axis * (step_par * scale_par)
                            + step_perp
                            + target_perp * shear_progress;
                    } else {
                        out.translation = remaining_world * frac;
                    }
                }
            }

            // Smooth yaw alignment toward WarpTarget
            out.yaw_delta = crate::shortest_yaw_delta(ctx.world_rot, target.world_rot) * frac;
            break;
        }
        out
    }
}

/// World-space state and movement authority weight for one participant in a symmetric
/// two-actor interaction alignment solve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActorAlignState {
    pub world_pos: DVec3,
    pub world_rot: Quat,
    /// Relative movement willingness (`0.0` = immovable heavy boss, `1.0` = agile actor).
    pub weight: f32,
}

/// Pair of synchronized [`InteractionAlignTarget`]s emitted for both participants.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TwoActorAlignResult {
    pub target_a: InteractionAlignTarget,
    pub target_b: InteractionAlignTarget,
}

/// Symmetric two-actor `InteractionAlignment` solver (mirrors UE6 multi-actor PoseSearch
/// interaction alignment): computes weight-balanced world targets `(target_a, target_b)` that
/// satisfy `target_b.pos == target_a.pos + target_a.rot * desired_b_in_a_pos` and
/// `target_b.rot == target_a.rot * desired_b_in_a_rot` exactly while splitting translation and
/// yaw work in proportion to `(actor_a.weight, actor_b.weight)`.
pub fn solve_two_actor_interaction_alignment(
    actor_a: ActorAlignState,
    actor_b: ActorAlignState,
    desired_b_in_a_pos: Vec3,
    desired_b_in_a_rot: Quat,
    time_remaining_s: f32,
) -> TwoActorAlignResult {
    let wa = actor_a.weight.max(0.0);
    let wb = actor_b.weight.max(0.0);
    let total = wa + wb;
    let share_a = if total > 1e-6 { wa / total } else { 0.5 };

    let rel_rot = desired_b_in_a_rot.normalize();
    // Candidate A orientation if A keeps its own yaw vs if B keeps its own yaw (`R_b * R_rel^-1`).
    let rot_a_from_a = actor_a.world_rot.normalize();
    let rot_a_from_b = (actor_b.world_rot.normalize() * rel_rot.inverse()).normalize();
    let dyaw = crate::shortest_yaw_delta(rot_a_from_a, rot_a_from_b);
    let target_rot_a = (Quat::from_rotation_y(dyaw * share_a) * rot_a_from_a).normalize();
    let target_rot_b = (target_rot_a * rel_rot).normalize();

    let world_offset = (target_rot_a * desired_b_in_a_pos).as_dvec3();
    let ideal_a_from_b = actor_b.world_pos - world_offset;
    let target_pos_a = actor_a.world_pos.lerp(ideal_a_from_b, f64::from(share_a));
    let target_pos_b = target_pos_a + world_offset;

    let rem = time_remaining_s.max(0.0);
    TwoActorAlignResult {
        target_a: InteractionAlignTarget {
            target_pos: target_pos_a,
            target_rot: target_rot_a,
            time_remaining_s: rem,
            active: true,
        },
        target_b: InteractionAlignTarget {
            target_pos: target_pos_b,
            target_rot: target_rot_b,
            time_remaining_s: rem,
            active: true,
        },
    }
}
