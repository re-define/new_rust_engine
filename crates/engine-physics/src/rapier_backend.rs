use crate::backend::{
    BodyKind, ContactEvent, PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer,
    PhysicsOutputBuffer, PhysicsSceneQuery, SweepHit, TriggerEvent,
};
use engine_assets::ColliderShape;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use rapier3d::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

const LWC_ORIGIN_QUANT_M: f64 = 128.0;
const LWC_REBASE_THRESHOLD_M: f64 = 256.0;
const CCD_ENABLE_SPEED_SQ: f32 = 64.0; // Enable CCD on dynamic bodies moving > 8 m/s
const CCD_DISABLE_SPEED_SQ: f32 = 25.0; // Disable CCD once settled below 5 m/s

struct BodyRecord {
    rb: RigidBodyHandle,
    col: ColliderHandle,
    kind: BodyKind,
    previous: Option<(DVec3, Quat)>,
}

/// Lock-free double-buffered read-only spatial query snapshot handed from Physics Thread -> Game Thread
/// (`ExternalStructuresQueue` pattern), preserving LWC floating-origin coordinate conversion!
pub struct RapierQuerySnapshot {
    topology: Arc<()>,
    modified: Vec<ColliderHandle>,
    trigger_zones: Arc<HashMap<EntityId, Vec3>>,
    bodies: RigidBodySet,
    colliders: ColliderSet,
    query_pipeline: QueryPipeline,
    entity_to_collider: Arc<HashMap<EntityId, ColliderHandle>>,
    collider_to_entity: Arc<HashMap<ColliderHandle, EntityId>>,
    physics_origin: DVec3,
}

// The solver and the published copy use exactly the same query and coordinate conversions.
macro_rules! scene_queries {
    ($ty:ty) => {
        impl PhysicsSceneQuery for $ty {
            fn surface_impulse(&self, id: EntityId) -> Option<Vec3> {
                self.trigger_zones.get(&id).copied()
            }
            fn raycast(
                &self,
                origin: DVec3,
                direction: Vec3,
                max_dist: f32,
                ignore: Option<EntityId>,
            ) -> Option<SweepHit> {
                let local_o = (origin - self.physics_origin).as_vec3();
                if !origin.is_finite() || !max_dist.is_finite() || max_dist < 0. {
                    return None;
                }
                let dir = direction.try_normalize()?;
                let ray = Ray::new(
                    point![local_o.x, local_o.y, local_o.z],
                    vector![dir.x, dir.y, dir.z],
                );
                let ignore_col = ignore.and_then(|e| self.entity_to_collider.get(&e).copied());
                let accept = |_: ColliderHandle, c: &Collider| {
                    ignore.is_none_or(|id| (c.user_data >> 64) as u64 != id.to_u64())
                };
                let mut filter = QueryFilter::default().predicate(&accept);
                if let Some(c) = ignore_col {
                    filter = filter.exclude_collider(c);
                }
                let (handle, hit) = self.query_pipeline.cast_ray_and_get_normal(
                    &self.bodies,
                    &self.colliders,
                    &ray,
                    max_dist,
                    true,
                    filter,
                )?;
                let pt = ray.point_at(hit.time_of_impact);
                Some(SweepHit {
                    toi: hit.time_of_impact,
                    normal: Vec3::new(hit.normal.x, hit.normal.y, hit.normal.z),
                    point: self.physics_origin + DVec3::new(pt.x as f64, pt.y as f64, pt.z as f64),
                    hit_entity: self.collider_to_entity.get(&handle).copied(),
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
                if !origin.is_finite() || !radius.is_finite() || radius <= 0. {
                    return;
                }
                let p = (origin - self.physics_origin).as_vec3();
                self.query_pipeline.intersections_with_shape(
                    &self.bodies,
                    &self.colliders,
                    &Isometry::translation(p.x, p.y, p.z),
                    &Ball::new(radius),
                    QueryFilter::default(),
                    |h| {
                        if let Some(&id) = self.collider_to_entity.get(&h)
                            && Some(id) != ignore
                            && ignore.is_none_or(|i| {
                                (self.colliders[h].user_data >> 64) as u64 != i.to_u64()
                            })
                        {
                            hits.push(id);
                        }
                        true
                    },
                );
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
                let len = delta.length();
                if !origin.is_finite()
                    || !len.is_finite()
                    || !half_height.is_finite()
                    || !radius.is_finite()
                    || radius <= 0.
                    || len < 1e-6
                {
                    return None;
                }
                let dir = delta / len;
                let capsule = Capsule::new_y(half_height.max(0.), radius);
                let ball = Ball::new(radius);
                let shape: &dyn Shape = if half_height <= 0. { &ball } else { &capsule };
                let local_o = (origin - self.physics_origin).as_vec3();
                let pos = Isometry::translation(local_o.x, local_o.y, local_o.z);
                let vel = vector![dir.x, dir.y, dir.z];
                let ignore_col = ignore.and_then(|e| self.entity_to_collider.get(&e).copied());
                let accept = |_: ColliderHandle, c: &Collider| {
                    ignore.is_none_or(|id| (c.user_data >> 64) as u64 != id.to_u64())
                };
                let mut filter = QueryFilter::default().predicate(&accept);
                if let Some(c) = ignore_col {
                    filter = filter.exclude_collider(c);
                }
                let opts = rapier3d::parry::query::ShapeCastOptions {
                    max_time_of_impact: len,
                    target_distance: 0.005,
                    stop_at_penetration: false,
                    compute_impact_geometry_on_penetration: true,
                };
                let (handle, hit) = self.query_pipeline.cast_shape(
                    &self.bodies,
                    &self.colliders,
                    &pos,
                    &vel,
                    shape,
                    opts,
                    filter,
                )?;
                Some(SweepHit {
                    toi: hit.time_of_impact / len,
                    normal: Vec3::new(hit.normal1.x, hit.normal1.y, hit.normal1.z),
                    point: self.physics_origin
                        + DVec3::new(
                            hit.witness1.x as f64,
                            hit.witness1.y as f64,
                            hit.witness1.z as f64,
                        ),
                    hit_entity: self.collider_to_entity.get(&handle).copied(),
                })
            }
        }
    };
}
scene_queries!(RapierQuerySnapshot);
scene_queries!(RapierBackend);

/// Pure-Rust deterministic physics engine backend powered by `rapier3d`:
/// - Chunk-quantized LWC floating origin (`physics_origin: DVec3`)
/// - Full shape library (`Box`, `Sphere`, `CapsuleY`, `ConvexHull`, `TriMesh`, `HeightField`, `Compound`)
/// - `CollisionGroups` bitmask filtering & generic Trigger Impulse Zones
/// - Velocity-threshold on-demand CCD & sleeping-body output filtering
/// - Double-buffered lock-free `Arc<RapierQuerySnapshot>` for GT `Mover` & `FootIK`
pub struct RapierBackend {
    topology: Arc<()>,
    gravity: Vector<f32>,
    integration_parameters: IntegrationParameters,
    pipeline: PhysicsPipeline,
    islands: IslandManager,
    broad_phase: DefaultBroadPhase,
    narrow_phase: NarrowPhase,
    bodies: RigidBodySet,
    colliders: ColliderSet,
    links: HashMap<EntityId, ImpulseJointHandle>,
    impulse_joints: ImpulseJointSet,
    multibody_joints: MultibodyJointSet,
    ccd_solver: CCDSolver,
    query_pipeline: QueryPipeline,
    physics_origin: DVec3,
    entity_map: HashMap<EntityId, BodyRecord>,
    collider_to_entity: Arc<HashMap<ColliderHandle, EntityId>>,
    trigger_zones: Arc<HashMap<EntityId, Vec3>>,
    awake_last_step: HashSet<EntityId>,
    queries_dirty: bool,
    entity_to_collider: Arc<HashMap<EntityId, ColliderHandle>>,
    published: Option<Arc<RapierQuerySnapshot>>,
    last_contacts: Vec<ContactEvent>,
    last_triggers: Vec<TriggerEvent>,
    last_step_ms: f32,
}

impl Default for RapierBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl RapierBackend {
    pub fn new() -> Self {
        Self {
            topology: Arc::new(()),
            gravity: vector![0.0, -9.81, 0.0],
            integration_parameters: IntegrationParameters::default(),
            pipeline: PhysicsPipeline::new(),
            islands: IslandManager::new(),
            broad_phase: DefaultBroadPhase::new(),
            narrow_phase: NarrowPhase::new(),
            bodies: RigidBodySet::new(),
            colliders: ColliderSet::new(),
            links: HashMap::new(),
            impulse_joints: ImpulseJointSet::new(),
            multibody_joints: MultibodyJointSet::new(),
            ccd_solver: CCDSolver::new(),
            query_pipeline: QueryPipeline::new(),
            physics_origin: DVec3::ZERO,
            entity_map: HashMap::new(),
            collider_to_entity: Arc::default(),
            entity_to_collider: Arc::default(),
            published: None,
            trigger_zones: Arc::default(),
            awake_last_step: HashSet::new(),
            queries_dirty: false,
            last_contacts: Vec::new(),
            last_triggers: Vec::new(),
            last_step_ms: 0.0,
        }
    }

    pub fn physics_origin(&self) -> DVec3 {
        self.physics_origin
    }

    fn world_to_local(&self, wp: DVec3) -> Vector<f32> {
        let d = wp - self.physics_origin;
        vector![d.x as f32, d.y as f32, d.z as f32]
    }

    fn local_to_world(&self, lp: Vector<f32>) -> DVec3 {
        self.physics_origin + DVec3::new(lp.x as f64, lp.y as f64, lp.z as f64)
    }

    fn maybe_rebase_origin(&mut self, viewer_origin: DVec3) {
        let dx = viewer_origin.x - self.physics_origin.x;
        let dz = viewer_origin.z - self.physics_origin.z;
        if dx.hypot(dz) <= LWC_REBASE_THRESHOLD_M {
            return;
        }
        let new_origin = DVec3::new(
            (viewer_origin.x / LWC_ORIGIN_QUANT_M).round() * LWC_ORIGIN_QUANT_M,
            0.0,
            (viewer_origin.z / LWC_ORIGIN_QUANT_M).round() * LWC_ORIGIN_QUANT_M,
        );
        let shift = (self.physics_origin - new_origin).as_vec3();
        if shift.length_squared() < 1e-4 {
            return;
        }
        let shift_v = vector![shift.x, shift.y, shift.z];
        for (_, body) in self.bodies.iter_mut() {
            let cur = *body.translation();
            body.set_translation(cur + shift_v, false);
        }
        self.physics_origin = new_origin;
        self.queries_dirty = true;
    }

    fn build_shape(shape: &ColliderShape) -> SharedShape {
        match shape {
            ColliderShape::Box { half_extents } => SharedShape::cuboid(
                half_extents[0].max(0.05),
                half_extents[1].max(0.05),
                half_extents[2].max(0.05),
            ),
            ColliderShape::Sphere { radius } => SharedShape::ball(radius.max(0.05)),
            ColliderShape::CapsuleY {
                half_height,
                radius,
            } => SharedShape::capsule_y(half_height.max(0.05), radius.max(0.05)),
            ColliderShape::ConvexHull { points } => {
                let pts: Vec<Point<f32>> =
                    points.iter().map(|p| point![p[0], p[1], p[2]]).collect();
                SharedShape::convex_hull(&pts).unwrap_or_else(|| SharedShape::ball(0.5))
            }
            ColliderShape::TriMesh { vertices, indices } => {
                if vertices.len() >= 3 && !indices.is_empty() {
                    let verts: Vec<Point<f32>> =
                        vertices.iter().map(|p| point![p[0], p[1], p[2]]).collect();
                    SharedShape::trimesh(verts, indices.clone())
                } else {
                    SharedShape::cuboid(0.5, 0.5, 0.5)
                }
            }
            ColliderShape::HeightField {
                nrows,
                ncols,
                heights,
                scale,
            } => {
                if *nrows >= 2 && *ncols >= 2 && heights.len() == (*nrows) * (*ncols) {
                    let mat = DMatrix::from_row_slice(*nrows, *ncols, heights);
                    SharedShape::heightfield(
                        mat,
                        vector![scale[0].max(0.1), scale[1].max(0.1), scale[2].max(0.1)],
                    )
                } else {
                    SharedShape::cuboid(1.0, 0.1, 1.0)
                }
            }
            ColliderShape::Compound { parts } => {
                let mut sub = Vec::with_capacity(parts.len());
                for (pos, rot, sub_shape) in parts {
                    let q = nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
                        rot[3], rot[0], rot[1], rot[2],
                    ));
                    let iso = Isometry::from_parts(Translation::new(pos[0], pos[1], pos[2]), q);
                    sub.push((iso, Self::build_shape(sub_shape)));
                }
                if sub.is_empty() {
                    SharedShape::ball(0.5)
                } else {
                    SharedShape::compound(sub)
                }
            }
        }
    }

    fn build_collider(spawn: &PhysicsBodySpawn) -> Collider {
        let mut builder = ColliderBuilder::new(Self::build_shape(&spawn.shape))
            .friction(spawn.friction)
            .restitution(spawn.restitution)
            .user_data(spawn.entity.to_u64() as u128);
        if matches!(spawn.kind, BodyKind::Dynamic) && spawn.mass > 0.0 {
            builder = builder.mass(spawn.mass);
        }
        builder.build()
    }

    fn sync_joints(&mut self, inputs: &PhysicsInputBuffer) {
        if !inputs.remove_bodies.is_empty() {
            self.links
                .retain(|_, h| self.impulse_joints.get(*h).is_some());
        }
        for child in &inputs.remove_joints {
            if let Some(h) = self.links.remove(child) {
                self.impulse_joints.remove(h, true);
            }
        }
        let axes = [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ];
        for &(child, link) in &inputs.joints {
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
                for axis in axes {
                    joint = joint.limits(axis, [-angle, angle]);
                }
            }
            if let Some(h) = self.links.remove(&child) {
                self.impulse_joints.remove(h, true);
            }
            self.links
                .insert(child, self.impulse_joints.insert(a.rb, b.rb, joint, true));
        }
        for drive in &inputs.drives {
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
            let v = drive.relative_rotation.to_scaled_axis();
            for (axis, angle) in axes.into_iter().zip(v.to_array()) {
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
    // Only mutate a recycled buffer after the last external reader has released it.
    fn refit(&self, old: Arc<dyn PhysicsSceneQuery>) -> Option<(Arc<RapierQuerySnapshot>, usize)> {
        let erased: Arc<dyn std::any::Any + Send + Sync> = old;
        let mut recycled = erased.downcast::<RapierQuerySnapshot>().ok()?;
        let snapshot = Arc::get_mut(&mut recycled)?;
        if !Arc::ptr_eq(&snapshot.topology, &self.topology)
            || snapshot.physics_origin != self.physics_origin
        {
            return None;
        }
        snapshot.modified.clear();
        for r in self
            .entity_map
            .values()
            .filter(|r| r.kind != BodyKind::Static)
        {
            let position = *self.colliders[r.col].position();
            if *snapshot.colliders[r.col].position() != position {
                snapshot.colliders[r.col].set_position(position);
                snapshot.bodies[r.rb].set_position(*self.bodies[r.rb].position(), false);
                snapshot.modified.push(r.col);
            }
        }
        let count = snapshot.modified.len();
        if count > 0 {
            snapshot.query_pipeline.update_incremental(
                &snapshot.colliders,
                &snapshot.modified,
                &[],
                true,
            );
        }
        Some((recycled, count))
    }
    pub fn snapshot_query(&self) -> RapierQuerySnapshot {
        RapierQuerySnapshot {
            topology: self.topology.clone(),
            modified: vec![],
            trigger_zones: Arc::clone(&self.trigger_zones),
            bodies: self.bodies.clone(),
            colliders: self.colliders.clone(),
            query_pipeline: self.query_pipeline.clone(),
            entity_to_collider: Arc::clone(&self.entity_to_collider),
            collider_to_entity: self.collider_to_entity.clone(),
            physics_origin: self.physics_origin,
        }
    }
}

impl PhysicsBackend for RapierBackend {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer) {
        // Output covers exactly this submission, which may advance zero or several steps.
        self.last_contacts.clear();
        self.last_triggers.clear();
        self.last_step_ms = 0.0;
        self.queries_dirty |= !inputs.spawn_bodies.is_empty()
            || !inputs.remove_bodies.is_empty()
            || !inputs.teleports.is_empty()
            || !inputs.collision_filters.is_empty();
        // 0. Chunk-quantized LWC Floating Origin rebase (keeps f32 solver precision crisp across multi-km worlds!)
        if let Some(viewer) = inputs.viewer_origin {
            self.maybe_rebase_origin(viewer);
        }

        // 1. Remove deactivated entities (e.g. chunk left ActiveSim ring or unloaded)
        for &entity in &inputs.remove_bodies {
            if let Some(rec) = self.entity_map.remove(&entity) {
                Arc::make_mut(&mut self.collider_to_entity).remove(&rec.col);
                Arc::make_mut(&mut self.entity_to_collider).remove(&entity);
                if self.trigger_zones.contains_key(&entity) {
                    Arc::make_mut(&mut self.trigger_zones).remove(&entity);
                }
                self.awake_last_step.remove(&entity);
                self.bodies.remove(
                    rec.rb,
                    &mut self.islands,
                    &mut self.colliders,
                    &mut self.impulse_joints,
                    &mut self.multibody_joints,
                    true,
                );
            }
        }

        // 2. Spawn newly activated ActiveSim physics proxies (on-demand CCD off by default until high speed!)
        for spawn in &inputs.spawn_bodies {
            if self.entity_map.contains_key(&spawn.entity) {
                continue;
            }
            let pos = self.world_to_local(spawn.position);
            let rot = nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
                spawn.rotation.w,
                spawn.rotation.x,
                spawn.rotation.y,
                spawn.rotation.z,
            ));
            let iso = Isometry::from_parts(Translation::from(pos), rot);
            let init_fast = spawn.linear_velocity.length_squared() > CCD_ENABLE_SPEED_SQ;

            let mut rb_builder = match spawn.kind {
                BodyKind::Static => RigidBodyBuilder::fixed(),
                BodyKind::Kinematic => RigidBodyBuilder::kinematic_position_based(),
                BodyKind::Dynamic => RigidBodyBuilder::dynamic()
                    .linvel(vector![
                        spawn.linear_velocity.x,
                        spawn.linear_velocity.y,
                        spawn.linear_velocity.z
                    ])
                    .angvel(vector![
                        spawn.angular_velocity.x,
                        spawn.angular_velocity.y,
                        spawn.angular_velocity.z
                    ])
                    .linear_damping(0.08)
                    .angular_damping(0.15)
                    .ccd_enabled(init_fast),
            };
            rb_builder = rb_builder
                .position(iso)
                .user_data(spawn.entity.to_u64() as u128);
            let rb = self.bodies.insert(rb_builder.build());
            let col = self.colliders.insert_with_parent(
                Self::build_collider(spawn),
                rb,
                &mut self.bodies,
            );

            Arc::make_mut(&mut self.collider_to_entity).insert(col, spawn.entity);
            Arc::make_mut(&mut self.entity_to_collider).insert(spawn.entity, col);
            self.entity_map.insert(
                spawn.entity,
                BodyRecord {
                    rb,
                    col,
                    kind: spawn.kind,
                    previous: None,
                },
            );
            if matches!(spawn.kind, BodyKind::Dynamic) {
                self.awake_last_step.insert(spawn.entity);
            }
        }

        // Low 64 bits identify the collider. The upper half is the optional owner.
        for &(bone, owner) in &inputs.bone_owners {
            if let Some(record) = self.entity_map.get(&bone) {
                self.colliders[record.col].user_data =
                    u128::from(bone.to_u64()) | (u128::from(owner.to_u64()) << 64);
                self.queries_dirty = true;
            }
        }
        self.sync_joints(inputs);
        // 2B. Apply CollisionGroups bitmask filters & generic trigger impulse zones
        for &(entity, memberships, filter) in &inputs.collision_filters {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(col) = self.colliders.get_mut(rec.col)
            {
                col.set_collision_groups(InteractionGroups::new(
                    Group::from_bits_truncate(memberships),
                    Group::from_bits_truncate(filter),
                ));
            }
        }
        for &(entity, impulse) in &inputs.trigger_zones {
            Arc::make_mut(&mut self.trigger_zones).insert(entity, impulse);
            self.queries_dirty = true;
        }

        if self.queries_dirty {
            self.topology = Arc::new(());
        }
        // 3. Apply kinematic targets (characters and rotation motors)
        for &(entity, pos, rot) in &inputs.kinematic_targets {
            let lp = self.world_to_local(pos);
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                let iso = Isometry::from_parts(
                    Translation::from(lp),
                    nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
                        rot.w, rot.x, rot.y, rot.z,
                    )),
                );
                body.set_next_kinematic_position(iso);
            }
        }

        // 4. Apply gameplay / trigger impulses
        for &(entity, imp) in &inputs.impulses {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                body.apply_impulse(vector![imp.x, imp.y, imp.z], true);
            }
        }

        // Steering is continuous. Consume it once per fixed step, not once per draw.

        // 6. Hard-reset teleports (respawn dynamic characters/bodies that got blasted off ledges)
        for &(entity, pos) in &inputs.teleports {
            let lp = self.world_to_local(pos);
            if let Some(rec) = self.entity_map.get_mut(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                rec.previous = None;
                body.set_translation(lp, true);
                body.set_linvel(vector![0.0, 0.0, 0.0], true);
            }
        }
    }

    fn advance(&mut self, inputs: &PhysicsInputBuffer, fixed_dt: f32, steps: u32) {
        self.sync_inputs(inputs);
        if steps <= 1 {
            if steps == 1 {
                self.step(fixed_dt);
            }
            return;
        }
        // Distribute the frame target over all fixed steps. A platform must not travel
        // the entire frame distance during step one and stop for the remaining steps.
        let targets: Vec<_> = inputs
            .kinematic_targets
            .iter()
            .filter_map(|(id, _, _)| {
                let handle = self.entity_map.get(id)?.rb;
                let body = self.bodies.get(handle)?;
                Some((handle, *body.position(), *body.next_position()))
            })
            .collect();
        for i in 1..=steps {
            for (handle, start, end) in &targets {
                let target = if i == steps {
                    *end
                } else {
                    start
                        .try_lerp_slerp(end, i as f32 / steps as f32, 1e-6)
                        .unwrap_or(*end)
                };
                self.bodies[*handle].set_next_kinematic_position(target);
            }
            self.step(fixed_dt);
        }
    }

    fn step(&mut self, fixed_dt: f32) {
        let t0 = Instant::now();
        self.integration_parameters.dt = fixed_dt;

        // Velocity-threshold on-demand CCD: only engage swept CCD on fast-moving bodies (>8 m/s)!
        self.published = None;
        for rec in self.entity_map.values_mut() {
            if !matches!(rec.kind, BodyKind::Dynamic) {
                continue;
            }
            if let Some(body) = self.bodies.get_mut(rec.rb) {
                let p = body.translation();
                let q = body.rotation().quaternion();
                rec.previous = Some((
                    self.physics_origin + DVec3::new(p.x as f64, p.y as f64, p.z as f64),
                    Quat::from_xyzw(q.i, q.j, q.k, q.w).normalize(),
                ));
                let spd_sq = body.linvel().norm_squared();
                if !body.is_ccd_enabled() && spd_sq > CCD_ENABLE_SPEED_SQ {
                    body.enable_ccd(true);
                } else if body.is_ccd_enabled() && spd_sq < CCD_DISABLE_SPEED_SQ {
                    body.enable_ccd(false);
                }
            }
        }

        // Note: `pipeline.step` updates `self.query_pipeline` in-place (zero redundant update call!).
        self.pipeline.step(
            &self.gravity,
            &self.integration_parameters,
            &mut self.islands,
            &mut self.broad_phase,
            &mut self.narrow_phase,
            &mut self.bodies,
            &mut self.colliders,
            &mut self.impulse_joints,
            &mut self.multibody_joints,
            &mut self.ccd_solver,
            Some(&mut self.query_pipeline),
            &(),
            &(),
        );

        // Harvest active contacts (with exact world-space contact point!) & generic Trigger Impulse Zones
        let mut trigger_kicks: Vec<(EntityId, EntityId, RigidBodyHandle, Vec3)> = Vec::new();
        for pair in self.narrow_phase.contact_pairs() {
            if !pair.has_any_active_contact {
                continue;
            }
            let Some(&ea) = self.collider_to_entity.get(&pair.collider1) else {
                continue;
            };
            let Some(&eb) = self.collider_to_entity.get(&pair.collider2) else {
                continue;
            };
            let col1_iso = m_iso_helper(&self.bodies, &self.colliders, pair.collider1);
            let mut max_imp = pair.total_impulse_magnitude();
            let mut best_n = Vec3::Y;
            let mut best_pt = DVec3::ZERO;
            let mut found_pt = false;
            for m in &pair.manifolds {
                best_n = Vec3::new(m.data.normal.x, m.data.normal.y, m.data.normal.z);
                for sc in &m.data.solver_contacts {
                    let s_imp = sc.warmstart_impulse.abs();
                    if s_imp >= max_imp || !found_pt {
                        max_imp = max_imp.max(s_imp);
                        best_pt = self.local_to_world(sc.point.coords);
                        found_pt = true;
                    }
                }
                let iso1 = m
                    .data
                    .rigid_body1
                    .and_then(|rb| self.bodies.get(rb))
                    .map(|b| *b.position())
                    .unwrap_or(col1_iso);
                for pt in &m.points {
                    let imp = pt.data.impulse.abs().max(pt.data.warmstart_impulse.abs());
                    if imp > max_imp {
                        max_imp = imp;
                    }
                    if !found_pt && pt.dist <= 0.05 {
                        let wp_local = iso1.transform_point(&pt.local_p1);
                        best_pt = self.local_to_world(wp_local.coords);
                        found_pt = true;
                    }
                }
            }
            if let (Some(ra), Some(rb)) = (self.entity_map.get(&ea), self.entity_map.get(&eb)) {
                let a_dyn = matches!(ra.kind, BodyKind::Dynamic);
                let b_dyn = matches!(rb.kind, BodyKind::Dynamic);
                if max_imp <= 0.25 && found_pt && (a_dyn || b_dyn) {
                    let va = self
                        .bodies
                        .get(ra.rb)
                        .map(|b| *b.linvel())
                        .unwrap_or_default();
                    let vb = self
                        .bodies
                        .get(rb.rb)
                        .map(|b| *b.linvel())
                        .unwrap_or_default();
                    let rel_v = Vec3::new(vb.x - va.x, vb.y - va.y, vb.z - va.z);
                    let m_eff = if b_dyn {
                        self.bodies.get(rb.rb).map(|b| b.mass()).unwrap_or(1.0)
                    } else {
                        self.bodies.get(ra.rb).map(|b| b.mass()).unwrap_or(1.0)
                    };
                    max_imp = max_imp.max(rel_v.length() * m_eff.max(0.5));
                }
                if let Some(&imp) = self.trigger_zones.get(&ea)
                    && b_dyn
                {
                    trigger_kicks.push((ea, eb, rb.rb, imp));
                } else if let Some(&imp) = self.trigger_zones.get(&eb)
                    && a_dyn
                {
                    trigger_kicks.push((eb, ea, ra.rb, imp));
                }
            }
            if max_imp > 0.25 {
                self.last_contacts.push(ContactEvent {
                    entity_a: ea,
                    entity_b: eb,
                    normal: best_n,
                    point: best_pt,
                    impulse: max_imp,
                });
            }
        }
        for (trig_e, other_e, rb_handle, impulse) in trigger_kicks {
            if let Some(body) = self.bodies.get_mut(rb_handle) {
                let v = *body.linvel();
                let mut next_v = v;
                let mut applied = false;
                if impulse.y.abs() > 1e-4 && v.y < impulse.y * 0.6 {
                    next_v.y = impulse.y;
                    applied = true;
                }
                if impulse.x.abs() > 1e-4 || impulse.z.abs() > 1e-4 {
                    next_v.x += impulse.x;
                    next_v.z += impulse.z;
                    applied = true;
                }
                if applied {
                    body.set_linvel(next_v, true);
                    self.last_triggers.push(TriggerEvent {
                        trigger_entity: trig_e,
                        other_entity: other_e,
                        impulse_applied: impulse,
                    });
                }
            }
        }

        self.queries_dirty = false;
        self.last_step_ms += t0.elapsed().as_secs_f32() * 1000.0;
    }

    fn write_outputs(&mut self, outputs: &mut PhysicsOutputBuffer) {
        if self.queries_dirty {
            self.published = None;
            // The solver may not have run since a spawn, teleport or origin shift.
            self.bodies
                .propagate_modified_body_positions_to_colliders(&mut self.colliders);
            self.query_pipeline.update(&self.colliders);
            self.queries_dirty = false;
        }
        let recycled = outputs.query_snapshot.take();
        outputs.clear();
        outputs.joint_count = self.links.len() as u32;
        outputs.active_body_count = self.entity_map.len() as u32;
        outputs.physics_origin = self.physics_origin;
        outputs.step_ms = self.last_step_ms;
        let mut sleeping = 0u32;

        for (&entity, rec) in &self.entity_map {
            if !matches!(rec.kind, BodyKind::Dynamic) {
                continue;
            }
            if let Some(body) = self.bodies.get(rec.rb) {
                let is_sleep = body.is_sleeping();
                if is_sleep {
                    sleeping += 1;
                    // Skip steady-state sleeping bodies; emit only 1 final settled transform on sleep transition!
                    if !self.awake_last_step.remove(&entity) {
                        continue;
                    }
                } else {
                    self.awake_last_step.insert(entity);
                }
                let iso = body.position();
                let r = iso.rotation.quaternion();
                let av = body.angvel();
                outputs.angular_velocities.push(Vec3::new(av.x, av.y, av.z));
                let lv = body.linvel();
                let pose = (
                    self.local_to_world(iso.translation.vector),
                    Quat::from_xyzw(r.i, r.j, r.k, r.w).normalize(),
                );
                outputs.previous_dynamic.push(if is_sleep {
                    pose
                } else {
                    rec.previous.unwrap_or(pose)
                });
                outputs.dynamic_transforms.push((
                    entity,
                    pose.0,
                    pose.1,
                    Vec3::new(lv.x, lv.y, lv.z),
                ));
            }
        }
        outputs.sleeping_body_count = sleeping;
        outputs.contacts.extend_from_slice(&self.last_contacts);
        outputs
            .trigger_events
            .extend_from_slice(&self.last_triggers);
        // No integration and no structural edit means the immutable query is still current.
        if self.published.is_none() {
            let start = std::time::Instant::now();
            self.published = Some(
                if let Some((snapshot, n)) = recycled.and_then(|s| self.refit(s)) {
                    outputs.refitted_colliders = Some(n);
                    snapshot
                } else {
                    Arc::new(self.snapshot_query())
                },
            );
            outputs.query_clone_ms = start.elapsed().as_secs_f32() * 1000.;
        }
        outputs.query_snapshot = Some(self.published.as_ref().unwrap().clone());
    }

    fn scene_query(&self) -> &dyn PhysicsSceneQuery {
        self
    }
}

fn m_iso_helper(
    bodies: &RigidBodySet,
    colliders: &ColliderSet,
    col_handle: ColliderHandle,
) -> Isometry<f32> {
    if let Some(c) = colliders.get(col_handle) {
        *c.position()
    } else {
        let _ = bodies;
        Isometry::identity()
    }
}
