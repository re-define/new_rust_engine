use super::{
    BodyKind, DVec3, EntityId, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsShape, Proxy,
    ProxyPartition, ProxySlot, Quat, QueryView, STATIC_ORIGIN_REBASE_THRESHOLD_M, Vec3,
    extrapolate_pose,
};
use crate::geometry::{local_pose, next_origin, substep_pose};
use engine_core::time::FIXED_DT;
use rapier3d::prelude::{Isometry, Translation};
use std::collections::HashMap;

#[derive(Default)]
pub struct QueryWorld {
    pub(super) origin: DVec3,
    pub(super) static_origin: DVec3,
    pub(super) statics: ProxyPartition,
    pub(super) dynamics: ProxyPartition,
    pub(super) by_entity: HashMap<EntityId, ProxySlot>,
    pub(super) samples: Vec<Isometry<f32>>,
    sampled: Vec<u32>,
    frame_steps: u32,
    pub(super) intermediate_steps: usize,
}

impl QueryWorld {
    pub fn view(&self) -> QueryView<'_> {
        QueryView::new(self)
    }

    pub fn len(&self) -> usize {
        self.statics.proxies.len() + self.dynamics.proxies.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn origin(&self) -> DVec3 {
        self.origin
    }
    pub fn static_origin(&self) -> DVec3 {
        self.static_origin
    }

    pub(super) fn proxy(&self, loc: ProxySlot) -> &Proxy {
        if loc.is_static {
            &self.statics.proxies[loc.slot as usize]
        } else {
            &self.dynamics.proxies[loc.slot as usize]
        }
    }

    fn proxy_mut(&mut self, loc: ProxySlot) -> &mut Proxy {
        if loc.is_static {
            &mut self.statics.proxies[loc.slot as usize]
        } else {
            &mut self.dynamics.proxies[loc.slot as usize]
        }
    }

    fn mark(&mut self, loc: ProxySlot) {
        if loc.is_static {
            self.statics.mark(loc.slot);
        } else {
            self.dynamics.mark(loc.slot);
        }
    }

    fn refit(&mut self) {
        self.statics.refit(&[], 0);
        self.dynamics.refit(&self.samples, self.intermediate_steps);
    }

    fn remove(&mut self, id: EntityId) {
        let Some(loc) = self.by_entity.remove(&id) else {
            return;
        };
        let moved = if loc.is_static {
            self.statics.remove(loc.slot)
        } else {
            self.dynamics.remove(loc.slot)
        };
        if let Some(moved_id) = moved {
            self.by_entity.insert(moved_id, loc);
        }
    }

    fn apply_dynamic_extrapolation_for(&mut self, slot: u32) {
        let steps = self.frame_steps;
        let origin = self.origin;
        let p = &mut self.dynamics.proxies[slot as usize];
        if p.kind != BodyKind::Dynamic {
            return;
        }
        let base_pose = local_pose(origin, p.position, p.rotation);
        p.prev_pose = base_pose;
        if steps == 0 || !p.needs_dynamic_extrapolation(FIXED_DT) {
            if p.pose != base_pose || p.samples.is_some() {
                p.pose = base_pose;
                p.samples = None;
                self.dynamics.mark(slot);
            }
            return;
        }
        let final_pose = extrapolate_pose(
            origin,
            p.position,
            p.rotation,
            p.linvel,
            p.angvel,
            FIXED_DT * steps as f32,
        );
        if self.intermediate_steps > 0 {
            let start = self.samples.len();
            self.samples.extend((1..steps).map(|k| {
                extrapolate_pose(
                    origin,
                    p.position,
                    p.rotation,
                    p.linvel,
                    p.angvel,
                    FIXED_DT * k as f32,
                )
            }));
            p.samples = Some(start);
            self.sampled.push(slot);
        } else {
            p.samples = None;
        }
        p.pose = final_pose;
        self.dynamics.mark(slot);
    }

    /// Apply streaming, scene edits, and already known platform trajectories before movement.
    /// Works on the very first frame and on frames without a fixed step.
    pub fn sync_inputs(&mut self, input: &PhysicsInputBuffer, steps: u32) {
        for index in self.sampled.drain(..) {
            if let Some(p) = self.dynamics.proxies.get_mut(index as usize)
                && p.samples.take().is_some()
            {
                self.dynamics.mark(index);
            }
        }
        self.samples.clear();
        self.frame_steps = steps;
        self.intermediate_steps = steps.saturating_sub(1) as usize;
        // Reset start-of-frame poses so stationary platforms report zero `support_delta`.
        for p in &mut self.dynamics.proxies {
            p.prev_pose = p.pose;
        }
        for &id in &input.remove_bodies {
            self.remove(id);
        }
        if let Some(viewer) = input.viewer_origin {
            let new_origin = next_origin(self.origin, viewer);
            if new_origin != self.origin {
                let old_origin = self.origin;
                self.origin = new_origin;
                self.dynamics.rebase(old_origin, new_origin);
            }
            if self.statics.proxies.is_empty() {
                self.static_origin = self.origin;
            } else if viewer.is_finite()
                && (viewer - self.static_origin).length() > STATIC_ORIGIN_REBASE_THRESHOLD_M
            {
                let old_static = self.static_origin;
                self.static_origin = self.origin;
                self.statics.rebase(old_static, self.static_origin);
            }
        }
        for spawn in &input.spawn_bodies {
            let std::collections::hash_map::Entry::Vacant(entry) =
                self.by_entity.entry(spawn.entity)
            else {
                continue;
            };
            let is_static = spawn.kind == BodyKind::Static;
            let part_origin = if is_static {
                self.static_origin
            } else {
                self.origin
            };
            let pose = local_pose(part_origin, spawn.position, spawn.rotation);
            let partition = if is_static {
                &mut self.statics
            } else {
                &mut self.dynamics
            };
            let slot = partition.proxies.len() as u32;
            entry.insert(ProxySlot { is_static, slot });
            partition.proxies.push(Proxy {
                id: spawn.entity,
                kind: spawn.kind,
                owner: None,
                memberships: u32::MAX,
                filter: u32::MAX,
                surface: None,
                shape: spawn.shape.clone(),
                position: spawn.position,
                rotation: spawn.rotation,
                pose,
                prev_pose: pose,
                linvel: spawn.linear_velocity,
                angvel: spawn.angular_velocity,
                samples: None,
            });
            partition.mark_structural(slot);
        }
        for &(id, owner) in &input.bone_owners {
            if let Some(&loc) = self.by_entity.get(&id) {
                self.proxy_mut(loc).owner = Some(owner);
            }
        }
        for &(id, memberships, filter) in &input.collision_filters {
            if let Some(&loc) = self.by_entity.get(&id) {
                let p = self.proxy_mut(loc);
                p.memberships = memberships;
                p.filter = filter;
            }
        }
        for &(id, impulse) in &input.trigger_zones {
            if let Some(&loc) = self.by_entity.get(&id) {
                self.proxy_mut(loc).surface = Some(impulse);
            }
        }
        // Build velocity-predicted substep samples for fast-moving dynamic rigid bodies.
        for slot in 0..self.dynamics.proxies.len() as u32 {
            if self.dynamics.proxies[slot as usize].kind == BodyKind::Dynamic {
                self.apply_dynamic_extrapolation_for(slot);
            }
        }
        self.apply_edits(
            &input.pose_targets,
            &input.teleports,
            &input.shape_changes,
            true,
        );
    }

    /// Publish newly produced character and bone poses without replaying the frame inputs.
    pub fn sync_edits(
        &mut self,
        targets: &[(EntityId, DVec3, Quat)],
        teleports: &[(EntityId, DVec3)],
        shapes: &[(EntityId, PhysicsShape)],
    ) {
        self.apply_edits(targets, teleports, shapes, false);
    }

    fn apply_edits(
        &mut self,
        targets: &[(EntityId, DVec3, Quat)],
        teleports: &[(EntityId, DVec3)],
        shapes: &[(EntityId, PhysicsShape)],
        sample: bool,
    ) {
        for (id, shape) in shapes {
            if let Some(&loc) = self.by_entity.get(id) {
                self.proxy_mut(loc).shape = shape.clone();
                self.mark(loc);
            }
        }
        for &(id, position, rotation) in targets {
            let Some(&loc) = self.by_entity.get(&id) else {
                continue;
            };
            if loc.is_static {
                let pose = local_pose(self.static_origin, position, rotation);
                let p = &mut self.statics.proxies[loc.slot as usize];
                if p.pose == pose && p.position == position {
                    continue;
                }
                p.position = position;
                p.rotation = rotation;
                p.pose = pose;
                p.prev_pose = pose;
                self.statics.mark(loc.slot);
            } else {
                let pose = local_pose(self.origin, position, rotation);
                let p = &mut self.dynamics.proxies[loc.slot as usize];
                if p.kind == BodyKind::Dynamic {
                    continue;
                }
                if p.pose == pose && p.position == position {
                    continue;
                }
                if sample {
                    p.prev_pose = p.pose;
                }
                if sample && p.kind == BodyKind::Kinematic && self.intermediate_steps > 0 {
                    let count = self.intermediate_steps as u32 + 1;
                    p.samples = Some(self.samples.len());
                    self.sampled.push(loc.slot);
                    self.samples
                        .extend((1..count).map(|step| substep_pose(&p.pose, &pose, step, count)));
                } else {
                    p.samples = None;
                }
                p.position = position;
                p.rotation = rotation;
                p.pose = pose;
                self.dynamics.mark(loc.slot);
            }
        }
        for &(id, position) in teleports {
            if let Some(&loc) = self.by_entity.get(&id) {
                let part_origin = if loc.is_static {
                    self.static_origin
                } else {
                    self.origin
                };
                let d = (position - part_origin).as_vec3();
                let p = self.proxy_mut(loc);
                p.position = position;
                p.pose.translation = Translation::new(d.x, d.y, d.z);
                p.prev_pose = p.pose;
                p.linvel = Vec3::ZERO;
                p.angvel = Vec3::ZERO;
                p.samples = None;
                self.mark(loc);
            }
        }
        self.refit();
    }

    /// Import the latest completed rigid bodies and their velocities. Never overwrite authored
    /// static/kinematic poses or interpolate the display pose into the gameplay world.
    pub fn sync_dynamics(&mut self, output: &PhysicsOutputBuffer) {
        self.sync_dynamics_inner(output, true);
    }

    /// Stage completed dynamic rigid body poses and velocities ahead of an imminent `sync_inputs`
    /// call without performing redundant velocity extrapolation or an extra QBVH refit.
    pub fn sync_dynamics_staged(&mut self, output: &PhysicsOutputBuffer) {
        self.sync_dynamics_inner(output, false);
    }

    fn sync_dynamics_inner(&mut self, output: &PhysicsOutputBuffer, extrapolate_and_refit: bool) {
        for sample in &output.bodies {
            let Some(&loc) = self.by_entity.get(&sample.entity) else {
                continue;
            };
            if loc.is_static {
                continue;
            }
            let p = &mut self.dynamics.proxies[loc.slot as usize];
            if p.kind != BodyKind::Dynamic {
                continue;
            }
            p.position = sample.position;
            p.rotation = sample.rotation;
            p.linvel = sample.linear_velocity;
            p.angvel = sample.angular_velocity;
            if extrapolate_and_refit {
                self.apply_dynamic_extrapolation_for(loc.slot);
            } else {
                p.pose = local_pose(self.origin, sample.position, sample.rotation);
                self.dynamics.mark(loc.slot);
            }
        }
        if extrapolate_and_refit {
            self.dynamics.refit(&self.samples, self.intermediate_steps);
        }
    }
}
