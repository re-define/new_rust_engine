//! Game-side scene queries. The only shared data with a running solver are immutable shapes.
//! A writer updates the dense proxies and refits changed leaves, then hands out borrowed views.
use crate::geometry::{local_pose, next_origin, substep_pose};
use crate::{
    BodyKind, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, PhysicsShape, SweepHit,
};
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use rapier3d::parry::{
    bounding_volume::BoundingVolume,
    partitioning::{Qbvh, QbvhUpdateWorkspace},
    query::{
        DefaultQueryDispatcher,
        details::{
            NormalConstraints, RayCompositeShapeToiAndNormalBestFirstVisitor, ShapeCastOptions,
            TOICompositeShapeShapeBestFirstVisitor,
        },
        intersection_test,
        visitors::BoundingVolumeIntersectionsVisitor,
    },
    shape::TypedSimdCompositeShape,
};
use rapier3d::prelude::*;
use std::collections::HashMap;

struct Proxy {
    id: EntityId,
    kind: BodyKind,
    owner: Option<EntityId>,
    surface: Option<Vec3>,
    shape: PhysicsShape,
    position: DVec3,
    pose: Isometry<f32>,
    // Intermediate kinematic poses only. The final pose is always in `pose`.
    samples: Option<usize>,
}

impl Proxy {
    fn aabb(&self, samples: &[Isometry<f32>], count: usize) -> Aabb {
        let mut bounds = self.shape.0.compute_aabb(&self.pose);
        if let Some(offset) = self.samples {
            for pose in &samples[offset..offset + count] {
                bounds.merge(&self.shape.0.compute_aabb(pose));
            }
        }
        bounds
    }
}

#[derive(Default)]
pub struct QueryWorld {
    origin: DVec3,
    proxies: Vec<Proxy>,
    by_entity: HashMap<EntityId, u32>,
    tree: Qbvh<u32>,
    workspace: QbvhUpdateWorkspace,
    dirty: bool,
    samples: Vec<Isometry<f32>>,
    sampled: Vec<u32>,
    intermediate_steps: usize,
}

impl QueryWorld {
    pub fn view(&self) -> QueryView<'_> {
        QueryView {
            world: self,
            step: None,
        }
    }

    pub fn len(&self) -> usize {
        self.proxies.len()
    }
    pub fn is_empty(&self) -> bool {
        self.proxies.is_empty()
    }
    pub fn origin(&self) -> DVec3 {
        self.origin
    }

    fn mark(&mut self, index: u32) {
        self.tree.pre_update_or_insert(index);
        self.dirty = true;
    }

    fn refit(&mut self) {
        if !self.dirty {
            return;
        }
        self.tree.refit(0.01, &mut self.workspace, |&i| {
            self.proxies[i as usize].aabb(&self.samples, self.intermediate_steps)
        });
        self.tree.rebalance(0.01, &mut self.workspace);
        self.dirty = false;
    }

    fn remove(&mut self, id: EntityId) {
        let Some(i) = self.by_entity.remove(&id) else {
            return;
        };
        self.proxies.swap_remove(i as usize);
        // A tree leaf is a dense slot, not an entity index. Retire the old tail and
        // repoint the overwritten slot to the object that just moved into it.
        let tail = self.proxies.len() as u32;
        self.tree.remove(tail);
        self.dirty = true;
        if i != tail {
            self.by_entity.insert(self.proxies[i as usize].id, i);
            self.mark(i);
        }
    }

    /// Apply streaming, scene edits, and already known platform trajectories before movement.
    /// Works on the very first frame and on frames without a fixed step.
    pub fn sync_inputs(&mut self, input: &PhysicsInputBuffer, steps: u32) {
        for index in self.sampled.drain(..) {
            self.proxies[index as usize].samples = None;
            // Existing bounds remain conservative even when a platform stops.
        }
        self.samples.clear();
        self.intermediate_steps = steps.saturating_sub(1) as usize;
        for &id in &input.remove_bodies {
            self.remove(id);
        }
        if let Some(viewer) = input.viewer_origin {
            let origin = next_origin(self.origin, viewer);
            if origin != self.origin {
                self.origin = origin;
                for i in 0..self.proxies.len() {
                    let p = &mut self.proxies[i];
                    let d = (p.position - origin).as_vec3();
                    p.pose.translation = Translation::new(d.x, d.y, d.z);
                    self.mark(i as u32);
                }
            }
        }
        for spawn in &input.spawn_bodies {
            let i = self.proxies.len() as u32;
            let std::collections::hash_map::Entry::Vacant(entry) =
                self.by_entity.entry(spawn.entity)
            else {
                continue;
            };
            entry.insert(i);
            self.proxies.push(Proxy {
                id: spawn.entity,
                kind: spawn.kind,
                owner: None,
                surface: None,
                shape: spawn.shape.clone(),
                position: spawn.position,
                pose: local_pose(self.origin, spawn.position, spawn.rotation),
                samples: None,
            });
            self.mark(i);
        }
        for &(id, owner) in &input.bone_owners {
            if let Some(&i) = self.by_entity.get(&id) {
                self.proxies[i as usize].owner = Some(owner);
            }
        }
        for &(id, impulse) in &input.trigger_zones {
            if let Some(&i) = self.by_entity.get(&id) {
                self.proxies[i as usize].surface = Some(impulse);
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
            if let Some(&i) = self.by_entity.get(id) {
                self.proxies[i as usize].shape = shape.clone();
                self.mark(i);
            }
        }
        for &(id, position, rotation) in targets {
            let Some(&i) = self.by_entity.get(&id) else {
                continue;
            };
            let p = &mut self.proxies[i as usize];
            if p.kind == BodyKind::Dynamic {
                continue;
            }
            let pose = local_pose(self.origin, position, rotation);
            if p.pose == pose && p.position == position {
                continue;
            }
            if sample && p.kind == BodyKind::Kinematic && self.intermediate_steps > 0 {
                let count = self.intermediate_steps as u32 + 1;
                p.samples = Some(self.samples.len());
                self.sampled.push(i);
                self.samples
                    .extend((1..count).map(|step| substep_pose(&p.pose, &pose, step, count)));
            } else {
                p.samples = None;
            }
            p.position = position;
            p.pose = pose;
            self.mark(i);
        }
        for &(id, position) in teleports {
            if let Some(&i) = self.by_entity.get(&id) {
                let p = &mut self.proxies[i as usize];
                p.position = position;
                let d = (position - self.origin).as_vec3();
                p.pose.translation = Translation::new(d.x, d.y, d.z);
                p.samples = None;
                self.mark(i);
            }
        }
        self.refit();
    }

    /// Import the latest completed rigid bodies. Never overwrite authored static/kinematic poses
    /// or interpolate the display pose into the gameplay world.
    pub fn sync_dynamics(&mut self, output: &PhysicsOutputBuffer) {
        for &(id, position, rotation, _) in &output.dynamic_transforms {
            let Some(&i) = self.by_entity.get(&id) else {
                continue;
            };
            let p = &mut self.proxies[i as usize];
            if p.kind != BodyKind::Dynamic {
                continue;
            }
            let pose = local_pose(self.origin, position, rotation);
            if p.pose != pose || p.position != position {
                p.position = position;
                p.pose = pose;
                self.mark(i);
            }
        }
        self.refit();
    }
}

/// Scoped, immutable view. A query cannot outlive a write boundary.
#[derive(Clone, Copy)]
pub struct QueryView<'a> {
    world: &'a QueryWorld,
    step: Option<usize>,
}

impl QueryView<'_> {
    /// Zero-based fixed step inside this frame, or the final pose for a single step.
    pub fn at_substep(self, index: u32) -> Self {
        let step = ((index as usize) < self.world.intermediate_steps).then_some(index as usize);
        Self { step, ..self }
    }
}

struct Parts<'a> {
    view: QueryView<'a>,
    ignore: Option<EntityId>,
}

impl TypedSimdCompositeShape for Parts<'_> {
    type PartShape = dyn Shape;
    type PartNormalConstraints = dyn NormalConstraints;
    type PartId = u32;

    fn map_typed_part_at(
        &self,
        slot: u32,
        mut f: impl FnMut(
            Option<&Isometry<f32>>,
            &Self::PartShape,
            Option<&Self::PartNormalConstraints>,
        ),
    ) {
        let p = &self.view.world.proxies[slot as usize];
        if self
            .ignore
            .is_some_and(|id| p.id == id || p.owner == Some(id))
        {
            return;
        }
        let pose = match (p.samples, self.view.step) {
            (Some(start), Some(step)) => &self.view.world.samples[start + step],
            _ => &p.pose,
        };
        f(Some(pose), &*p.shape.0, None);
    }
    fn map_untyped_part_at(
        &self,
        slot: u32,
        f: impl FnMut(Option<&Isometry<f32>>, &Self::PartShape, Option<&dyn NormalConstraints>),
    ) {
        self.map_typed_part_at(slot, f);
    }
    fn typed_qbvh(&self) -> &Qbvh<u32> {
        &self.view.world.tree
    }
}

impl PhysicsSceneQuery for QueryView<'_> {
    fn body_kind(&self, id: EntityId) -> Option<BodyKind> {
        Some(self.world.proxies[*self.world.by_entity.get(&id)? as usize].kind)
    }
    fn surface_impulse(&self, id: EntityId) -> Option<Vec3> {
        self.world.proxies[*self.world.by_entity.get(&id)? as usize].surface
    }

    fn raycast(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        let o = (origin - self.world.origin).as_vec3();
        if !o.is_finite() || !max_dist.is_finite() || max_dist < 0. {
            return None;
        }
        let dir = direction.try_normalize()?;
        let ray = Ray::new(point![o.x, o.y, o.z], vector![dir.x, dir.y, dir.z]);
        let parts = Parts {
            view: *self,
            ignore,
        };
        let mut visitor =
            RayCompositeShapeToiAndNormalBestFirstVisitor::new(&parts, &ray, max_dist, true);
        let (slot, h) = self.world.tree.traverse_best_first(&mut visitor)?.1;
        Some(SweepHit {
            toi: h.time_of_impact,
            normal: Vec3::new(h.normal.x, h.normal.y, h.normal.z),
            point: origin + dir.as_dvec3() * f64::from(h.time_of_impact),
            hit_entity: Some(self.world.proxies[slot as usize].id),
        })
    }

    fn overlap_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        ignore: Option<EntityId>,
        hits: &mut Vec<EntityId>,
    ) {
        hits.clear();
        let o = (origin - self.world.origin).as_vec3();
        if !o.is_finite() || !radius.is_finite() || radius <= 0. {
            return;
        }
        let ball = Ball::new(radius);
        let pose = Isometry::translation(o.x, o.y, o.z);
        let parts = Parts {
            view: *self,
            ignore,
        };
        let mut check = |&slot: &u32| {
            parts.map_typed_part_at(slot, |p, shape, _| {
                if intersection_test(p.unwrap(), shape, &pose, &ball).unwrap_or(false) {
                    hits.push(self.world.proxies[slot as usize].id);
                }
            });
            true
        };
        let bounds = ball.compute_aabb(&pose);
        let mut visitor = BoundingVolumeIntersectionsVisitor::new(&bounds, &mut check);
        self.world.tree.traverse_depth_first(&mut visitor);
        hits.sort_unstable_by_key(|id| id.to_u64());
    }

    fn sweep_capsule(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        let o = (origin - self.world.origin).as_vec3();
        let len = delta.length();
        if !o.is_finite()
            || !len.is_finite()
            || len < 1e-6
            || !half_height.is_finite()
            || !radius.is_finite()
            || radius <= 0.
        {
            return None;
        }
        let dir = delta / len;
        let capsule = Capsule::new_y(half_height.max(0.), radius);
        let ball = Ball::new(radius);
        let shape: &dyn Shape = if half_height <= 0. { &ball } else { &capsule };
        let pose = Isometry::translation(o.x, o.y, o.z);
        let velocity = vector![dir.x, dir.y, dir.z];
        let parts = Parts {
            view: *self,
            ignore,
        };
        let opts = ShapeCastOptions {
            max_time_of_impact: len,
            target_distance: 0.005,
            stop_at_penetration: false,
            compute_impact_geometry_on_penetration: true,
        };
        let mut visitor = TOICompositeShapeShapeBestFirstVisitor::new(
            &DefaultQueryDispatcher,
            &pose,
            &velocity,
            &parts,
            shape,
            opts,
        );
        let (slot, h) = self.world.tree.traverse_best_first(&mut visitor)?.1;
        Some(SweepHit {
            toi: h.time_of_impact / len,
            normal: Vec3::new(h.normal1.x, h.normal1.y, h.normal1.z),
            point: self.world.origin
                + DVec3::new(
                    h.witness1.x as f64,
                    h.witness1.y as f64,
                    h.witness1.z as f64,
                ),
            hit_entity: Some(self.world.proxies[slot as usize].id),
        })
    }
}

#[cfg(test)]
mod tests;
