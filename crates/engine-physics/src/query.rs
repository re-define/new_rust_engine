//! Game-side scene queries. The only shared data with a running solver are immutable shapes.
//! Static and dynamic/kinematic proxies live in separate `Qbvh` trees with independent floating
//! origins so moving bodies and 128 m boundary crossings never trigger refits or rebalances across
//! static world geometry.
use crate::geometry::{local_pose, local_to_world, na_to_quat, next_origin, substep_pose};
use crate::{
    BodyKind, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, PhysicsShape,
    QueryFilter, SweepHit,
};
use engine_core::{EntityId, time::FIXED_DT};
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

/// Static QBVH floating-origin slack (4 km -> f32 precision < 0.25 mm) so routine 128 m/256 m
/// dynamic origin rebases never dirty or rebalance the static world QBVH.
const STATIC_ORIGIN_REBASE_THRESHOLD_M: f64 = 4096.0;
/// Thresholds above which a dynamic body generates velocity-extrapolated substep query poses.
const DYNAMIC_EXTRAP_LIN_STEP_M: f32 = 0.02;
const DYNAMIC_EXTRAP_ANG_STEP_RAD: f32 = 0.01;

struct Proxy {
    id: EntityId,
    kind: BodyKind,
    owner: Option<EntityId>,
    memberships: u32,
    filter: u32,
    surface: Option<Vec3>,
    shape: PhysicsShape,
    /// Authoritative world position (completed solver pose for `Dynamic`, target for `Kinematic`/`Static`).
    position: DVec3,
    /// Authoritative world rotation (completed solver pose for `Dynamic`, target for `Kinematic`/`Static`).
    rotation: Quat,
    /// Current final local pose in its partition's floating origin (`static_origin` or `origin`).
    pose: Isometry<f32>,
    /// Pose at the start of the current frame (before `Kinematic` target motion or `Dynamic`
    /// velocity extrapolation) for exact per-substep `support_delta` calculation.
    prev_pose: Isometry<f32>,
    /// Latest linear/angular velocities for `Dynamic` bodies (used for predictive substep queries).
    linvel: Vec3,
    angvel: Vec3,
    // Intermediate substep poses (`0..intermediate_steps`). The final substep pose is always in `pose`.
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

    #[inline]
    fn needs_dynamic_extrapolation(&self, dt: f32) -> bool {
        self.kind == BodyKind::Dynamic
            && (self.linvel.length() * dt > DYNAMIC_EXTRAP_LIN_STEP_M
                || self.angvel.length() * dt > DYNAMIC_EXTRAP_ANG_STEP_RAD)
    }
}

fn extrapolate_pose(
    origin: DVec3,
    base_pos: DVec3,
    base_rot: Quat,
    linvel: Vec3,
    angvel: Vec3,
    dt: f32,
) -> Isometry<f32> {
    let pos = base_pos + linvel.as_dvec3() * f64::from(dt);
    let ang_speed = angvel.length();
    let rot = if ang_speed > 1e-5 {
        (Quat::from_axis_angle(angvel / ang_speed, ang_speed * dt) * base_rot).normalize()
    } else {
        base_rot
    };
    local_pose(origin, pos, rot)
}

#[derive(Default)]
struct ProxyPartition {
    proxies: Vec<Proxy>,
    tree: Qbvh<u32>,
    workspace: QbvhUpdateWorkspace,
    dirty: bool,
    rebalance_needed: bool,
    edits_since_rebalance: u32,
    rebalance_count: u64,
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
            self.rebalance_count += 1;
        }
        self.dirty = false;
    }

    fn rebase(&mut self, old_origin: DVec3, new_origin: DVec3) {
        let shift = (old_origin - new_origin).as_vec3();
        let shift_v = vector![shift.x, shift.y, shift.z];
        for i in 0..self.proxies.len() {
            let p = &mut self.proxies[i];
            p.pose.translation.vector += shift_v;
            p.prev_pose.translation.vector += shift_v;
            self.mark(i as u32);
        }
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
    static_origin: DVec3,
    statics: ProxyPartition,
    dynamics: ProxyPartition,
    by_entity: HashMap<EntityId, ProxySlot>,
    samples: Vec<Isometry<f32>>,
    sampled: Vec<u32>,
    frame_steps: u32,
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
    pub fn static_origin(&self) -> DVec3 {
        self.static_origin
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
        for (part_idx, (partition, samples, part_origin)) in self.partitions().into_iter().enumerate()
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
                let prev = if step == 0 {
                    p.prev_pose
                } else {
                    self.world.samples[start + step - 1]
                };
                let cur = if step < self.world.intermediate_steps {
                    self.world.samples[start + step]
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
/// contacts a sharp cuboid edge (avoiding radial hemisphere tilt on flat stair/curb treads).
fn resolve_surface_normal(
    shape: &dyn Shape,
    pose: &Isometry<f32>,
    witness1: Point<f32>,
    fallback: Vec3,
) -> Vec3 {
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

#[cfg(test)]
mod tests;
