//! Local pose modifiers. Clock and contact state are advanced in graph Update.
use super::{UafEvalContext, UafInstance};
use glam::{Quat, Vec3};

/// Analytic two-bone leg IK with planted foot anchors.
pub struct FootIkTrait;

impl FootIkTrait {
    pub(crate) fn update_locks(ctx: &UafEvalContext, inst: &mut UafInstance, planted: [bool; 2]) {
        for (foot_i, is_planted) in planted.into_iter().enumerate() {
            if is_planted {
                // Capture the ankle position after FK, once the displayed pose
                // is known. The actor origin continues to move during stance.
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

    pub(crate) fn adjustments(ctx: &UafEvalContext, inst: &UafInstance) -> (Vec3, Option<f32>) {
        if !ctx.physics.grounded {
            return (Vec3::ZERO, None);
        }
        // The graph drives both chest recoil and knee compression with the
        // same envelope, including render frames with no physics sample.
        let crouch = inst.graph.hit_weight * 0.18;
        let ground_off = ctx.physics.ground_height_offset.clamp(-0.30, 0.30);
        let bend = (crouch - ground_off * 0.65).clamp(-0.22, 0.28);
        let hip = ground_off - crouch;
        let offset = if hip != 0. {
            (ctx.mesh_to_world.inverse() * Vec3::Y) * hip
        } else {
            Vec3::ZERO
        };
        (offset, (bend.abs() > 0.005).then_some(bend))
    }

    pub fn apply(ctx: &UafEvalContext, inst: &mut UafInstance) {
        Self::apply_demanded(ctx, inst, Default::default());
    }

    pub(crate) fn apply_demanded(
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        demand: crate::BoneDemand<'_>,
    ) {
        let (hip, bend) = Self::adjustments(ctx, inst);
        inst.current_pose.hip += hip;
        if let Some(bend) = bend {
            Self::adjust_legs(
                ctx.bank,
                ctx.leg_bone_lengths,
                bend,
                &mut inst.current_pose,
                demand,
            );
        }
    }

    pub(crate) fn adjust_legs(
        bank: &crate::MotionBank,
        lengths: [[f32; 2]; 2],
        bend: f32,
        pose: &mut crate::CompactPose,
        demand: crate::BoneDemand<'_>,
    ) {
        let [r_thigh, r_knee, l_thigh, l_knee] = bank.leg_ik_bones;
        for (foot_i, thigh, knee) in [(0usize, r_thigh, r_knee), (1usize, l_thigh, l_knee)] {
            let thigh = thigh.filter(|&i| demand.contains(i));
            let knee = knee.filter(|&i| demand.contains(i));
            if thigh.is_none() && knee.is_none() {
                continue;
            }
            let [upper_len, lower_len] = lengths[foot_i];
            let (d_thigh, d_knee) = Self::solve_two_bone_knee_delta(upper_len, lower_len, bend);
            for (bone, angle) in [(thigh, d_thigh), (knee, d_knee)] {
                if let Some(q) = bone.and_then(|i| pose.rotations.get_mut(i)) {
                    *q = (Quat::from_rotation_x(angle) * *q).normalize();
                }
            }
        }
    }
}

/// The bank resolves the upper body mask once, when loading the skeleton.
pub struct UpperBodyOverlayTrait;

impl UpperBodyOverlayTrait {
    pub fn apply(ctx: &UafEvalContext, inst: &mut UafInstance) {
        Self::apply_demanded(ctx, inst, Default::default());
    }

    pub(crate) fn apply_demanded(
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        demand: crate::BoneDemand<'_>,
    ) {
        if !inst.upper_body_overlay {
            return;
        }
        Self::apply_wave(ctx.bank, Self::wave(inst), &mut inst.current_pose, demand);
    }

    pub(crate) fn wave(inst: &UafInstance) -> f32 {
        (inst.clip_time_s * 3.0 + inst.phase_offset).sin() * 0.26
    }

    pub(crate) fn apply_wave(
        bank: &crate::MotionBank,
        wave: f32,
        pose: &mut crate::CompactPose,
        demand: crate::BoneDemand<'_>,
    ) {
        let mask = &bank.upper_body_mask.weights;
        let n = pose.rotations.len().min(mask.len());
        demand.for_each_mut(&mut pose.rotations[..n], |i, joint| {
            let w = mask[i];
            if w <= 1e-3 {
                return;
            }
            let q_delta = if w >= 0.8 {
                Quat::from_rotation_z(wave * w)
            } else {
                Quat::from_rotation_y(wave * 0.45 * w)
            };
            *joint = (q_delta * *joint).normalize();
        });
    }
}
