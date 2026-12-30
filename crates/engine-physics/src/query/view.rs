use super::exact_cast::ExactCuboidQueryDispatcher;
use super::{Proxy, ProxyPartition, ProxySlot, QueryWorld};
use crate::geometry::{
    local_to_world, na_to_quat, na_to_vec3, resolve_surface_normal, try_world_to_local_vec3,
    vec3_to_na, vec3_to_point,
};
use crate::{BodyKind, PhysicsSceneQuery, QueryFilter, SweepHit};
use engine_core::EntityId;
use glam::{DVec3, Vec3};
use rapier3d::parry::{
    partitioning::Qbvh,
    query::{
        ShapeCastStatus,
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

/// Scoped, immutable view. A query cannot outlive a write boundary.
#[derive(Clone, Copy)]
pub struct QueryView<'a> {
    world: &'a QueryWorld,
    step: Option<usize>,
}

impl<'a> QueryView<'a> {
    pub(super) fn new(world: &'a QueryWorld) -> Self {
        Self { world, step: None }
    }

    #[inline]
    fn substep_index(&self, index: u32) -> Option<usize> {
        ((index as usize) < self.world.intermediate_steps).then_some(index as usize)
    }

    /// Zero-based fixed step inside this frame, or the final pose for a single step.
    pub fn at_substep(self, index: u32) -> Self {
        Self {
            step: self.substep_index(index),
            ..self
        }
    }

    fn partitions(&self) -> [(&ProxyPartition, &[Isometry<f32>], DVec3); 2] {
        [
            (&self.world.statics, &[][..], self.world.static_origin),
            (
                &self.world.dynamics,
                &self.world.samples[..],
                self.world.origin,
            ),
        ]
    }

    fn best_partition_hit<H>(
        &self,
        resolved: ResolvedFilter,
        mut limit: f32,
        mut query: impl FnMut(&PartitionParts<'_>, DVec3, f32) -> Option<(u32, H)>,
        toi: impl Fn(&H) -> f32,
    ) -> Option<(EntityId, ProxySlot, H, DVec3)> {
        let mut best: Option<(EntityId, ProxySlot, H, DVec3)> = None;
        for (part_idx, (partition, samples, part_origin)) in
            self.partitions().into_iter().enumerate()
        {
            if partition.proxies.is_empty() {
                continue;
            }
            let parts = PartitionParts {
                partition,
                samples,
                filter: resolved,
            };
            if let Some((slot, hit)) = query(&parts, part_origin, limit) {
                let hit_toi = toi(&hit);
                if best
                    .as_ref()
                    .is_none_or(|(_, _, prev, _)| hit_toi < toi(prev))
                {
                    limit = hit_toi;
                    best = Some((
                        partition.proxies[slot as usize].id,
                        ProxySlot {
                            is_static: part_idx == 0,
                            slot,
                        },
                        hit,
                        part_origin,
                    ));
                }
            }
        }
        best
    }

    fn resolve_filter(&self, filter: QueryFilter) -> ResolvedFilter {
        let step = filter.substep.map_or(self.step, |i| self.substep_index(i));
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
            walkable_only: filter.walkable_only,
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
    walkable_only: bool,
}

impl ResolvedFilter {
    #[inline]
    fn allows(&self, p: &Proxy) -> bool {
        if self.walkable_only && !p.walkable {
            return false;
        }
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
        f(
            Some(p.pose_at(self.samples, self.filter.step)),
            &*p.shape.0,
            None,
        );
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

    fn can_step_up(&self, id: EntityId) -> bool {
        self.world
            .by_entity
            .get(&id)
            .is_none_or(|&loc| self.world.proxy(loc).walkable)
    }

    fn surface_impulse(&self, id: EntityId) -> Option<Vec3> {
        self.world.proxy(*self.world.by_entity.get(&id)?).surface
    }

    fn support_delta_at(
        &self,
        entity: EntityId,
        point: DVec3,
        substep: Option<u32>,
    ) -> Option<(DVec3, f32)> {
        let &loc = self.world.by_entity.get(&entity)?;
        if loc.is_static {
            return None;
        }
        let p = &self.world.dynamics.proxies[loc.slot as usize];
        let (before, after) = p.step_poses(
            &self.world.samples,
            self.world.intermediate_steps,
            substep.map(|s| s as usize).or(self.step),
        );
        if before == after {
            return Some((DVec3::ZERO, 0.0));
        }
        let p_local = vec3_to_point(try_world_to_local_vec3(self.world.origin, point)?);
        let on_support = before.inverse_transform_point(&p_local);
        let p_after = after.transform_point(&on_support);
        let delta = na_to_vec3(&(p_after - p_local)).as_dvec3();
        let dq = na_to_quat(&after.rotation) * na_to_quat(&before.rotation).inverse();
        let fwd = dq * Vec3::Z;
        let yaw_delta = fwd.x.atan2(fwd.z);
        Some((delta, yaw_delta))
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
        if !origin.is_finite() || !max_dist.is_finite() || max_dist < 0. {
            return None;
        }
        let dir = direction.try_normalize()?;
        let resolved = self.resolve_filter(filter);

        let (hit_id, _, h, _) = self.best_partition_hit(
            resolved,
            max_dist,
            |parts, part_origin, limit| {
                let o = try_world_to_local_vec3(part_origin, origin)?;
                let ray = Ray::new(vec3_to_point(o), vec3_to_na(dir));
                let mut visitor =
                    RayCompositeShapeToiAndNormalBestFirstVisitor::new(parts, &ray, limit, true);
                parts
                    .partition
                    .tree
                    .traverse_best_first(&mut visitor)
                    .map(|(_, hit)| hit)
            },
            |h| h.time_of_impact,
        )?;
        let normal = na_to_vec3(&h.normal);
        Some(SweepHit {
            toi: h.time_of_impact,
            normal,
            surface_normal: normal,
            point: origin + dir.as_dvec3() * f64::from(h.time_of_impact),
            hit_entity: Some(hit_id),
            started_penetrating: h.time_of_impact == 0.0,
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
        if !origin.is_finite() || !radius.is_finite() || radius <= 0. {
            return;
        }
        let ball = Ball::new(radius);
        let resolved = self.resolve_filter(filter);

        for (partition, samples, part_origin) in self.partitions() {
            if partition.proxies.is_empty() {
                continue;
            }
            let Some(o) = try_world_to_local_vec3(part_origin, origin) else {
                continue;
            };
            let pose = Isometry::translation(o.x, o.y, o.z);
            let bounds = ball.compute_aabb(&pose);
            let mut check = |&slot: &u32| {
                let p = &partition.proxies[slot as usize];
                if resolved.allows(p)
                    && intersection_test(
                        p.pose_at(samples, resolved.step),
                        &*p.shape.0,
                        &pose,
                        &ball,
                    )
                    .unwrap_or(false)
                {
                    hits.push(p.id);
                }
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
        let len = delta.length();
        if !origin.is_finite()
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
        let velocity = vec3_to_na(dir);
        let resolved = self.resolve_filter(filter);

        let (hit_id, hit_slot, h, hit_origin) = self.best_partition_hit(
            resolved,
            len,
            |parts, part_origin, limit| {
                let o = try_world_to_local_vec3(part_origin, origin)?;
                let pose = Isometry::translation(o.x, o.y, o.z);
                let opts = ShapeCastOptions {
                    max_time_of_impact: limit,
                    target_distance: 0.005,
                    stop_at_penetration: false,
                    compute_impact_geometry_on_penetration: true,
                };
                let mut visitor = TOICompositeShapeShapeBestFirstVisitor::new(
                    &ExactCuboidQueryDispatcher,
                    &pose,
                    &velocity,
                    parts,
                    shape,
                    opts,
                );
                parts
                    .partition
                    .tree
                    .traverse_best_first(&mut visitor)
                    .map(|(_, hit)| hit)
            },
            |h| h.time_of_impact,
        )?;
        let normal = na_to_vec3(&h.normal1);
        let fallback_surface = (-na_to_vec3(&h.normal2)).try_normalize().unwrap_or(normal);
        let p = self.world.proxy(hit_slot);
        let hit_pose = p.pose_at(&self.world.samples, resolved.step);
        let surface_normal =
            resolve_surface_normal(&*p.shape.0, hit_pose, h.witness1, fallback_surface);
        let started_penetrating =
            h.status == ShapeCastStatus::PenetratingOrWithinTargetDist || h.time_of_impact == 0.0;
        Some(SweepHit {
            toi: h.time_of_impact / len,
            normal,
            surface_normal,
            point: local_to_world(hit_origin, h.witness1.coords),
            hit_entity: Some(hit_id),
            started_penetrating,
        })
    }
}
