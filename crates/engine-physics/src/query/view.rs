use super::{
    BodyKind, DVec3, EntityId, PhysicsSceneQuery, Proxy, ProxyPartition, ProxySlot, QueryFilter,
    QueryWorld, SweepHit, Vec3,
};
use crate::geometry::{local_to_world, na_to_quat};
use rapier3d::parry::{
    partitioning::Qbvh,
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

    /// Zero-based fixed step inside this frame, or the final pose for a single step.
    pub fn at_substep(self, index: u32) -> Self {
        let step = ((index as usize) < self.world.intermediate_steps).then_some(index as usize);
        Self { step, ..self }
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
        let (before, after) = match (p.samples, substep.map(|s| s as usize).or(self.step)) {
            (Some(start), Some(step)) => {
                let clamped = step.min(self.world.intermediate_steps);
                let prev = if clamped == 0 {
                    p.prev_pose
                } else {
                    self.world.samples[start + clamped - 1]
                };
                let cur = if clamped < self.world.intermediate_steps {
                    self.world.samples[start + clamped]
                } else {
                    p.pose
                };
                (prev, cur)
            }
            (Some(start), None) => (
                self.world.samples[start + self.world.intermediate_steps - 1],
                p.pose,
            ),
            (None, _) => (p.prev_pose, p.pose),
        };
        if before == after {
            return Some((DVec3::ZERO, 0.0));
        }
        let local_d = (point - self.world.origin).as_vec3();
        if !local_d.is_finite() {
            return None;
        }
        let p_local = point![local_d.x, local_d.y, local_d.z];
        let on_support = before.inverse_transform_point(&p_local);
        let p_after = after.transform_point(&on_support);
        let delta = DVec3::new(
            f64::from(p_after.x - p_local.x),
            f64::from(p_after.y - p_local.y),
            f64::from(p_after.z - p_local.z),
        );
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
                let o = (origin - part_origin).as_vec3();
                if !o.is_finite() {
                    return None;
                }
                let ray = Ray::new(point![o.x, o.y, o.z], vector![dir.x, dir.y, dir.z]);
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
        let normal = Vec3::new(h.normal.x, h.normal.y, h.normal.z);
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
            let o = (origin - part_origin).as_vec3();
            if !o.is_finite() {
                continue;
            }
            let pose = Isometry::translation(o.x, o.y, o.z);
            let bounds = ball.compute_aabb(&pose);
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
        let velocity = vector![dir.x, dir.y, dir.z];
        let resolved = self.resolve_filter(filter);

        let (hit_id, hit_slot, h, hit_origin) = self.best_partition_hit(
            resolved,
            len,
            |parts, part_origin, limit| {
                let o = (origin - part_origin).as_vec3();
                if !o.is_finite() {
                    return None;
                }
                let pose = Isometry::translation(o.x, o.y, o.z);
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
        let normal = Vec3::new(h.normal1.x, h.normal1.y, h.normal1.z);
        let fallback_surface = Vec3::new(-h.normal2.x, -h.normal2.y, -h.normal2.z)
            .try_normalize()
            .unwrap_or(normal);
        let p = self.world.proxy(hit_slot);
        let hit_pose = match (p.samples, resolved.step) {
            (Some(start), Some(step)) => &self.world.samples[start + step],
            _ => &p.pose,
        };
        let surface_normal =
            resolve_surface_normal(&*p.shape.0, hit_pose, h.witness1, fallback_surface);
        let started_penetrating = h.status
            == rapier3d::parry::query::ShapeCastStatus::PenetratingOrWithinTargetDist
            || h.time_of_impact == 0.0;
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

/// Resolve the true geometric face normal on the impacted collider when a rounded capsule
/// contacts a sharp cuboid, compound child, or triangle-mesh edge (avoiding radial hemisphere
/// tilt on flat stair/curb treads).
fn resolve_surface_normal(
    shape: &dyn Shape,
    pose: &Isometry<f32>,
    witness1: Point<f32>,
    fallback: Vec3,
) -> Vec3 {
    if let Some(compound) = shape.as_compound() {
        let mut best: Option<(f32, &dyn Shape, Isometry<f32>)> = None;
        for (sub_iso, sub_shape) in compound.shapes() {
            let world_iso = pose * sub_iso;
            let dist = sub_shape
                .distance_to_point(&world_iso, &witness1, true)
                .abs();
            if best.is_none_or(|(d, _, _)| dist < d) {
                best = Some((dist, sub_shape.as_ref(), world_iso));
            }
        }
        if let Some((_, sub_shape, world_iso)) = best {
            return resolve_surface_normal(sub_shape, &world_iso, witness1, fallback);
        }
    }
    if let Some(trimesh) = shape.as_trimesh() {
        let local = pose.inverse_transform_point(&witness1);
        let (_, feat) = trimesh.project_local_point_and_get_feature(&local);
        if let rapier3d::parry::shape::FeatureId::Face(face_id) = feat {
            let tri_idx = face_id % (trimesh.num_triangles() as u32);
            if let Some(n) = trimesh.triangle(tri_idx).normal() {
                let rot = na_to_quat(&pose.rotation);
                let world_face = (rot * Vec3::new(n.x, n.y, n.z)).normalize_or_zero();
                if world_face.dot(fallback) > 0.0 {
                    return world_face;
                }
            }
        }
    }
    if let Some(cuboid) = shape.as_cuboid() {
        let local = pose.inverse_transform_point(&witness1);
        let he = cuboid.half_extents;
        let rot = na_to_quat(&pose.rotation);
        let local_n = rot.inverse() * fallback;
        // Prefer the cuboid's top face normal when the witness lies on a tread top edge
        // (`|y - hy| <= 1.5 cm`, tread width >= 8 cm so razor barriers don't read as treads).
        if he.x >= 0.04
            && he.z >= 0.04
            && local_n.y > 0.08
            && (local.y - he.y).abs() <= 0.015
            && local.x.abs() <= he.x + 0.015
            && local.z.abs() <= he.z + 0.015
        {
            return (rot * Vec3::Y).normalize_or_zero();
        }
        // Otherwise pick the closest cuboid face aligned with the contact normal.
        let dx = (local.x.abs() - he.x).abs();
        let dy = (local.y.abs() - he.y).abs();
        let dz = (local.z.abs() - he.z).abs();
        let local_face = if dy <= dx && dy <= dz {
            Vec3::Y * if local.y >= 0.0 { 1.0 } else { -1.0 }
        } else if dx <= dz {
            Vec3::X * if local.x >= 0.0 { 1.0 } else { -1.0 }
        } else {
            Vec3::Z * if local.z >= 0.0 { 1.0 } else { -1.0 }
        };
        let world_face = (rot * local_face).normalize_or_zero();
        if world_face.dot(fallback) > 0.0 {
            return world_face;
        }
    }
    fallback
}
