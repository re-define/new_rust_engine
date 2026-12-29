//! Contact solve in mesh space, after graph blending and before skinning.
//! A shared pelvis and spine absorb reach error, followed by rigid two-link
//! solves. No world transform, capsule or input animation channel is modified.
use crate::TraversalPose;
use engine_assets::SkeletonAsset;
use glam::{Mat4, Quat, Vec3};

/// Measurements at the palm/sole surface, in metres, in probe contact order.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContactReport {
    pub weights: [f32; 4],
    pub before: [f32; 4],
    pub after: [f32; 4],
}

#[derive(Clone, Debug)]
struct Branch {
    joint: usize,
    descendants: Vec<usize>,
}

fn position(m: &Mat4) -> Vec3 {
    m.w_axis.truncate()
}

impl Branch {
    fn build(skeleton: &SkeletonAsset, joint: usize) -> Self {
        let mut descendants = vec![joint];
        for (i, &parent) in skeleton.parents.iter().enumerate().skip(joint + 1) {
            if parent.is_some_and(|p| descendants.contains(&(p as usize))) {
                descendants.push(i);
            }
        }
        Self { joint, descendants }
    }

    fn point(&self, global: &[Mat4]) -> Vec3 {
        position(&global[self.joint])
    }

    fn rotate(&self, global: &mut [Mat4], rotation: Quat) {
        let pivot = self.point(global);
        let transform = Mat4::from_rotation_translation(rotation, pivot - rotation * pivot);
        for &i in &self.descendants {
            global[i] = transform * global[i];
        }
    }
}

#[derive(Clone, Debug)]
struct Limb {
    upper: Branch,
    lower: Branch,
    tip: Branch,
}

impl Limb {
    fn build(skeleton: &SkeletonAsset, tip: usize) -> Option<Self> {
        let parent = |joint: usize| {
            skeleton
                .parents
                .get(joint)
                .copied()
                .flatten()
                .map(usize::from)
                .filter(|i| *i < joint)
        };
        let lower = parent(tip)?;
        let upper = parent(lower)?;
        Some(Self {
            upper: Branch::build(skeleton, upper),
            lower: Branch::build(skeleton, lower),
            tip: Branch::build(skeleton, tip),
        })
    }

    fn solve(&self, global: &mut [Mat4], target: Vec3, rotation: Quat, pole: Vec3) {
        let base = self.upper.point(global);
        let mid = self.lower.point(global);
        let end = self.tip.point(global);
        let upper = base.distance(mid);
        let lower = mid.distance(end);
        if upper.min(lower) < 1e-4 {
            return;
        }
        let delta = target - base;
        let Some(axis) = delta.try_normalize() else {
            return;
        };
        let distance = delta
            .length()
            .clamp((upper - lower).abs() + 0.0001, upper + lower - 0.0001);
        // Keep the authored bending plane. Use a pole for a straight arm or
        // knee, where projecting the middle joint alone is ill-conditioned.
        let pole = pole
            .reject_from_normalized(axis)
            .try_normalize()
            .unwrap_or_else(|| axis.any_orthonormal_vector());
        let bend = (mid - base).reject_from_normalized(axis);
        let bend = (bend + pole * (0.04 - bend.length()).max(0.))
            .try_normalize()
            .unwrap_or(pole);
        let along = (upper * upper - lower * lower + distance * distance) / (2. * distance);
        let elbow = base + axis * along + bend * (upper * upper - along * along).max(0.).sqrt();
        let swing =
            |from: Vec3, to: Vec3| Quat::from_rotation_arc(from.normalize(), to.normalize());
        self.upper.rotate(global, swing(mid - base, elbow - base));
        self.lower.rotate(
            global,
            swing(
                self.tip.point(global) - self.lower.point(global),
                base + axis * distance - elbow,
            ),
        );
        let current = global[self.tip.joint]
            .to_scale_rotation_translation()
            .1
            .normalize();
        self.tip.rotate(global, rotation * current.inverse());
    }
}

#[derive(Clone, Copy)]
struct Goal {
    target: Vec3,
    rotation: Quat,
    pole: Vec3,
    offset: Vec3,
    padding: Vec3,
    reach: f32,
    weight: f32,
}

#[derive(Clone, Debug)]
pub struct FullBodyRig {
    pelvis: Branch,
    spine: Option<Branch>,
    limbs: [Option<Limb>; 4],
}

impl FullBodyRig {
    // Tip parents are retained by the compiler's ancestor closure.
    pub(crate) fn require_joints(&self, keep: &mut [bool]) {
        keep[self.pelvis.joint] = true;
        if let Some(spine) = &self.spine {
            keep[spine.joint] = true;
        }
        for limb in self.limbs.iter().flatten() {
            keep[limb.tip.joint] = true;
        }
    }

    pub(crate) fn for_joints(&self, keep: &[bool]) -> Self {
        let mut rig = self.clone();
        let prune = |branch: &mut Branch| branch.descendants.retain(|&j| keep[j]);
        prune(&mut rig.pelvis);
        if let Some(spine) = &mut rig.spine {
            prune(spine);
        }
        for limb in rig.limbs.iter_mut().flatten() {
            prune(&mut limb.upper);
            prune(&mut limb.lower);
            prune(&mut limb.tip);
        }
        rig
    }

    pub(crate) fn bind(
        skeleton: &SkeletonAsset,
        hip: Option<usize>,
        feet: [Option<usize>; 2],
    ) -> Option<Self> {
        let pelvis = Branch::build(skeleton, hip?);
        let wrist = |side: &str, short: &str| {
            skeleton.joint_names.iter().position(|name| {
                let name = name.to_ascii_lowercase();
                (name.contains("wrist") || name.contains("hand"))
                    && (name.contains(side)
                        || name.ends_with(&format!("_{short}"))
                        || name.starts_with(&format!("{short}_")))
            })
        };
        let limbs = [wrist("right", "r"), wrist("left", "l"), feet[0], feet[1]].map(|tip| {
            let limb = Limb::build(skeleton, tip?)?;
            pelvis
                .descendants
                .contains(&limb.upper.joint)
                .then_some(limb)
        });
        let spine = pelvis
            .descendants
            .iter()
            .copied()
            .find(|&j| {
                let name = skeleton.joint_names[j].to_ascii_lowercase();
                name.contains("spine") || name.contains("chest")
            })
            .map(|i| Branch::build(skeleton, i));
        Some(Self {
            pelvis,
            spine,
            limbs,
        })
    }

    /// The anchor is the world-space FK ankle, not the Mover pivot. Preserve
    /// the lift and sole angle from the authored pose. Only horizontal drift
    /// is corrected here; terrain and recoil already adjust vertical reach.
    pub(crate) fn plant_feet(
        &self,
        global: &mut [Mat4],
        root: glam::DVec3,
        mesh_to_world: Quat,
        forward: Vec3,
        anchors: &mut [Option<glam::DVec3>; 2],
        weights: [f32; 2],
    ) {
        let inverse = mesh_to_world.inverse();
        for (i, anchor) in anchors.iter_mut().enumerate() {
            let Some(leg) = &self.limbs[2 + i] else {
                continue;
            };
            let w = weights[i];
            if w <= 0. {
                *anchor = None;
                continue;
            }
            let ankle = leg.tip.point(global);
            let world = root + (mesh_to_world * ankle).as_dvec3();
            let mut drift = (*anchor.get_or_insert(world) - world).as_vec3();
            drift.y = 0.;
            let distance = drift.length();
            if distance < 0.0001 {
                continue;
            }
            let knee = leg.lower.point(global);
            let reach = knee.distance(ankle) + knee.distance(leg.upper.point(global));
            // A cut, teleport or pivot can move the anchor outside the
            // support region. Release progressively before rebasing it.
            let ratio = distance / reach.max(0.001);
            let weight = w * (2. - ratio * 8.).clamp(0., 1.);
            if weight <= 0. {
                *anchor = None;
                continue;
            }
            let rotation = global[leg.tip.joint]
                .to_scale_rotation_translation()
                .1
                .normalize();
            leg.solve(
                global,
                ankle + inverse * drift * weight,
                rotation,
                inverse * forward,
            );
        }
    }

    /// Physical pose blending must respect high-priority hand and foot locks.
    pub fn lock_weight(&self, joint: usize, report: &ContactReport) -> f32 {
        self.limbs
            .iter()
            .zip(report.weights)
            .filter_map(|(limb, w)| {
                (w > 0.
                    && limb.as_ref().is_some_and(|l| {
                        l.upper.descendants.contains(&joint)
                            || self.spine.as_ref().is_some_and(|s| {
                                s.joint == joint && s.descendants.contains(&l.upper.joint)
                            })
                            || self.pelvis.joint == joint
                    }))
                .then_some(w)
            })
            .fold(0., f32::max)
    }

    pub(crate) fn solve(
        &self,
        global: &mut [Mat4],
        pose: &TraversalPose,
        weights: [f32; 4],
    ) -> ContactReport {
        let mut report = ContactReport::default();
        let side = pose.forward.cross(pose.up);
        let goals: [Option<Goal>; 4] = std::array::from_fn(|i| {
            let limb = self.limbs[i].as_ref()?;
            let weight = weights[i];
            if weight <= 0. {
                return None;
            }
            let hand = i < 2;
            let outward = if i % 2 == 0 { side } else { -side };
            let pole = if hand {
                outward - pose.forward * 0.55
            } else {
                pose.forward + outward * 0.22
            };
            let tip = global[limb.tip.joint];
            let current = tip.to_scale_rotation_translation().1.normalize();
            // Align the long axis of the palm or shoe. Preserve the authored
            // twist, including the distinction between left and right hands.
            let axis = (pose.forward - pose.up * if hand { 0.12 } else { 0.48 }).normalize();
            let aim = Quat::from_rotation_arc(current * Vec3::Y, axis) * current;
            let rotation = current.slerp(aim, weight).normalize();
            let offset = if hand {
                Vec3::Y * 0.056
            } else {
                Vec3::new(0., 0.052, 0.02)
            };
            let padding = pose.up * if hand { 0.058 } else { 0.078 };
            let surface = tip.transform_point3(offset) - padding;
            let target = surface.lerp(pose.targets[i], weight) + padding - rotation * offset;
            let mid = limb.lower.point(global);
            let reach = limb.upper.point(global).distance(mid) + mid.distance(position(&tip));
            report.weights[i] = weight;
            report.before[i] = surface.distance(pose.targets[i]);
            Some(Goal {
                target,
                rotation,
                pole,
                offset,
                padding,
                reach,
                weight,
            })
        });
        let strength = report.weights.into_iter().fold(0., f32::max);
        if strength <= 0. {
            return report;
        }
        let original = self.pelvis.point(global);
        // Project the active reach constraints together. Splitting the arm
        // correction between the spine and pelvis leaves planted feet stable.
        let mut twist = 0.;
        for _ in 0..8 {
            let (mut shift, mut axis, mut total) = (Vec3::ZERO, Vec3::ZERO, 0.);
            for (i, (limb, goal)) in self.limbs.iter().zip(goals).enumerate() {
                let (Some(limb), Some(g)) = (limb, goal) else {
                    continue;
                };
                let base = limb.upper.point(global);
                let delta = g.target - base;
                let slack = (g.reach - 0.002).max(0.);
                if delta.length_squared() <= slack * slack {
                    continue;
                }
                let error = (delta - delta.clamp_length_max(slack)) * g.weight;
                shift += error;
                total += g.weight;
                if i < 2
                    && let Some(spine) = &self.spine
                {
                    let lever = base - spine.point(global);
                    axis += lever.cross(error) / (lever.length_squared() + 0.04);
                }
            }
            if total < 0.001 {
                break;
            }
            if let Some(spine) = &self.spine {
                let turn = (axis * (0.36 / total))
                    .clamp_length_max((0.50 * strength - twist).clamp(0., 0.14));
                twist += turn.length();
                spine.rotate(global, Quat::from_scaled_axis(turn));
            }
            let offset = self.pelvis.point(global) - original;
            let shift =
                (offset + shift * (0.80 / total)).clamp_length_max(0.44 * strength) - offset;
            for &j in &self.pelvis.descendants {
                global[j].w_axis += shift.extend(0.);
            }
        }
        for (i, (limb, goal)) in self.limbs.iter().zip(goals).enumerate() {
            if let (Some(limb), Some(g)) = (limb, goal) {
                limb.solve(global, g.target, g.rotation, g.pole);
                let surface = global[limb.tip.joint].transform_point3(g.offset) - g.padding;
                report.after[i] = surface.distance(pose.targets[i]);
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foot_anchor_tracks_the_ankle_in_large_coordinates_and_releases_on_teleport() {
        let skeleton = SkeletonAsset {
            name: "leg".into(),
            joint_names: ["hips", "thigh_r", "calf_r", "foot_r"]
                .map(String::from)
                .to_vec(),
            parents: vec![None, Some(0), Some(1), Some(2)],
            bind_local_transforms: vec![Mat4::IDENTITY; 4],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 4],
        };
        let rig = FullBodyRig::bind(&skeleton, Some(0), [Some(3), None]).unwrap();
        let rest = [
            Vec3::new(0., 0.8, 0.),
            Vec3::new(0.1, 0.8, 0.),
            Vec3::new(0.1, 0.5, 0.14),
            Vec3::new(0.1, 0.2, 0.02),
        ]
        .map(Mat4::from_translation);
        let root = glam::DVec3::new(50_000_000., 8., -1_000_000.);
        let yaw = Quat::from_rotation_y(1.05);
        let mut model = rest;
        let mut anchors = [None; 2];
        let solve = |m: &mut [Mat4], p, anchors: &mut _| {
            rig.plant_feet(m, p, yaw, yaw * Vec3::Z, anchors, [1.; 2])
        };
        solve(&mut model, root, &mut anchors);
        let initial = anchors[0].unwrap();
        assert_ne!(initial, root);
        assert!(anchors[1].is_none());
        let forward = root + glam::DVec3::new(0.035, 0., -0.011);
        solve(&mut model, forward, &mut anchors);
        assert!((forward + (yaw * position(&model[3])).as_dvec3()).distance(initial) < 0.0001);
        assert!(model[3].x_axis.abs_diff_eq(rest[3].x_axis, 0.00001));
        model = rest;
        solve(&mut model, root + glam::DVec3::Y * 0.25, &mut anchors);
        assert_eq!(rest, model);
        solve(&mut model, root + glam::DVec3::X * 2., &mut anchors);
        assert_eq!(rest, model);
        assert!(anchors[0].is_none());
    }

    #[test]
    fn missing_chains_are_inactive_and_unreachable_contacts_do_not_stretch_bones() {
        // A straight right arm with no left arm or leg chains.
        let skeleton = SkeletonAsset {
            name: "partial".into(),
            joint_names: ["hips", "spine", "shoulder", "elbow", "hand_r"]
                .map(String::from)
                .to_vec(),
            parents: vec![None, Some(0), Some(1), Some(2), Some(3)],
            bind_local_transforms: vec![Mat4::IDENTITY; 5],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 5],
        };
        let rig = FullBodyRig::bind(&skeleton, Some(0), [None; 2]).unwrap();
        let start = [
            Vec3::ZERO,
            Vec3::Z * 0.3,
            Vec3::Z * 0.5,
            Vec3::Z * 0.5 - Vec3::Y * 0.3,
            Vec3::Z * 0.5 - Vec3::Y * 0.6,
        ]
        .map(Mat4::from_translation);
        let mut model = start;
        let mut pose = TraversalPose::test_vault(0.4);
        pose.targets[0] = Vec3::new(0., -3., 0.5);
        let off = rig.solve(&mut model, &pose, [0., 1., 1., 1.]);
        assert_eq!(off.weights, [0.; 4]);
        assert_eq!(start, model);

        let on = rig.solve(&mut model, &pose, [1.; 4]);
        assert_eq!(on.weights, [1., 0., 0., 0.]);
        assert!(on.after[0] < on.before[0] && on.after[0] > 1.);
        assert!(position(&model[0]).length() <= 0.44001);
        for (before, after) in start.windows(2).zip(model.windows(2)) {
            let length = |pair: &[Mat4]| position(&pair[0]).distance(position(&pair[1]));
            assert!((length(before) - length(after)).abs() < 1e-5);
        }
        assert!(model.iter().all(|m| m.is_finite()));
    }
}
