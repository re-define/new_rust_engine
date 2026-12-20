use super::RapierBackend;
use crate::backend::{JointDrive, JointLink, PhysicsInputBuffer};
use engine_core::EntityId;
use rapier3d::prelude::*;

const ANGULAR_AXES: [JointAxis; 3] = [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ];

impl RapierBackend {
    /// An animated parent is prescribed, so it cannot share the positional
    /// correction with its child. Project the spherical joint constraint after
    /// CCD and contact resolution, retaining the dynamic body's free rotation.
    /// Fully dynamic joints remain under the iterative solver's control.
    pub(super) fn project_kinematic_anchors(&mut self) {
        let mut ordered: Vec<(u64, ImpulseJointHandle)> = self
            .links
            .iter()
            .map(|(entity, &handle)| (entity.to_u64(), handle))
            .collect();
        ordered.sort_unstable_by_key(|&(id, _)| id);
        for (_, handle) in ordered {
            let Some(joint) = self.impulse_joints.get(handle) else {
                continue;
            };
            let parent = &self.bodies[joint.body1];
            if !parent.is_kinematic() {
                continue;
            }
            let fixed = parent.position() * joint.data.local_anchor1();
            let velocity = parent.velocity_at_point(&fixed);
            let child = &mut self.bodies[joint.body2];
            if !child.is_dynamic() {
                continue;
            }
            let free = child.position() * joint.data.local_anchor2();
            let error = fixed - free;
            if error.norm_squared() <= 1e-8 {
                continue;
            }
            let correction = velocity - child.velocity_at_point(&free);
            child.set_translation(*child.translation() + error, true);
            child.set_linvel(*child.linvel() + correction, true);
        }
    }

    pub(super) fn sync_joints(&mut self, inputs: &PhysicsInputBuffer) {
        if !inputs.remove_bodies.is_empty() {
            self.links
                .retain(|_, h| self.impulse_joints.get(*h).is_some());
        }
        for child in &inputs.remove_joints {
            if let Some(h) = self.links.remove(child) {
                self.impulse_joints.remove(h, true);
            }
        }
        self.apply_joint_links(&inputs.joints);
        self.apply_joint_drives(&inputs.drives);
    }

    fn apply_joint_links(&mut self, joints: &[(EntityId, JointLink)]) {
        for &(child, link) in joints {
            let (Some(a), Some(b)) = (
                self.entity_map.get(&link.parent),
                self.entity_map.get(&child),
            ) else {
                continue;
            };
            let (p, c) = (link.parent_anchor, link.child_anchor);
            if a.rb == b.rb || !p.is_finite() || !c.is_finite() {
                continue;
            }
            let mut joint = SphericalJointBuilder::new()
                .contacts_enabled(false)
                .local_anchor1(point![p.x, p.y, p.z])
                .local_anchor2(point![c.x, c.y, c.z]);
            if let Some(limit) = link.angular_limit.filter(|a| a.is_finite()) {
                let angle = limit.clamp(0., std::f32::consts::PI);
                for axis in ANGULAR_AXES {
                    joint = joint.limits(axis, [-angle, angle]);
                }
            }
            if let Some(h) = self.links.remove(&child) {
                self.impulse_joints.remove(h, true);
            }
            self.links
                .insert(child, self.impulse_joints.insert(a.rb, b.rb, joint, true));
        }
    }

    fn apply_joint_drives(&mut self, drives: &[JointDrive]) {
        for drive in drives {
            let Some(j) = self
                .links
                .get(&drive.child)
                .and_then(|h| self.impulse_joints.get_mut(*h))
            else {
                continue;
            };
            if !drive.relative_rotation.is_normalized()
                || !drive.stiffness.is_finite()
                || !drive.damping.is_finite()
            {
                continue;
            }
            if drive.stiffness <= 0. && drive.damping <= 0. {
                for axis in ANGULAR_AXES {
                    j.data.motor_axes.remove(axis.into());
                    j.data.set_motor_max_force(axis, 0.0);
                }
                continue;
            }
            let q = if drive.relative_rotation.w < 0.0 {
                -drive.relative_rotation
            } else {
                drive.relative_rotation
            };
            // Match Rapier 0.22's angular motor coordinate (`2 * asin(ang_err.imag[i])`).
            let angles = [
                2.0 * q.x.clamp(-1.0, 1.0).asin(),
                2.0 * q.y.clamp(-1.0, 1.0).asin(),
                2.0 * q.z.clamp(-1.0, 1.0).asin(),
            ];
            for (axis, angle) in ANGULAR_AXES.into_iter().zip(angles) {
                j.data.set_motor_max_force(axis, f32::MAX);
                j.data.set_motor_position(
                    axis,
                    angle,
                    drive.stiffness.max(0.),
                    drive.damping.max(0.),
                );
            }
            if drive.stiffness > 0. {
                self.bodies[j.body2].wake_up(true);
            }
        }
    }
}
