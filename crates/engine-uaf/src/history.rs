//! Short, per-instance history of presented poses. All transforms are model space;
//! locomotion features are hip-relative in the character's Y-up movement frame.
use crate::SkeletonBankBinding;
use glam::{Mat4, Quat, Vec3};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PoseStage {
    /// After interpolation and FK, before full-body contact solving.
    Evaluated,
    #[default]
    PostIk,
    /// Post-IK, replaced in place when the runtime overlays a physical pose.
    Published,
}

#[derive(Clone, Debug, Default)]
pub struct PoseHistory {
    samples: Vec<Mat4>,
    joints: usize,
    len: usize,
    latest: usize,
    time: f64,
    times: [f64; Self::CAPACITY],
    foot_joints: Option<[usize; 3]>,
    mounts: [Quat; Self::CAPACITY],
    stage: PoseStage,
}

impl PoseHistory {
    pub const CAPACITY: usize = 4;
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn clear(&mut self) {
        self.len = 0;
        self.latest = 0;
        self.time = 0.;
        self.foot_joints = None;
    }
    pub fn stage(&self) -> PoseStage {
        self.stage
    }
    /// Frames back from the most recent displayed pose. Age is in game seconds.
    pub fn frame(&self, back: usize) -> Option<(f32, &[Mat4])> {
        if back >= self.len {
            return None;
        }
        let i = (self.latest + Self::CAPACITY - back) % Self::CAPACITY;
        Some((
            (self.time - self.times[i]) as f32,
            &self.samples[i * self.joints..(i + 1) * self.joints],
        ))
    }
    pub fn joint_position(&self, joint: usize, age: f32) -> Option<Vec3> {
        let mut newer = self.frame(0)?.1.get(joint)?.w_axis.truncate();
        let mut t = 0.;
        for back in 1..self.len {
            let (dt, older) = self.frame(back)?;
            let pos = older[joint].w_axis.truncate();
            if age <= dt {
                return Some(newer.lerp(pos, ((age - t) / (dt - t).max(1e-6)).clamp(0., 1.)));
            }
            newer = pos;
            t = dt;
        }
        Some(newer)
    }
    /// XY Z per left/right ankle followed by their velocities, as in poses.bin.
    pub fn foot_features(&self, mirrored: bool) -> Option<[f32; 12]> {
        // Matching is less frequent than display FK. Do the coordinate
        // conversions only when a search or an external trait requests them.
        let mut out = self.extract_feet()?;
        if mirrored {
            for segment in out.chunks_exact_mut(6) {
                segment.rotate_left(3);
                segment[0] = -segment[0];
                segment[3] = -segment[3];
            }
        }
        Some(out)
    }
    pub(crate) fn record(
        &mut self,
        stage: PoseStage,
        dt: f32,
        mount: Quat,
        binding: &SkeletonBankBinding,
        model: &[Mat4],
    ) {
        let joints = match (binding.hip_joint_idx, binding.ankles_left_right) {
            (Some(hip), [Some(left), Some(right)]) => Some([hip, left, right]),
            _ => None,
        };
        if self.joints != model.len() || self.stage != stage || self.foot_joints != joints {
            self.clear();
            self.stage = stage;
            self.foot_joints = joints;
            self.joints = model.len();
            self.samples
                .resize(self.joints * Self::CAPACITY, Mat4::IDENTITY);
        }
        if dt > 0. || self.is_empty() {
            self.time += dt.max(0.) as f64;
            self.latest = (self.latest + 1) % Self::CAPACITY;
            self.len = (self.len + 1).min(Self::CAPACITY);
        }
        // The displayed transform can lag the mover while turning. Retain
        // each sample's orientation so those turns never reset the ring.
        self.mounts[self.latest] = mount;
        self.times[self.latest] = self.time;
        let start = self.latest * self.joints;
        self.samples[start..start + self.joints].copy_from_slice(model);
    }
    /// Amend this frame only. The caller owns the final skin matrices after physics.
    pub fn publish(&mut self, binding: &SkeletonBankBinding, palette: &[Mat4]) {
        if self.stage != PoseStage::Published
            || self.is_empty()
            || self.joints != palette.len()
            || self.joints != binding.bind_model.len()
        {
            return;
        }
        let start = self.latest * self.joints;
        for ((dst, skin), bind) in self.samples[start..start + self.joints]
            .iter_mut()
            .zip(palette)
            .zip(&binding.bind_model)
        {
            *dst = *skin * *bind;
        }
    }
    fn extract_feet(&self) -> Option<[f32; 12]> {
        let (_, now) = self.frame(0)?;
        let (dt, before) = self.frame(1)?;
        let [hip, left, right] = self.foot_joints?;
        if !(1e-5..=0.25).contains(&dt) {
            return None;
        }
        let mut features = [0.; 12];
        for (i, index) in [left, right].into_iter().enumerate() {
            let pos = |joints: &[Mat4], back: usize| {
                let frame = (self.latest + Self::CAPACITY - back) % Self::CAPACITY;
                let offset = joints.get(index)?.w_axis - joints.get(hip)?.w_axis;
                Some(self.mounts[frame] * offset.truncate())
            };
            let p = pos(now, 0)?;
            let v = (p - pos(before, 1)?) / dt;
            if !p.is_finite() || !v.is_finite() {
                return None;
            }
            features[3 * i..3 * i + 3].copy_from_slice(&p.to_array());
            features[6 + 3 * i..9 + 3 * i].copy_from_slice(&v.to_array());
        }
        Some(features)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_uses_actual_hip_relative_joints_and_replaces_publication_in_place() {
        let binding = SkeletonBankBinding {
            hip_joint_idx: Some(0),
            ankles_left_right: [Some(1), Some(2)],
            joint_to_bank_bone: vec![],
            bind_trs: vec![],
            full_body: None,
            leg_bone_lengths: [[0.4; 2]; 2],
            bind_model: vec![Mat4::IDENTITY; 3],
        };
        let mut h = PoseHistory::default();
        let sample = |x: f32| {
            [
                Mat4::from_translation(Vec3::Y),
                Mat4::from_translation(Vec3::X * x),
                Mat4::from_translation(-Vec3::X),
            ]
        };
        h.record(
            PoseStage::Published,
            0.1,
            Quat::IDENTITY,
            &binding,
            &sample(0.),
        );
        assert!(h.foot_features(false).is_none());
        h.record(
            PoseStage::Published,
            0.1,
            Quat::IDENTITY,
            &binding,
            &sample(0.2),
        );
        h.publish(&binding, &sample(0.3));
        assert_eq!(h.len(), 2);
        let f = h.foot_features(false).unwrap();
        assert!((f[6] - 3.).abs() < 1e-5 && f[1] == -1.);
        assert_eq!(h.foot_features(true).unwrap()[3], -0.3);
        assert!(
            h.joint_position(1, 0.05)
                .unwrap()
                .abs_diff_eq(0.15 * Vec3::X, 1e-6)
        );
        h.record(
            PoseStage::Published,
            0.1,
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            &binding,
            &sample(0.3),
        );
        let turning = h.foot_features(false).unwrap();
        assert!((turning[6] + 3.).abs() < 1e-5 && (turning[8] + 3.).abs() < 1e-5);
        assert_eq!(h.len(), 3);
        for i in 1..10 {
            h.record(
                PoseStage::Published,
                0.1,
                Quat::IDENTITY,
                &binding,
                &sample(i as f32),
            );
        }
        assert_eq!(h.len(), PoseHistory::CAPACITY);
        assert_eq!(h.joint_position(1, 10.).unwrap().x, 6.);
        h.record(PoseStage::PostIk, 0., Quat::IDENTITY, &binding, &sample(4.));
        assert_eq!(h.len(), 1);
        assert!(h.foot_features(false).is_none());
    }
}
