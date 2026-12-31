use super::{Proxy, ProxyPartition, ProxySlot, QueryView, STATIC_ORIGIN_REBASE_THRESHOLD_M};
use crate::geometry::{local_pose, next_origin, substep_pose};
use crate::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsShape};
use engine_core::{EntityId, time::FIXED_DT};
use glam::{DVec3, Quat, Vec3};
use rapier3d::prelude::Isometry;
use std::collections::{HashMap, hash_map::Entry};

#[derive(Default)]
pub struct QueryWorld {
    pub(super) origin: DVec3,
    pub(super) static_origin: DVec3,
    pub(super) statics: ProxyPartition,
    pub(super) dynamics: ProxyPartition,
    pub(super) by_entity: HashMap<EntityId, ProxySlot>,
    pub(super) samples: Vec<Isometry<f32>>,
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

    #[inline]
    fn partition_origin(&self, is_static: bool) -> DVec3 {
        if is_static {
            self.static_origin
        } else {
            self.origin
        }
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
        debug_assert_eq!(p.kind, BodyKind::Dynamic);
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
        let final_pose = p.extrapolated_pose(origin, FIXED_DT * steps as f32);
        if self.intermediate_steps > 0 {
            let start = self.samples.len();
            self.samples
                .extend((1..steps).map(|k| p.extrapolated_pose(origin, FIXED_DT * k as f32)));
            p.samples = Some(start);
        } else {
            p.samples = None;
        }
        p.pose = final_pose;
        self.dynamics.mark(slot);
    }

    fn rebase_origins(&mut self, viewer: DVec3) {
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

    fn spawn_bodies(&mut self, spawns: &[PhysicsBodySpawn]) {
        for spawn in spawns {
            let is_static = spawn.kind == BodyKind::Static;
            let part_origin = self.partition_origin(is_static);
            let Entry::Vacant(entry) = self.by_entity.entry(spawn.entity) else {
                continue;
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
                walkable: true,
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
    }

    fn apply_metadata(&mut self, input: &PhysicsInputBuffer) {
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
        for &id in &input.non_walkable {
            if let Some(&loc) = self.by_entity.get(&id) {
                self.proxy_mut(loc).walkable = false;
            }
        }
    }

    /// Apply streaming, scene edits, and already known platform trajectories before movement.
    /// Works on the very first frame and on frames without a fixed step.
    pub fn sync_inputs(&mut self, input: &PhysicsInputBuffer, steps: u32) {
        self.samples.clear();
        self.frame_steps = steps;
        self.intermediate_steps = steps.saturating_sub(1) as usize;
        for &id in &input.remove_bodies {
            self.remove(id);
        }
        if let Some(viewer) = input.viewer_origin {
            self.rebase_origins(viewer);
        }
        self.spawn_bodies(&input.spawn_bodies);
        self.apply_metadata(input);
        // Rebuild sample ranges after swap-removal, without a second list of slot IDs.
        // Dynamic bodies replace their old samples as part of prediction. A stationary
        // platform drops its old envelope and reports zero support delta.
        for slot in 0..self.dynamics.proxies.len() as u32 {
            let p = &mut self.dynamics.proxies[slot as usize];
            if p.kind == BodyKind::Dynamic {
                self.apply_dynamic_extrapolation_for(slot);
            } else {
                p.prev_pose = p.pose;
                if p.samples.take().is_some() {
                    self.dynamics.mark(slot);
                }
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

    fn apply_pose_targets(&mut self, targets: &[(EntityId, DVec3, Quat)], sample: bool) {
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
                let p = &mut self.dynamics.proxies[loc.slot as usize];
                if p.kind == BodyKind::Dynamic {
                    continue;
                }
                let pose = local_pose(self.origin, position, rotation);
                if p.pose == pose && p.position == position {
                    continue;
                }
                if sample && self.intermediate_steps > 0 {
                    // Rapier uses the last target, always starting at the frame pose
                    // captured by sync_inputs. Replace any earlier trajectory in place.
                    let steps = self.frame_steps;
                    let poses = (1..steps).map(|i| substep_pose(&p.prev_pose, &pose, i, steps));
                    if let Some(start) = p.samples {
                        let range = &mut self.samples[start..start + self.intermediate_steps];
                        for (dst, next) in range.iter_mut().zip(poses) {
                            *dst = next;
                        }
                    } else {
                        p.samples = Some(self.samples.len());
                        self.samples.extend(poses);
                    }
                } else {
                    p.samples = None;
                }
                p.position = position;
                p.rotation = rotation;
                p.pose = pose;
                self.dynamics.mark(loc.slot);
            }
        }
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
        self.apply_pose_targets(targets, sample);
        for &(id, position) in teleports {
            if let Some(&loc) = self.by_entity.get(&id) {
                let part_origin = self.partition_origin(loc.is_static);
                let p = self.proxy_mut(loc);
                p.position = position;
                // A positional teleport clears angular velocity in the solver. Discard
                // the rotation predicted earlier this frame as well as the translation.
                p.pose = local_pose(part_origin, position, p.rotation);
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
    /// call. Query views keep the previous coherent snapshot until that call publishes
    /// the new poses and refits the QBVH together.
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
            }
        }
        if extrapolate_and_refit {
            self.dynamics.refit(&self.samples, self.intermediate_steps);
        }
    }
}
