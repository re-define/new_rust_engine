//! Local pose modifiers. Clock and contact state are advanced in graph Update.
use super::{UafEvalContext, UafInstance};
use glam::{Quat, Vec3};

/// Analytic two-bone leg IK with planted foot anchors.
pub struct FootIkTrait;

impl FootIkTrait {
    pub(crate) fn update_locks(ctx: &UafEvalContext, inst: &mut UafInstance, planted: [bool; 2]) {
        for (foot_i, is_planted) in planted.into_iter().enumerate() {
            if is_planted {
                inst.foot_lock_world[foot_i].get_or_insert(ctx.world_pos);
                inst.foot_lock_blend[foot_i] =
                    (inst.foot_lock_blend[foot_i] + ctx.dt * 12.0).min(1.0);
            } else {
                inst.foot_lock_blend[foot_i] =
                    (inst.foot_lock_blend[foot_i] - ctx.dt * 10.0).max(0.0);
                if inst.foot_lock_blend[foot_i] <= 0.01 {
                    inst.foot_lock_world[foot_i] = None;
                }
            }
        }
    }

    /// Law-of-cosines analytic 2-bone knee flexion delta for target leg extension `reach` vs `upper_len + lower_len`.
    #[inline]
    pub fn solve_two_bone_knee_delta(
        upper_len: f32,
        lower_len: f32,
        height_adjust: f32,
    ) -> (f32, f32) {
        let rest_len = (upper_len + lower_len) * 0.96;
        let target_len = (rest_len - height_adjust).clamp(0.25, upper_len + lower_len - 0.01);
        let cos_knee = ((upper_len * upper_len + lower_len * lower_len - target_len * target_len)
            / (2.0 * upper_len * lower_len))
            .clamp(-1.0, 1.0);
        let knee_bend = (std::f32::consts::PI - cos_knee.acos()).clamp(0.0, 1.45);
        let cos_rest = ((upper_len * upper_len + lower_len * lower_len - rest_len * rest_len)
            / (2.0 * upper_len * lower_len))
            .clamp(-1.0, 1.0);
        let rest_bend = std::f32::consts::PI - cos_rest.acos();
        let d_knee = (knee_bend - rest_bend).clamp(-0.42, 0.55);
        let d_thigh = -d_knee * 0.52;
        (d_thigh, d_knee)
    }

    pub fn apply(ctx: &UafEvalContext, inst: &mut UafInstance) {
        if !ctx.physics.grounded {
            return;
        }
        // The graph drives both chest recoil and knee compression with the
        // same envelope, including render frames with no physics sample.
        let crouch = inst.graph.hit_weight * 0.18;
        let ground_off = ctx.physics.ground_height_offset.clamp(-0.30, 0.30);
        let up = ctx.mesh_to_world.inverse() * Vec3::Y;
        inst.current_pose.hip += up * (ground_off - crouch);

        let [r_thigh, r_knee, l_thigh, l_knee] = ctx.bank.leg_ik_bones;
        let leg_pairs = [(0usize, r_thigh, r_knee), (1usize, l_thigh, l_knee)];

        for (foot_i, thigh_opt, knee_opt) in leg_pairs {
            let lock_w = inst.foot_lock_blend[foot_i];
            let lock_drift = inst.foot_lock_world[foot_i]
                .map(|anchor| ((anchor - ctx.world_pos).length() as f32).min(0.22) * 0.35)
                .unwrap_or(0.0);
            let total_adjust =
                (crouch - ground_off * 0.65 + lock_drift * lock_w).clamp(-0.22, 0.28);
            if total_adjust.abs() > 0.005 {
                let [upper_len, lower_len] = ctx.leg_bone_lengths[foot_i];
                let (d_thigh, d_knee) =
                    Self::solve_two_bone_knee_delta(upper_len, lower_len, total_adjust);
                for (bone, angle) in [(thigh_opt, d_thigh), (knee_opt, d_knee)] {
                    if let Some(q) = bone.and_then(|i| inst.current_pose.rotations.get_mut(i)) {
                        *q = (Quat::from_rotation_x(angle) * *q).normalize();
                    }
                }
            }
        }
    }
}

/// The bank resolves the upper body mask once, when loading the skeleton.
pub struct UpperBodyOverlayTrait;

impl UpperBodyOverlayTrait {
    pub fn apply(ctx: &UafEvalContext, inst: &mut UafInstance) {
        if !inst.upper_body_overlay {
            return;
        }
        let wave = (inst.clip_time_s * 3.0 + inst.phase_offset).sin() * 0.26;
        let mask = &ctx.bank.upper_body_mask.weights;
        for (joint, &w) in inst.current_pose.rotations.iter_mut().zip(mask) {
            if w <= 1e-3 {
                continue;
            }
            let q_delta = if w >= 0.8 {
                Quat::from_rotation_z(wave * w)
            } else {
                Quat::from_rotation_y(wave * 0.45 * w)
            };
            *joint = (q_delta * *joint).normalize();
        }
    }
}
