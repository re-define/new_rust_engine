//! Root motion warping produces a delta for the caller. The Mover remains
//! responsible for capsule travel, collision tests and traversal.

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

/// Operating mode for UE6 `FOffsetRootBoneTrait`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OffsetRootMode {
    /// Accumulates discrepancy between capsule displacement and authored root motion, clamped to bounds.
    #[default]
    Accumulate,
    /// Exponentially interpolates residual offset smoothly back to zero.
    Interpolate,
    /// Rapidly releases residual offset back to capsule alignment.
    Release,
}

/// Rollback-safe per-actor persistent state for [`OffsetRootBoneTrait`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffsetRootState {
    pub translation_offset: Vec3,
    pub yaw_offset: f32,
    pub last_world_pos: DVec3,
    pub last_world_rot: Quat,
    pub initialized: bool,
}

impl Default for OffsetRootState {
    fn default() -> Self {
        Self {
            translation_offset: Vec3::ZERO,
            yaw_offset: 0.0,
            last_world_pos: DVec3::ZERO,
            last_world_rot: Quat::IDENTITY,
            initialized: false,
        }
    }
}

/// Configuration for UE6-modeled `OffsetRootBoneTrait` (`op: "offset_root_bone"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OffsetRootBoneConfig {
    pub mode: OffsetRootMode,
    pub max_translation_offset: f32,
    pub max_yaw_offset_rad: f32,
    pub translation_half_life_s: f32,
    pub rotation_half_life_s: f32,
    pub teleport_reset_dist: f32,
    pub project_ground_plane: bool,
}

impl Default for OffsetRootBoneConfig {
    fn default() -> Self {
        Self {
            mode: OffsetRootMode::Accumulate,
            max_translation_offset: 0.60,
            max_yaw_offset_rad: 45.0_f32.to_radians(),
            translation_half_life_s: 0.12,
            rotation_half_life_s: 0.12,
            teleport_reset_dist: 2.0,
            project_ground_plane: true,
        }
    }
}

/// UE6 `UAFWarping` `OffsetRootBoneTrait`: decouples visual root bone smoothing from capsule
/// jitter with `Accumulate`/`Interpolate`/`Release` modes, ground-plane projection, and
/// automatic teleport discontinuity reset.
pub struct OffsetRootBoneTrait;

impl OffsetRootBoneTrait {
    /// Update `inst.offset_root` against the current capsule world transform and apply the
    /// smoothed translation & yaw offset onto `inst.current_pose`.
    pub fn update_and_apply(
        cfg: &OffsetRootBoneConfig,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) {
        let dt = ctx.dt.max(0.0);
        let state = &mut inst.offset_root;
        let world_delta = (ctx.world_pos - state.last_world_pos).as_vec3();
        let yaw_delta = crate::shortest_yaw_delta(state.last_world_rot, ctx.world_rot);

        if !state.initialized || world_delta.length() > cfg.teleport_reset_dist.max(0.1) {
            state.translation_offset = Vec3::ZERO;
            state.yaw_offset = 0.0;
            state.last_world_pos = ctx.world_pos;
            state.last_world_rot = ctx.world_rot;
            state.initialized = true;
            return;
        }

        let inv_rot = ctx.world_rot.inverse();
        let mut capsule_local = inv_rot * world_delta;
        let authored_local = inv_rot * inst.last_root_motion.translation;
        if cfg.project_ground_plane {
            capsule_local.y = 0.0;
        }

        // Rotate existing offset into the actor's new frame before accumulating/decaying.
        let frame_rot = Quat::from_rotation_y(-yaw_delta);
        state.translation_offset = frame_rot * state.translation_offset;

        match cfg.mode {
            OffsetRootMode::Accumulate => {
                let mut diff = authored_local - capsule_local;
                if cfg.project_ground_plane {
                    diff.y = 0.0;
                }
                state.translation_offset += diff;
                state.yaw_offset += inst.last_root_motion.yaw_delta - yaw_delta;
            }
            OffsetRootMode::Interpolate => {
                let t_decay = half_life_decay(dt, cfg.translation_half_life_s);
                let r_decay = half_life_decay(dt, cfg.rotation_half_life_s);
                state.translation_offset *= t_decay;
                state.yaw_offset *= r_decay;
            }
            OffsetRootMode::Release => {
                let t_decay = half_life_decay(dt, (cfg.translation_half_life_s * 0.4).max(0.01));
                let r_decay = half_life_decay(dt, (cfg.rotation_half_life_s * 0.4).max(0.01));
                state.translation_offset *= t_decay;
                state.yaw_offset *= r_decay;
            }
        }

        if cfg.project_ground_plane {
            state.translation_offset.y = 0.0;
        }
        state.translation_offset = state
            .translation_offset
            .clamp_length_max(cfg.max_translation_offset.max(0.0));
        let max_yaw = cfg.max_yaw_offset_rad.abs();
        state.yaw_offset = state.yaw_offset.clamp(-max_yaw, max_yaw);
        state.last_world_pos = ctx.world_pos;
        state.last_world_rot = ctx.world_rot;

        // Apply offset into mesh-local hip & root bone rotation.
        let actor_to_mesh = ctx.mesh_to_world.inverse() * ctx.world_rot;
        inst.current_pose.hip += actor_to_mesh * state.translation_offset;
        if state.yaw_offset.abs() > 1e-5
            && let Some(root_rot) = inst.current_pose.rotations.first_mut()
        {
            let up_mesh = (ctx.mesh_to_world.inverse() * Vec3::Y).normalize_or_zero();
            let axis = if up_mesh.length_squared() > 0.25 {
                up_mesh
            } else {
                Vec3::Y
            };
            *root_rot = (Quat::from_axis_angle(axis, state.yaw_offset) * *root_rot).normalize();
        }
    }
}

#[inline]
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .any(|w| w.eq_ignore_ascii_case(n))
}

#[inline]
fn half_life_decay(dt: f32, half_life_s: f32) -> f32 {
    if dt <= 0.0 {
        return 1.0;
    }
    if half_life_s <= 1e-4 {
        return 0.0;
    }
    (-std::f32::consts::LN_2 * dt / half_life_s).exp()
}

/// Configuration for UE6-modeled `SteeringTrait` (`op: "steering"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SteeringConfig {
    /// Minimum multiplier applied to authored angular root motion (`[0.5, 1.5]` default).
    pub min_root_motion_scale: f32,
    pub max_root_motion_scale: f32,
    /// Future trajectory look-ahead point index (`0 = 0.2s, 1 = 0.4s, 2 = 0.6s`).
    pub look_ahead_index: usize,
    /// Exponential spring stiffness (1/s) for additive yaw steering toward desired facing.
    pub angular_stiffness: f32,
    /// Maximum additive angular steering speed (rad/s).
    pub max_additive_yaw_rate_rad: f32,
}

impl Default for SteeringConfig {
    fn default() -> Self {
        Self {
            min_root_motion_scale: 0.5,
            max_root_motion_scale: 1.5,
            look_ahead_index: 1,
            angular_stiffness: 10.0,
            max_additive_yaw_rate_rad: 6.0,
        }
    }
}

/// UE6 `UAFWarping` `SteeringTrait`: scales authored root-motion yaw within `[0.5, 1.5]`
/// and blends a velocity-clamped spring yaw correction toward the trajectory's future facing.
pub struct SteeringTrait;

impl SteeringTrait {
    pub fn steer_root_motion(
        cfg: &SteeringConfig,
        ctx: &UafEvalContext,
        mut root: RootMotionDelta,
    ) -> RootMotionDelta {
        let dt = ctx.dt.max(0.0);
        if dt <= 0.0 {
            return root;
        }
        let idx = cfg.look_ahead_index.min(ctx.trajectory.points.len() - 1);
        let facing_local = ctx.trajectory.points[idx].facing_dir.with_y(0.0);
        if facing_local.length_squared() < 1e-4 {
            return root;
        }
        let target_yaw = facing_local.x.atan2(facing_local.z);
        if target_yaw.abs() < 1e-4 {
            return root;
        }

        // 1. Scale authored angular root motion within [min_scale, max_scale] when turning the same way.
        if root.yaw_delta.abs() > 1e-4 && root.yaw_delta.signum() == target_yaw.signum() {
            let scale = (target_yaw / root.yaw_delta)
                .clamp(cfg.min_root_motion_scale, cfg.max_root_motion_scale);
            root.yaw_delta *= scale;
        }

        // 2. Apply exponential spring additive yaw steering for remaining error.
        let rem_yaw = target_yaw - root.yaw_delta;
        let alpha = 1.0 - (-cfg.angular_stiffness.max(0.0) * dt).exp();
        let max_step = cfg.max_additive_yaw_rate_rad.max(0.0) * dt;
        root.yaw_delta += (rem_yaw * alpha).clamp(-max_step, max_step);
        root
    }
}

/// Configuration for UE6-modeled `StrafeWarpingTrait` (`op: "strafe_warping"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StrafeWarpingConfig {
    /// Maximum pelvis twist toward the planar velocity axis (radians, default 45 deg).
    pub max_pelvis_twist_rad: f32,
    /// Minimum planar speed (m/s) required to activate strafe warping.
    pub min_speed: f32,
    /// Counter-rotation fraction distributed across spine bones (`1.0` = upper body stays aim-locked).
    pub spine_compensation: f32,
}

impl Default for StrafeWarpingConfig {
    fn default() -> Self {
        Self {
            max_pelvis_twist_rad: 45.0_f32.to_radians(),
            min_speed: 0.25,
            spine_compensation: 1.0,
        }
    }
}

/// UE6 `UAFWarping` `StrafeWarpingTrait`: twists the pelvis/lower-body toward planar travel
/// velocity and distributes exact counter-rotation across the spine chain so upper-body aim
/// facing remains locked on target.
pub struct StrafeWarpingTrait;

impl StrafeWarpingTrait {
    pub fn apply(cfg: &StrafeWarpingConfig, ctx: &UafEvalContext, inst: &mut UafInstance) {
        if inst.current_pose.rotations.is_empty() {
            return;
        }
        let v_local = (ctx.world_rot.inverse() * ctx.physics.velocity).with_y(0.0);
        if v_local.length() < cfg.min_speed.max(1e-3) {
            return;
        }
        let mut theta = v_local.x.atan2(v_local.z);
        // Fold backward quadrant so backward strafing bends the pelvis smoothly instead of twisting 180 deg.
        if theta > std::f32::consts::FRAC_PI_2 {
            theta -= std::f32::consts::PI;
        } else if theta < -std::f32::consts::FRAC_PI_2 {
            theta += std::f32::consts::PI;
        }
        let max_twist = cfg.max_pelvis_twist_rad.abs();
        let pelvis_yaw = theta.clamp(-max_twist, max_twist);
        if pelvis_yaw.abs() < 1e-4 {
            return;
        }

        // Twist pelvis/root joint (index 0).
        inst.current_pose.rotations[0] =
            (Quat::from_rotation_y(pelvis_yaw) * inst.current_pose.rotations[0]).normalize();

        // Distribute counter-rotation evenly across spine joints to keep upper-body aim locked.
        let comp = cfg.spine_compensation.clamp(0.0, 1.0);
        if comp <= 1e-4 || inst.current_pose.rotations.len() < 2 {
            return;
        }
        let mut spine_indices = [usize::MAX; 8];
        let mut spine_count = 0usize;
        for (i, name) in ctx.bank.bone_names.iter().enumerate().skip(1) {
            if i >= inst.current_pose.rotations.len() || spine_count >= spine_indices.len() {
                break;
            }
            if contains_ascii_ignore_case(name, "spine")
                || contains_ascii_ignore_case(name, "chest")
                || contains_ascii_ignore_case(name, "torso")
            {
                spine_indices[spine_count] = i;
                spine_count += 1;
            }
        }
        if spine_count == 0 {
            spine_indices[0] = 1;
            spine_count = 1;
        }
        let counter_each = -(pelvis_yaw * comp) / spine_count as f32;
        let q_counter = Quat::from_rotation_y(counter_each);
        for &idx in &spine_indices[..spine_count] {
            inst.current_pose.rotations[idx] =
                (q_counter * inst.current_pose.rotations[idx]).normalize();
        }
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
