//! Root motion warping produces a delta for the caller. The Mover remains
//! responsible for capsule travel, collision tests and traversal.

use crate::{UafEvalContext, UafInstance};
use engine_core::EntityId;
use engine_core::motion::RootMotionDelta;
use glam::{DVec3, Quat, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarpMode {
    /// Non-linearly distributes `(target - predicted_end)` proportionally to authored travel,
    /// preserving original clip acceleration/deceleration cadence.
    #[default]
    SkewWarp,
    ScaleWarp,
    DirectBlend,
}

#[derive(Clone, Copy, Debug)]
pub struct WarpTarget {
    pub name_hash: u64,
    pub world_pos: DVec3,
    pub world_rot: Quat,
    pub anchor_entity: Option<EntityId>,
}

impl WarpTarget {
    pub fn new(name: &str, world_pos: DVec3, world_rot: Quat) -> Self {
        Self {
            name_hash: hash_name(name),
            world_pos,
            world_rot: world_rot.normalize(),
            anchor_entity: None,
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
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in name.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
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
                WarpMode::ScaleWarp => {
                    let cur_len = authored_remaining_travel.length().max(0.05);
                    let scale = (remaining_world.length() / cur_len).clamp(0.25, 3.0);
                    out.translation = authored_step.translation * scale;
                    if authored_step.translation.length_squared() < 1e-6 {
                        out.translation = remaining_world * frac;
                    }
                }
                WarpMode::DirectBlend => {
                    let smooth = frac * frac * (3.0 - 2.0 * frac);
                    out.translation = remaining_world * smooth.max(frac);
                }
            }

            // Smooth yaw alignment toward WarpTarget
            let cur_fwd = ctx.world_rot * Vec3::Z;
            let tgt_fwd = target.world_rot * Vec3::Z;
            let cur_yaw = cur_fwd.x.atan2(cur_fwd.z);
            let tgt_yaw = tgt_fwd.x.atan2(tgt_fwd.z);
            let mut dyaw = tgt_yaw - cur_yaw;
            while dyaw > std::f32::consts::PI {
                dyaw -= std::f32::consts::TAU;
            }
            while dyaw < -std::f32::consts::PI {
                dyaw += std::f32::consts::TAU;
            }
            out.yaw_delta = dyaw * frac;
            break;
        }
        out
    }
}
