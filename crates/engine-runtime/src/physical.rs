//! Optional bone bodies. Simulation never writes the actor's Mover root or UAF source pose.
use crate::AgentActivity;
use engine_assets::SkeletonAsset;
use engine_core::{EntityId, EntityTags};
use engine_physics::{JointDrive, JointLink, PhysicsInputBuffer};
use engine_uaf::{ContactReport, FullBodyRig};
use engine_world::World;
use glam::Mat4;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug)]
pub struct BoneCollider {
    pub owner: EntityId,
    pub joint: usize,
    /// Dynamic body contribution to the displayed pose.
    pub weight: f32,
    /// Zero stiffness and damping give a freely swinging joint.
    pub stiffness: f32,
    pub damping: f32,
}
#[derive(Default)]
pub(crate) struct PhysicalPose {
    bindings: Vec<(EntityId, BoneCollider)>,
    source: Vec<Mat4>,
    displayed: Vec<Mat4>,
    pub previous: Vec<Mat4>,
}
pub(crate) fn reconcile(
    world: &mut World,
    poses: &mut HashMap<EntityId, PhysicalPose>,
    tick: &mut u64,
    changed: &[EntityId],
) {
    let since = *tick;
    *tick = world.change_tick();
    // A membership change can affect joint ownership. Otherwise visit only
    // bodies whose owner changed activity or received a residency event.
    let rebuild = world.query_changed::<BoneCollider>(since).next().is_some()
        || world
            .removed_since::<BoneCollider>(since)
            .is_none_or(|mut it| it.next().is_some())
        || world
            .removed_since::<AgentActivity>(since)
            .is_none_or(|mut it| it.next().is_some());
    if !rebuild {
        if poses.is_empty() {
            return;
        }
        let mut owners = std::collections::BTreeSet::new();
        for &owner in changed {
            if poses.contains_key(&owner) {
                owners.insert(owner.to_u64());
            }
        }
        for id in world.simulation_changes() {
            if let Some(b) = world.component::<BoneCollider>(id) {
                owners.insert(b.owner.to_u64());
            }
        }
        if owners.is_empty() {
            return;
        }
        for raw in owners {
            let id = EntityId::from_u64(raw);
            if let Some(pose) = poses.get(&id)
                && let Some(active) = world
                    .component::<AgentActivity>(id)
                    .map(|a| a.systems.physics)
            {
                for &(body, _) in &pose.bindings {
                    world.set_entity_sim_active(body, active);
                }
            }
        }
        return;
    }
    for state in poses.values_mut() {
        state.bindings.clear();
    }
    let mut changes = vec![];
    for (body, &binding) in world.query::<BoneCollider>() {
        if body == binding.owner {
            continue;
        }
        let active = world
            .component::<AgentActivity>(binding.owner)
            .map(|a| a.systems.physics);
        if let Some(enabled) = active {
            poses
                .entry(binding.owner)
                .or_default()
                .bindings
                .push((body, binding));
            if world
                .get_row(body)
                .is_some_and(|r| r.tags.contains(EntityTags::PHYSICS_ACTIVE) == enabled)
            {
                continue;
            }
        }
        changes.push((body, active));
    }
    for (body, active) in changes {
        if let Some(enabled) = active {
            world.set_entity_sim_active(body, enabled);
        } else {
            world.despawn(body);
        }
    }
    poses.retain(|_, p| !p.bindings.is_empty());
}
pub(crate) struct PoseConstraints<'a> {
    pub rig: Option<&'a FullBodyRig>,
    pub contacts: &'a ContactReport,
    pub reset: bool,
}

impl PhysicalPose {
    /// PrePhysics phase: extracts model-space source bone poses from the evaluated UAF palette
    /// and submits kinematic bone targets, teleports, and dynamic `JointDrive` motors before
    /// `PhysicsSimulation` runs.
    pub fn prepare_targets(
        &mut self,
        world: &World,
        skeleton: &SkeletonAsset,
        palette: &[Mat4],
        input: &mut PhysicsInputBuffer,
        reset: bool,
    ) {
        let Some(owner) = self.bindings.first().map(|(_, b)| b.owner) else {
            return;
        };
        let Some(activity) = world.component::<AgentActivity>(owner) else {
            return;
        };
        if !activity.systems.physics {
            self.source.clear();
            return;
        }
        let Some(row) = world.get_row(owner) else {
            return;
        };
        let origin = world.world_position(owner).unwrap();
        let root = row.transform.rot();
        let scale = row.transform.scl();
        if scale.abs().min_element() < 1e-6 || skeleton.inverse_bind_matrices.len() != palette.len()
        {
            self.source.clear();
            return;
        }
        self.source.clear();
        self.source.extend(
            palette
                .iter()
                .zip(&skeleton.inverse_bind_matrices)
                .map(|(skin, ibm)| *skin * ibm.inverse()),
        );
        for (i, &pose) in self.source.iter().enumerate() {
            if let Some(&(id, binding)) = self.bindings.iter().find(|(_, b)| b.joint == i)
                && let Some(body) = world.get_row(id)
            {
                let (_, q, t) = pose.to_scale_rotation_translation();
                if reset {
                    input
                        .teleports
                        .push((id, origin + (root * (scale * t)).as_dvec3()));
                }
                if body.tags.contains(EntityTags::KINEMATIC) {
                    input.pose_targets.push((
                        id,
                        origin + (root * (scale * t)).as_dvec3(),
                        (root * q).normalize(),
                    ));
                } else if body.tags.contains(EntityTags::DYNAMIC_BODY)
                    && let Some(link) = world.component::<JointLink>(id)
                    && let Some(parent) = world.component::<BoneCollider>(link.parent)
                    && parent.owner == owner
                    && parent.joint < self.source.len()
                {
                    let parent_q = self.source[parent.joint].to_scale_rotation_translation().1;
                    input.drives.push(JointDrive {
                        child: id,
                        relative_rotation: (parent_q.inverse() * q).normalize(),
                        stiffness: binding.stiffness,
                        damping: binding.damping,
                    });
                }
            }
        }
    }

    /// PostPhysics / EndPhysics phase: blends synced dynamic rigid-body transforms back into
    /// the displayed skin palette while preserving connected limb pivots and contact locks.
    pub fn blend_physics(
        &mut self,
        world: &World,
        skeleton: &SkeletonAsset,
        palette: &mut [Mat4],
        constraints: PoseConstraints<'_>,
    ) {
        let Some(owner) = self.bindings.first().map(|(_, b)| b.owner) else {
            return;
        };
        let Some(activity) = world.component::<AgentActivity>(owner) else {
            return;
        };
        if !activity.systems.physics {
            if !activity.systems.animation && self.previous.len() == palette.len() {
                palette.copy_from_slice(&self.previous);
            } else {
                self.previous.clear();
            }
            return;
        }
        let Some(row) = world.get_row(owner) else {
            return;
        };
        let origin = world.world_position(owner).unwrap();
        let root = row.transform.rot();
        let scale = row.transform.scl();
        if scale.abs().min_element() < 1e-6 || skeleton.inverse_bind_matrices.len() != palette.len()
        {
            return;
        }
        if self.source.len() != palette.len() {
            self.source.clear();
            self.source.extend(
                palette
                    .iter()
                    .zip(&skeleton.inverse_bind_matrices)
                    .map(|(skin, ibm)| *skin * ibm.inverse()),
            );
        }
        self.displayed.clear();
        for (i, &pose) in self.source.iter().enumerate() {
            let mut output = match skeleton.parents[i] {
                Some(parent) if (parent as usize) < i => {
                    let p = parent as usize;
                    self.displayed[p] * self.source[p].inverse() * pose
                }
                _ => pose,
            };
            if let Some(&(id, binding)) = self.bindings.iter().find(|(_, b)| b.joint == i)
                && let Some(body) = world.get_row(id)
                && body.tags.contains(EntityTags::DYNAMIC_BODY)
            {
                let linked = world
                    .component::<JointLink>(id)
                    .and_then(|link| world.component::<BoneCollider>(link.parent))
                    .is_some_and(|parent| {
                        parent.owner == owner && parent.joint < self.source.len()
                    });
                let (s, r, p) = output.to_scale_rotation_translation();
                let local_p = (root.inverse()
                    * (world.world_position(id).unwrap() - origin).as_vec3())
                    / scale;
                let local_q = root.inverse() * body.transform.rot();
                let locked = constraints
                    .rig
                    .map_or(0., |rig| rig.lock_weight(i, constraints.contacts));
                let weight = if constraints.reset {
                    0.
                } else {
                    binding.weight.clamp(0., 1.) * (1. - locked)
                };
                output = Mat4::from_scale_rotation_translation(
                    s,
                    r.normalize().slerp(local_q, weight),
                    // Never blend last submission's world translation into
                    // this frame's connected limb. The current parent and
                    // bind offset define its pivot, even on a fast turn.
                    if linked { p } else { p.lerp(local_p, weight) },
                );
            }
            self.displayed.push(output);
            palette[i] = output * skeleton.inverse_bind_matrices[i];
        }
        self.previous.clear();
        self.previous.extend_from_slice(palette);
    }
}
