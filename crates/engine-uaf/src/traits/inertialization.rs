//! Cubic Hermite velocity-continuous inertialization on locomotion pose cuts.

use super::{MotionBank, UafInstance};
use glam::{Quat, Vec3};

/// Capture velocity residuals on a cut, advance time in Update and apply once in Evaluate.
pub struct InertializationTrait {
    pub default_duration_s: f32,
}

impl Default for InertializationTrait {
    fn default() -> Self {
        Self {
            default_duration_s: 0.22,
        }
    }
}

impl InertializationTrait {
    #[inline]
    pub fn hermite_weights(elapsed_s: f32, duration_s: f32) -> (f32, f32) {
        let d = duration_s.max(0.02);
        let u = (elapsed_s / d).clamp(0.0, 1.0);
        let u2 = u * u;
        let u3 = u2 * u;
        let w0 = 2.0 * u3 - 3.0 * u2 + 1.0;
        let w1 = (u3 - 2.0 * u2 + u) * d;
        (w0, w1)
    }

    pub(super) fn cut(&self, bank: &MotionBank, inst: &mut UafInstance, target_idx: usize) {
        let target_idx = target_idx.min(bank.poses.len().saturating_sub(1));
        if target_idx == inst.current_sample {
            return;
        }
        // Velocity and rotation offsets read both solve endpoints, even for
        // channels omitted on the previous display frames.
        inst.ensure_full_pose(bank);
        let clip = bank.clip_range_of(target_idx);
        let next_idx = bank.next_sample_in_clip(target_idx);
        let target_pose = &bank.poses[target_idx];
        let target_next = &bank.poses[next_idx];
        let target_rots = bank.pose_rotations(target_idx);
        let target_next_rots = bank.pose_rotations(next_idx);
        let inv_dt = 1.0 / inst.prev_dt.max(1.0 / 120.0);
        let effective_fps = bank.fps.max(1.0) * inst.playback_speed.clamp(0.45, 1.85);
        let d = self.default_duration_s.clamp(0.08, 0.45);
        let mirrored = inst.mirrored;
        let n = inst.current_pose.rotations.len().min(target_rots.len());
        if inst.hermite_rot_x0.len() < n {
            inst.hermite_rot_x0.resize(n, Vec3::ZERO);
            inst.hermite_rot_v0.resize(n, Vec3::ZERO);
        }
        for i in 0..n {
            let dst_q = bank.mirror_table.sample_rotation(target_rots, i, mirrored);
            let dst_next_q = bank
                .mirror_table
                .sample_rotation(target_next_rots, i, mirrored);
            let cur_q = inst.current_pose.rotations[i];
            let prev_q = inst.prev_pose.rotations.get(i).copied().unwrap_or(cur_q);
            let x0 = crate::quat_delta_scaled_axis(cur_q, dst_q);
            let src_vel = crate::quat_delta_scaled_axis(cur_q, prev_q) * inv_dt;
            let dst_vel = crate::quat_delta_scaled_axis(dst_next_q, dst_q) * effective_fps;
            // Limit overshoot when crossing between clips with different speeds.
            let rel_v = (src_vel - dst_vel).clamp_length_max((x0.length() * 2.5 / d).max(1.5));
            inst.hermite_rot_x0[i] = x0;
            inst.hermite_rot_v0[i] = rel_v;
        }
        let target_hip = crate::MirrorBoneTable::mirror_hip(target_pose.hip, mirrored);
        let target_next_hip = crate::MirrorBoneTable::mirror_hip(target_next.hip, mirrored);
        let hip_x0 = inst.current_pose.hip - target_hip;
        let hip_src_v = (inst.current_pose.hip - inst.prev_pose.hip) * inv_dt;
        let hip_dst_v = (target_next_hip - target_hip) * effective_fps;
        inst.hermite_hip_x0 = hip_x0;
        inst.hermite_hip_v0 =
            (hip_src_v - hip_dst_v).clamp_length_max((hip_x0.length() * 2.5 / d).max(0.8));
        inst.hermite_elapsed_s = 0.0;
        inst.hermite_duration_s = d;

        inst.current_sample = target_idx;
        inst.sample_fraction = 0.0;
        inst.clip_time_s = (target_idx - clip.start) as f32 / bank.fps.max(1.0);
        inst.record_reselect(target_idx);
    }

    pub(crate) fn advance(&self, dt: f32, inst: &mut UafInstance) -> bool {
        inst.hermite_elapsed_s += dt;
        inst.hermite_elapsed_s < inst.hermite_duration_s
    }

    pub(crate) fn apply(&self, inst: &mut UafInstance, demand: crate::BoneDemand<'_>) {
        let (w0, w1) = Self::hermite_weights(inst.hermite_elapsed_s, inst.hermite_duration_s);
        let hip_off = inst.hermite_hip_x0 * w0 + inst.hermite_hip_v0 * w1;
        inst.current_pose.hip += hip_off;

        let n = inst
            .current_pose
            .rotations
            .len()
            .min(inst.hermite_rot_x0.len())
            .min(inst.hermite_rot_v0.len());
        demand.for_each_mut(&mut inst.current_pose.rotations[..n], |i, q| {
            let off = inst.hermite_rot_x0[i] * w0 + inst.hermite_rot_v0[i] * w1;
            let len = off.length();
            if len > 1e-4 {
                *q = (Quat::from_axis_angle(off / len, len) * *q).normalize();
            }
        });
    }
}
