//! Cubic Hermite velocity-continuous inertialization on locomotion pose cuts.

use super::{MotionBank, UafInstance};
use glam::{Quat, Vec3};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub(super) struct Residual {
    position: Vec3,
    velocity: Vec3,
}

impl Residual {
    fn at(self, weights: (f32, f32)) -> Vec3 {
        self.position * weights.0 + self.velocity * weights.1
    }
}

/// A cut owns one translation followed by the bank's local rotation offsets.
/// Checkpoints share that immutable capture until the next cut.
#[derive(Clone, Debug, Default)]
pub(super) enum Offsets {
    #[default]
    Disabled,
    Ready,
    Captured(Arc<[Residual]>),
}

impl UafInstance {
    /// Rebinding can change the channel order even if the bone count agrees.
    pub(crate) fn bind_inertialization(&mut self, enabled: bool) {
        self.hermite = if enabled {
            Offsets::Ready
        } else {
            Offsets::Disabled
        };
        self.hermite_elapsed_s = 1.;
        self.hermite_duration_s = 0.;
    }
}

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
        if !matches!(inst.hermite, Offsets::Disabled) {
            // Only an inertial cut needs both full endpoints. Nested graphs
            // already evaluate densely and have their own generation.
            if inst.pose_demand_changed(None) {
                let ready = inst.ensure_full_pose(bank);
                debug_assert!(ready, "a cut must refer to the bound graph");
            }
            self.capture(bank, inst, target_idx);
        }
        let clip = bank.clip_range_of(target_idx);
        inst.current_sample = target_idx;
        inst.sample_fraction = 0.0;
        inst.clip_time_s = (target_idx - clip.start) as f32 / bank.fps.max(1.0);
        inst.record_reselect(target_idx);
    }

    fn capture(&self, bank: &MotionBank, inst: &mut UafInstance, target_idx: usize) {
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
        let rotations = (0..n).map(|i| {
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
            Residual {
                position: x0,
                velocity: rel_v,
            }
        });
        let target_hip = crate::MirrorBoneTable::mirror_hip(target_pose.hip, mirrored);
        let target_next_hip = crate::MirrorBoneTable::mirror_hip(target_next.hip, mirrored);
        let hip_x0 = inst.current_pose.hip - target_hip;
        let hip_src_v = (inst.current_pose.hip - inst.prev_pose.hip) * inv_dt;
        let hip_dst_v = (target_next_hip - target_hip) * effective_fps;
        let hip = Residual {
            position: hip_x0,
            velocity: (hip_src_v - hip_dst_v)
                .clamp_length_max((hip_x0.length() * 2.5 / d).max(0.8)),
        };
        let values = std::iter::once(hip).chain(rotations);
        if let Offsets::Captured(previous) = &mut inst.hermite
            && previous.len() == n + 1
            && let Some(slots) = Arc::get_mut(previous)
        {
            for (dst, value) in slots.iter_mut().zip(values) {
                *dst = value;
            }
        } else {
            inst.hermite = Offsets::Captured(values.collect());
        }
        inst.hermite_elapsed_s = 0.0;
        inst.hermite_duration_s = d;
    }

    pub(crate) fn advance(&self, dt: f32, inst: &mut UafInstance) -> bool {
        inst.hermite_elapsed_s += dt;
        inst.hermite_elapsed_s < inst.hermite_duration_s
    }

    pub(crate) fn apply(&self, inst: &mut UafInstance, demand: crate::BoneDemand<'_>) {
        let Offsets::Captured(offsets) = &inst.hermite else {
            return;
        };
        let (hip, rotations) = offsets
            .split_first()
            .expect("a cut always stores hip motion");
        let weights = Self::hermite_weights(inst.hermite_elapsed_s, inst.hermite_duration_s);
        inst.current_pose.hip += hip.at(weights);
        let n = inst.current_pose.rotations.len().min(rotations.len());
        demand.for_each_mut(&mut inst.current_pose.rotations[..n], |i, q| {
            let off = rotations[i].at(weights);
            let len = off.length();
            if len > 1e-4 {
                *q = (Quat::from_axis_angle(off / len, len) * *q).normalize();
            }
        });
    }
}
