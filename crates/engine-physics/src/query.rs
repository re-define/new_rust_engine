//! Game-side scene queries. The only shared data with a running solver are immutable shapes.
//! Static and dynamic/kinematic proxies live in separate `Qbvh` trees so moving bodies never
//! trigger refits or rebalances across static world geometry.
use crate::geometry::{local_pose, next_origin, substep_pose};
use crate::{
    BodyKind, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, PhysicsShape,
    QueryFilter, SweepHit,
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
    memberships: u32,
    filter: u32,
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
struct ProxyPartition {
    proxies: Vec<Proxy>,
    tree: Qbvh<u32>,
    workspace: QbvhUpdateWorkspace,
    dirty: bool,
    rebalance_needed: bool,
    edits_since_rebalance: u32,
}

impl ProxyPartition {
    const REBALANCE_EDIT_THRESHOLD: u32 = 64;

    fn mark(&mut self, index: u32) {
        self.tree.pre_update_or_insert(index);
        self.dirty = true;
        self.edits_since_rebalance = self.edits_since_rebalance.saturating_add(1);
    }

    fn mark_structural(&mut self, index: u32) {
        self.tree.pre_update_or_insert(index);
        self.dirty = true;
        self.rebalance_needed = true;
    }

    fn refit(&mut self, samples: &[Isometry<f32>], intermediate_steps: usize) {
        if !self.dirty {
            return;
        }
        self.tree.refit(0.01, &mut self.workspace, |&i| {
            self.proxies[i as usize].aabb(samples, intermediate_steps)
        });
        if self.rebalance_needed || self.edits_since_rebalance >= Self::REBALANCE_EDIT_THRESHOLD {
            self.tree.rebalance(0.01, &mut self.workspace);
            self.rebalance_needed = false;
            self.edits_since_rebalance = 0;
        }
        self.dirty = false;
    }

    fn remove(&mut self, slot: u32) -> Option<EntityId> {
        self.proxies.swap_remove(slot as usize);
        let tail = self.proxies.len() as u32;
        self.tree.remove(tail);
        self.dirty = true;
        self.rebalance_needed = true;
        if slot != tail {
            self.mark_structural(slot);
            Some(self.proxies[slot as usize].id)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct ProxySlot {
    is_static: bool,
    slot: u32,
}

#[derive(Default)]
pub struct QueryWorld {
    origin: DVec3,
    statics: ProxyPartition,
    dynamics: ProxyPartition,
    by_entity: HashMap<EntityId, ProxySlot>,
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
        self.statics.proxies.len() + self.dynamics.proxies.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn origin(&self) -> DVec3 {
        self.origin
    }

    fn proxy(&self, loc: ProxySlot) -> &Proxy {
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
        self.intermediate_steps = steps.saturating_sub(1) as usize;
        for &id in &input.remove_bodies {
            self.remove(id);
        }
        if let Some(viewer) = input.viewer_origin {
            let origin = next_origin(self.origin, viewer);
            if origin != self.origin {
                self.origin = origin;
                for i in 0..self.statics.proxies.len() {
                    let p = &mut self.statics.proxies[i];
                    let d = (p.position - origin).as_vec3();
                    p.pose.translation = Translation::new(d.x, d.y, d.z);
                    self.statics.mark(i as u32);
                }
                for i in 0..self.dynamics.proxies.len() {
                    let p = &mut self.dynamics.proxies[i];
                    let d = (p.position - origin).as_vec3();
                    p.pose.translation = Translation::new(d.x, d.y, d.z);
                    self.dynamics.mark(i as u32);
                }
            }
        }
        for spawn in &input.spawn_bodies {
            let std::collections::hash_map::Entry::Vacant(entry) =
                self.by_entity.entry(spawn.entity)
            else {
                continue;
            };
            let is_static = spawn.kind == BodyKind::Static;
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
                pose: local_pose(self.origin, spawn.position, spawn.rotation),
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
            let pose = local_pose(self.origin, position, rotation);
            if loc.is_static {
                let p = &mut self.statics.proxies[loc.slot as usize];
                if p.pose == pose && p.position == position {
                    continue;
                }
                p.position = position;
                p.pose = pose;
                self.statics.mark(loc.slot);
            } else {
                let p = &mut self.dynamics.proxies[loc.slot as usize];
                if p.kind == BodyKind::Dynamic {
                    continue;
                }
                if p.pose == pose && p.position == position {
                    continue;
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
                p.pose = pose;
                self.dynamics.mark(loc.slot);
            }
        }
        for &(id, position) in teleports {
            if let Some(&loc) = self.by_entity.get(&id) {
                let d = (position - self.origin).as_vec3();
                let p = self.proxy_mut(loc);
                p.position = position;
                p.pose.translation = Translation::new(d.x, d.y, d.z);
                p.samples = None;
                self.mark(loc);
            }
        }
        self.refit();
    }

    /// Import the latest completed rigid bodies. Never overwrite authored static/kinematic poses
    /// or interpolate the display pose into the gameplay world.
    pub fn sync_dynamics(&mut self, output: &PhysicsOutputBuffer) {
        for &(id, position, rotation, _) in &output.dynamic_transforms {
            let Some(&loc) = self.by_entity.get(&id) else {
                continue;
            };
            if loc.is_static {
                continue;
            }
            let p = &mut self.dynamics.proxies[loc.slot as usize];
            if p.kind != BodyKind::Dynamic {
                continue;
            }
            let pose = local_pose(self.origin, position, rotation);
            if p.pose != pose || p.position != position {
                p.position = position;
                p.pose = pose;
                self.dynamics.mark(loc.slot);
            }
        }
        self.dynamics.refit(&self.samples, self.intermediate_steps);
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

    fn resolve_filter(&self, filter: QueryFilter) -> ResolvedFilter {
        let step = filter
            .substep
            .map(|i| ((i as usize) < self.world.intermediate_steps).then_some(i as usize))
            .unwrap_or(self.step);
        let mut memberships = filter.memberships;
        let mut mask = filter.filter;
        let mut ignore_owner = None;
        if let Some(id) = filter.ignore
            && let Some(&loc) = self.world.by_entity.get(&id)
        {
            let p = self.world.proxy(loc);
            memberships &= p.memberships;
            mask &= p.filter;
            ignore_owner = p.owner;
        }
        ResolvedFilter {
            memberships,
            mask,
            ignore: filter.ignore,
            ignore_owner,
            step,
        }
    }
}

#[derive(Clone, Copy)]
struct ResolvedFilter {
    memberships: u32,
    mask: u32,
    ignore: Option<EntityId>,
    ignore_owner: Option<EntityId>,
    step: Option<usize>,
}

impl ResolvedFilter {
    #[inline]
    fn allows(&self, p: &Proxy) -> bool {
        if let Some(id) = self.ignore
            && (p.id == id || p.owner == Some(id))
        {
            return false;
        }
        if let Some(owner) = self.ignore_owner
            && (p.id == owner || p.owner == Some(owner))
        {
            return false;
        }
        (self.memberships & p.filter) != 0 && (p.memberships & self.mask) != 0
    }
}

struct PartitionParts<'a> {
    partition: &'a ProxyPartition,
    samples: &'a [Isometry<f32>],
    filter: ResolvedFilter,
}

impl TypedSimdCompositeShape for PartitionParts<'_> {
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
        let p = &self.partition.proxies[slot as usize];
        if !self.filter.allows(p) {
            return;
        }
        let pose = match (p.samples, self.filter.step) {
            (Some(start), Some(step)) => &self.samples[start + step],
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
        &self.partition.tree
    }
}

impl PhysicsSceneQuery for QueryView<'_> {
    fn body_kind(&self, id: EntityId) -> Option<BodyKind> {
        Some(self.world.proxy(*self.world.by_entity.get(&id)?).kind)
    }

    fn surface_impulse(&self, id: EntityId) -> Option<Vec3> {
        self.world.proxy(*self.world.by_entity.get(&id)?).surface
    }

    fn raycast(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.raycast_filtered(origin, direction, max_dist, QueryFilter::ignoring(ignore))
    }

    fn raycast_filtered(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        filter: QueryFilter,
    ) -> Option<SweepHit> {
        let o = (origin - self.world.origin).as_vec3();
        if !o.is_finite() || !max_dist.is_finite() || max_dist < 0. {
            return None;
        }
        let dir = direction.try_normalize()?;
        let ray = Ray::new(point![o.x, o.y, o.z], vector![dir.x, dir.y, dir.z]);
        let resolved = self.resolve_filter(filter);

        let mut best: Option<(EntityId, RayIntersection)> = None;
        let mut limit = max_dist;

        if !self.world.statics.proxies.is_empty() {
            let parts = PartitionParts {
                partition: &self.world.statics,
                samples: &[],
                filter: resolved,
            };
            let mut visitor =
                RayCompositeShapeToiAndNormalBestFirstVisitor::new(&parts, &ray, limit, true);
            if let Some((_, (slot, h))) = self.world.statics.tree.traverse_best_first(&mut visitor)
            {
                limit = h.time_of_impact;
                best = Some((self.world.statics.proxies[slot as usize].id, h));
            }
        }

        if !self.world.dynamics.proxies.is_empty() {
            let parts = PartitionParts {
                partition: &self.world.dynamics,
                samples: &self.world.samples,
                filter: resolved,
            };
            let mut visitor =
                RayCompositeShapeToiAndNormalBestFirstVisitor::new(&parts, &ray, limit, true);
            if let Some((_, (slot, h))) = self.world.dynamics.tree.traverse_best_first(&mut visitor)
                && best.is_none_or(|(_, prev)| h.time_of_impact < prev.time_of_impact)
            {
                best = Some((self.world.dynamics.proxies[slot as usize].id, h));
            }
        }

        let (hit_id, h) = best?;
        Some(SweepHit {
            toi: h.time_of_impact,
            normal: Vec3::new(h.normal.x, h.normal.y, h.normal.z),
            point: origin + dir.as_dvec3() * f64::from(h.time_of_impact),
            hit_entity: Some(hit_id),
        })
    }

    fn overlap_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        ignore: Option<EntityId>,
        hits: &mut Vec<EntityId>,
    ) {
        self.overlap_sphere_filtered(origin, radius, QueryFilter::ignoring(ignore), hits);
    }

    fn overlap_sphere_filtered(
        &self,
        origin: DVec3,
        radius: f32,
        filter: QueryFilter,
        hits: &mut Vec<EntityId>,
    ) {
        hits.clear();
        let o = (origin - self.world.origin).as_vec3();
        if !o.is_finite() || !radius.is_finite() || radius <= 0. {
            return;
        }
        let ball = Ball::new(radius);
        let pose = Isometry::translation(o.x, o.y, o.z);
        let bounds = ball.compute_aabb(&pose);
        let resolved = self.resolve_filter(filter);

        for (partition, samples) in [
            (&self.world.statics, &[][..]),
            (&self.world.dynamics, &self.world.samples[..]),
        ] {
            if partition.proxies.is_empty() {
                continue;
            }
            let parts = PartitionParts {
                partition,
                samples,
                filter: resolved,
            };
            let mut check = |&slot: &u32| {
                parts.map_typed_part_at(slot, |p, shape, _| {
                    if intersection_test(p.unwrap(), shape, &pose, &ball).unwrap_or(false) {
                        hits.push(partition.proxies[slot as usize].id);
                    }
                });
                true
            };
            let mut visitor = BoundingVolumeIntersectionsVisitor::new(&bounds, &mut check);
            partition.tree.traverse_depth_first(&mut visitor);
        }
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
        self.sweep_capsule_filtered(
            origin,
            half_height,
            radius,
            delta,
            QueryFilter::ignoring(ignore),
        )
    }

    fn sweep_capsule_filtered(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        filter: QueryFilter,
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
        let resolved = self.resolve_filter(filter);

        let mut best: Option<(EntityId, rapier3d::parry::query::ShapeCastHit)> = None;
        let mut limit = len;

        if !self.world.statics.proxies.is_empty() {
            let parts = PartitionParts {
                partition: &self.world.statics,
                samples: &[],
                filter: resolved,
            };
            let opts = ShapeCastOptions {
                max_time_of_impact: limit,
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
            if let Some((_, (slot, h))) = self.world.statics.tree.traverse_best_first(&mut visitor)
            {
                limit = h.time_of_impact;
                best = Some((self.world.statics.proxies[slot as usize].id, h));
            }
        }

        if !self.world.dynamics.proxies.is_empty() {
            let parts = PartitionParts {
                partition: &self.world.dynamics,
                samples: &self.world.samples,
                filter: resolved,
            };
            let opts = ShapeCastOptions {
                max_time_of_impact: limit,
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
            if let Some((_, (slot, h))) = self.world.dynamics.tree.traverse_best_first(&mut visitor)
                && best.is_none_or(|(_, prev)| h.time_of_impact < prev.time_of_impact)
            {
                best = Some((self.world.dynamics.proxies[slot as usize].id, h));
            }
        }

        let (hit_id, h) = best?;
        Some(SweepHit {
            toi: h.time_of_impact / len,
            normal: Vec3::new(h.normal1.x, h.normal1.y, h.normal1.z),
            point: self.world.origin
                + DVec3::new(
                    h.witness1.x as f64,
                    h.witness1.y as f64,
                    h.witness1.z as f64,
                ),
            hit_entity: Some(hit_id),
        })
    }
}

#[cfg(test)]
mod tests;
