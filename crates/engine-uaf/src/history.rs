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

/// Maximum required by graph readers and any external consumer on this actor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum HistoryScope {
    #[default]
    Disabled,
    Feet,
    Full,
}

#[derive(Clone, Debug, Default)]
enum Samples {
    #[default]
    Disabled,
    Feet(Box<[[Vec3; 3]; PoseHistory::CAPACITY]>),
    Full(Vec<Mat4>),
}

#[derive(Clone, Debug, Default)]
pub struct PoseHistory {
    samples: Samples,
    requested: HistoryScope,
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
    }
    pub fn stage(&self) -> PoseStage {
        self.stage
    }
    /// A gameplay or diagnostic reader may raise the graph's minimum. The
    /// request persists across graph changes until released with Disabled.
    pub fn request(&mut self, scope: HistoryScope) {
        self.requested = scope;
    }
    pub fn scope(&self) -> HistoryScope {
        match self.samples {
            Samples::Disabled => HistoryScope::Disabled,
            Samples::Feet(_) => HistoryScope::Feet,
            Samples::Full(_) => HistoryScope::Full,
        }
    }
    fn index(&self, back: usize) -> Option<usize> {
        (back < self.len).then(|| (self.latest + Self::CAPACITY - back) % Self::CAPACITY)
    }
    fn age(&self, index: usize) -> f32 {
        (self.time - self.times[index]) as f32
    }
    /// Full skeleton in mesh joint order, when requested. Compact records
    /// deliberately never masquerade as arrays indexed by mesh joint.
    pub fn frame(&self, back: usize) -> Option<(f32, &[Mat4])> {
        let i = self.index(back)?;
        let Samples::Full(samples) = &self.samples else {
            return None;
        };
        Some((
            self.age(i),
            &samples[i * self.joints..(i + 1) * self.joints],
        ))
    }
    fn position(&self, index: usize, joint: usize) -> Option<Vec3> {
        match &self.samples {
            Samples::Disabled => None,
            Samples::Feet(frames) => {
                let slot = self.foot_joints?.iter().position(|&i| i == joint)?;
                Some(frames[index][slot])
            }
            Samples::Full(samples) => (joint < self.joints)
                .then(|| samples[index * self.joints + joint].w_axis.truncate()),
        }
    }
    pub fn joint_position(&self, joint: usize, age: f32) -> Option<Vec3> {
        let mut newer = self.position(self.index(0)?, joint)?;
        let mut t = 0.;
        for back in 1..self.len {
            let index = self.index(back)?;
            let dt = self.age(index);
            let pos = self.position(index, joint)?;
            if age <= dt {
                return Some(newer.lerp(pos, ((age - t) / (dt - t).max(1e-6)).clamp(0., 1.)));
            }
            newer = pos;
            t = dt;
        }
        Some(newer)
    }
    /// XYZ per left/right ankle followed by their velocities, as in poses.bin.
    pub fn foot_features(&self, mirrored: bool) -> Option<[f32; 12]> {
        let now = self.index(0)?;
        let before = self.index(1)?;
        let dt = self.age(before);
        if !(1e-5..=0.25).contains(&dt) {
            return None;
        }
        let [hip, left, right] = self.foot_joints?;
        let mut out = [0.; 12];
        for (i, joint) in [left, right].into_iter().enumerate() {
            let pos = |index: usize| {
                Some(
                    self.mounts[index]
                        * (self.position(index, joint)? - self.position(index, hip)?),
                )
            };
            let p = pos(now)?;
            let v = (p - pos(before)?) / dt;
            if !p.is_finite() || !v.is_finite() {
                return None;
            }
            out[3 * i..3 * i + 3].copy_from_slice(&p.to_array());
            out[6 + 3 * i..9 + 3 * i].copy_from_slice(&v.to_array());
        }
        if mirrored {
            for segment in out.chunks_exact_mut(6) {
                segment.rotate_left(3);
                segment[0] = -segment[0];
                segment[3] = -segment[3];
            }
        }
        Some(out)
    }

    /// Resolve before Update so a reader can never observe a stale layout.
    pub(crate) fn prepare(
        &mut self,
        stage: PoseStage,
        required: HistoryScope,
        binding: &SkeletonBankBinding,
        count: usize,
    ) {
        let mut scope = required.max(self.requested);
        let feet = match (binding.hip_joint_idx, binding.ankles_left_right) {
            (Some(hip), [Some(left), Some(right)])
                if hip < count && left < count && right < count =>
            {
                Some([hip, left, right])
            }
            _ => None,
        };
        if scope == HistoryScope::Feet && feet.is_none() {
            scope = HistoryScope::Disabled;
        }
        if self.joints == count
            && self.stage == stage
            && self.foot_joints == feet
            && self.scope() == scope
        {
            return;
        }
        self.clear();
        self.stage = stage;
        self.foot_joints = feet;
        self.joints = count;
        if self.scope() != scope {
            self.samples = match scope {
                HistoryScope::Disabled => Samples::Disabled,
                HistoryScope::Feet => Samples::Feet(Box::default()),
                HistoryScope::Full => Samples::Full(Vec::new()),
            };
        }
        if let Samples::Full(frames) = &mut self.samples {
            frames.resize(count * Self::CAPACITY, Mat4::IDENTITY);
        }
    }

    pub(crate) fn record(&mut self, dt: f32, mount: Quat, model: &[Mat4]) {
        if matches!(self.samples, Samples::Disabled) {
            return;
        }
        debug_assert_eq!(self.joints, model.len());
        if dt > 0. || self.is_empty() {
            self.time += dt.max(0.) as f64;
            self.latest = (self.latest + 1) % Self::CAPACITY;
            self.len = (self.len + 1).min(Self::CAPACITY);
        }
        self.mounts[self.latest] = mount;
        self.times[self.latest] = self.time;
        match &mut self.samples {
            Samples::Disabled => unreachable!(),
            Samples::Full(frames) => {
                let start = self.latest * self.joints;
                frames[start..start + self.joints].copy_from_slice(model);
            }
            Samples::Feet(frames) => {
                frames[self.latest] = self
                    .foot_joints
                    .unwrap()
                    .map(|j| model[j].w_axis.truncate())
            }
        }
    }
    /// Amend only the record for the displayed frame after physical overrides.
    pub fn publish(&mut self, binding: &SkeletonBankBinding, palette: &[Mat4]) {
        if self.stage != PoseStage::Published
            || self.is_empty()
            || self.joints != palette.len()
            || self.joints != binding.bind_model.len()
        {
            return;
        }
        match &mut self.samples {
            Samples::Disabled => {}
            Samples::Full(frames) => {
                let start = self.latest * self.joints;
                for ((dst, skin), bind) in frames[start..start + self.joints]
                    .iter_mut()
                    .zip(palette)
                    .zip(&binding.bind_model)
                {
                    *dst = *skin * *bind;
                }
            }
            Samples::Feet(frames) => {
                frames[self.latest] = self
                    .foot_joints
                    .unwrap()
                    .map(|j| (palette[j] * binding.bind_model[j].w_axis).truncate())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_binding() -> SkeletonBankBinding {
        SkeletonBankBinding {
            lod: None,
            hip_joint_idx: Some(0),
            ankles_left_right: [Some(1), Some(2)],
            joint_to_bank_bone: vec![],
            bind_trs: vec![],
            full_body: None,
            leg_bone_lengths: [[0.4; 2]; 2],
            bind_model: vec![Mat4::IDENTITY; 3],
        }
    }
    #[test]
    fn compact_positions_match_full_skeleton_and_follow_request_changes() {
        let mut binding = test_binding();
        binding.hip_joint_idx = Some(3);
        binding.ankles_left_right = [Some(0), Some(4)];
        binding.bind_model = (0..5)
            .map(|j| Mat4::from_translation(Vec3::Y * j as f32))
            .collect();
        let mut full = PoseHistory::default();
        let mut compact = PoseHistory::default();
        for i in 0..14 {
            let dt = if i == 5 { 0. } else { 0.04 };
            let mount = Quat::from_rotation_y(i as f32 * 0.21);
            let model = std::array::from_fn::<_, 5, _>(|j| {
                Mat4::from_rotation_translation(
                    mount,
                    Vec3::new(j as f32 * i as f32, j as f32, -2.),
                )
            });
            for (h, scope) in [
                (&mut full, HistoryScope::Full),
                (&mut compact, HistoryScope::Feet),
            ] {
                h.prepare(PoseStage::Published, scope, &binding, model.len());
                h.record(dt, mount, &model);
                if i % 2 == 0 {
                    h.publish(&binding, &model);
                }
            }
            assert_eq!(full.len(), compact.len());
            for mirror in [false, true] {
                assert_eq!(full.foot_features(mirror), compact.foot_features(mirror));
            }
            for j in [0, 3, 4] {
                assert_eq!(
                    full.joint_position(j, 0.017),
                    compact.joint_position(j, 0.017)
                );
            }
            assert_eq!(compact.joint_position(2, 0.), None);
            assert!(compact.frame(0).is_none());
            assert_eq!(full.frame(0).unwrap().1.len(), 5);
        }
        assert!(compact.foot_features(false).is_some());
        compact.request(HistoryScope::Full);
        compact.prepare(PoseStage::PostIk, HistoryScope::Feet, &binding, 5);
        assert_eq!(compact.scope(), HistoryScope::Full);
        assert!(compact.is_empty());
        compact.record(0.1, Quat::IDENTITY, &[Mat4::IDENTITY; 5]);
        assert!(compact.frame(0).is_some());
        compact.request(HistoryScope::Disabled);
        binding.ankles_left_right[1] = None;
        compact.prepare(PoseStage::PostIk, HistoryScope::Feet, &binding, 5);
        compact.record(0.1, Quat::IDENTITY, &[Mat4::IDENTITY; 5]);
        assert!(compact.is_empty());
        assert_eq!(compact.scope(), HistoryScope::Disabled);
    }

    #[test]
    fn history_uses_actual_hip_relative_joints_and_replaces_publication_in_place() {
        let binding = test_binding();
        let mut h = PoseHistory::default();
        h.prepare(PoseStage::Published, HistoryScope::Full, &binding, 3);
        let sample = |x: f32| {
            [
                Mat4::from_translation(Vec3::Y),
                Mat4::from_translation(Vec3::X * x),
                Mat4::from_translation(-Vec3::X),
            ]
        };
        h.record(0.1, Quat::IDENTITY, &sample(0.));
        assert!(h.foot_features(false).is_none());
        h.record(0.1, Quat::IDENTITY, &sample(0.2));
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
            0.1,
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            &sample(0.3),
        );
        let turning = h.foot_features(false).unwrap();
        assert!((turning[6] + 3.).abs() < 1e-5 && (turning[8] + 3.).abs() < 1e-5);
        assert_eq!(h.len(), 3);
        for i in 1..10 {
            h.record(0.1, Quat::IDENTITY, &sample(i as f32));
        }
        assert_eq!(h.len(), PoseHistory::CAPACITY);
        assert_eq!(h.joint_position(1, 10.).unwrap().x, 6.);
        h.prepare(PoseStage::PostIk, HistoryScope::Full, &binding, 3);
        h.record(0., Quat::IDENTITY, &sample(4.));
        assert_eq!(h.len(), 1);
        assert!(h.foot_features(false).is_none());
    }
}
