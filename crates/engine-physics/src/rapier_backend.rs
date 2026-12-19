use crate::backend::{
    BodyKind, ContactEvent, PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer,
    PhysicsOutputBuffer, TriggerEvent,
};
use crate::geometry::{local_pose, next_origin, substep_pose};
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use rapier3d::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

const CCD_ENABLE_SPEED_SQ: f32 = 64.0; // Enable CCD on dynamic bodies moving > 8 m/s
const CCD_DISABLE_SPEED_SQ: f32 = 25.0; // Disable CCD once settled below 5 m/s

struct BodyRecord {
    rb: RigidBodyHandle,
    col: ColliderHandle,
    kind: BodyKind,
    owner: Option<EntityId>,
    previous: Option<DynamicSample>,
}

/// Excludes contacts and intersections between a bone proxy and its own owning actor,
/// preserving full cross-actor bone-vs-capsule interaction symmetrically with `QueryWorld`.
struct OwnerFilterHooks<'a> {
    records: &'a HashMap<EntityId, BodyRecord>,
}

impl OwnerFilterHooks<'_> {
    fn allows_pair(&self, colliders: &ColliderSet, c1: ColliderHandle, c2: ColliderHandle) -> bool {
        let ea = EntityId::from_u64(colliders[c1].user_data as u64);
        let eb = EntityId::from_u64(colliders[c2].user_data as u64);
        let oa = self.records.get(&ea).and_then(|r| r.owner);
        let ob = self.records.get(&eb).and_then(|r| r.owner);
        oa != Some(eb) && ob != Some(ea) && (oa.is_none() || oa != ob)
    }
}

impl PhysicsHooks for OwnerFilterHooks<'_> {
    fn filter_contact_pair(&self, context: &PairFilterContext) -> Option<SolverFlags> {
        self.allows_pair(context.colliders, context.collider1, context.collider2)
            .then_some(SolverFlags::COMPUTE_IMPULSES)
    }

    fn filter_intersection_pair(&self, context: &PairFilterContext) -> bool {
        self.allows_pair(context.colliders, context.collider1, context.collider2)
    }
}

#[derive(Clone, Copy)]
struct DynamicSample {
    pose: (DVec3, Quat),
    center: Point<f32>,
    velocity: RigidBodyVelocity,
}

impl BodyRecord {
    fn incoming_velocity(&self, bodies: &RigidBodySet, point: &Point<f32>) -> Vector<f32> {
        // Dynamic velocities already include restitution after the solve. The
        // prescribed velocity of a kinematic is computed during this very step.
        match self.previous {
            Some(s) => s.velocity.velocity_at_point(point, &s.center),
            None => bodies[self.rb].velocity_at_point(point),
        }
    }
}

/// Read impulses while the solved manifolds still exist. A bounce can separate
/// the colliders before the end-of-step narrow phase runs.
struct Contacts<'a> {
    records: &'a HashMap<EntityId, BodyRecord>,
    origin: DVec3,
    substep: u32,
    events: Mutex<&'a mut Vec<ContactEvent>>,
}

impl Contacts<'_> {
    fn record(
        &self,
        bodies: &RigidBodySet,
        colliders: &ColliderSet,
        pair: &ContactPair,
        impulse: f32,
    ) {
        let [a, b] = [pair.collider1, pair.collider2]
            .map(|h| EntityId::from_u64(colliders[h].user_data as u64));
        // Select the normal and point together, including compound subshapes.
        let Some((m, p)) = pair
            .manifolds
            .iter()
            .flat_map(|m| m.points.iter().map(move |p| (m, p)))
            .max_by(|(_, a), (_, b)| a.data.impulse.total_cmp(&b.data.impulse))
        else {
            return;
        };
        let normal = m.data.normal;
        let shape = colliders[pair.collider1].position() * m.subshape_pos1.unwrap_or_default();
        let point = shape * p.local_p1 + normal * (0.5 * p.dist);
        let va = self.records[&a].incoming_velocity(bodies, &point);
        let vb = self.records[&b].incoming_velocity(bodies, &point);
        self.events.lock().unwrap().push(ContactEvent {
            substep: self.substep,
            entity_a: a,
            entity_b: b,
            normal: Vec3::new(normal.x, normal.y, normal.z),
            point: self.origin + DVec3::new(point.x as f64, point.y as f64, point.z as f64),
            normal_speeds: [va.dot(&normal), -vb.dot(&normal)],
            impulse,
        });
    }
}

impl EventHandler for Contacts<'_> {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        _: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
    }

    fn handle_contact_force_event(
        &self,
        dt: f32,
        bodies: &RigidBodySet,
        colliders: &ColliderSet,
        pair: &ContactPair,
        force: f32,
    ) {
        self.record(bodies, colliders, pair, force * dt);
    }
}

/// Pure-Rust deterministic physics engine backend powered by `rapier3d`:
/// - Chunk-quantized LWC floating origin (`physics_origin: DVec3`)
/// - Full shape library (`Box`, `Sphere`, `CapsuleY`, `ConvexHull`, `TriMesh`, `HeightField`, `Compound`)
/// - `CollisionGroups` bitmask filtering & generic Trigger Impulse Zones
/// - Velocity-threshold on-demand CCD & sleeping-body output filtering
pub struct RapierBackend {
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
    physics_origin: DVec3,
    entity_map: HashMap<EntityId, BodyRecord>,
    trigger_zones: HashMap<EntityId, Vec3>,
    awake_last_step: HashSet<EntityId>,
    substep: u32,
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
            physics_origin: DVec3::ZERO,
            entity_map: HashMap::new(),
            trigger_zones: HashMap::new(),
            awake_last_step: HashSet::new(),
            substep: 0,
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
        let new_origin = next_origin(self.physics_origin, viewer_origin);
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
    }

    fn build_collider(spawn: &PhysicsBodySpawn) -> Collider {
        let mut builder = ColliderBuilder::new(spawn.shape.0.clone())
            .active_events(ActiveEvents::CONTACT_FORCE_EVENTS)
            .friction(spawn.friction)
            .restitution(spawn.restitution)
            .user_data(spawn.entity.to_u64() as u128);
        if matches!(spawn.kind, BodyKind::Dynamic) && spawn.mass > 0.0 {
            builder = builder.mass(spawn.mass);
        }
        builder.build()
    }

    /// An animated parent is prescribed, so it cannot share the positional
    /// correction with its child. Project the spherical joint constraint after
    /// CCD and contact resolution, retaining the dynamic body's free rotation.
    /// Fully dynamic joints remain under the iterative solver's control.
    fn project_kinematic_anchors(&mut self) {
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
            if drive.stiffness <= 0. && drive.damping <= 0. {
                for axis in axes {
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
            for (axis, angle) in axes.into_iter().zip(angles) {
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

impl PhysicsBackend for RapierBackend {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer) {
        // Output covers exactly this submission, which may advance zero or several steps.
        self.last_contacts.clear();
        self.substep = 0;
        self.last_triggers.clear();
        self.last_step_ms = 0.0;
        // 0. Chunk-quantized LWC Floating Origin rebase (keeps f32 solver precision crisp across multi-km worlds!)
        if let Some(viewer) = inputs.viewer_origin {
            self.maybe_rebase_origin(viewer);
        }

        // 1. Remove deactivated entities (e.g. chunk left ActiveSim ring or unloaded)
        for &entity in &inputs.remove_bodies {
            if let Some(rec) = self.entity_map.remove(&entity) {
                self.trigger_zones.remove(&entity);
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
            let iso = local_pose(self.physics_origin, spawn.position, spawn.rotation);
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

            self.entity_map.insert(
                spawn.entity,
                BodyRecord {
                    rb,
                    col,
                    kind: spawn.kind,
                    owner: None,
                    previous: None,
                },
            );
            if matches!(spawn.kind, BodyKind::Dynamic) {
                self.awake_last_step.insert(spawn.entity);
            }
        }

        self.sync_joints(inputs);
        // 2A. Sync bone ownership and enable pair-filter hooks only on owned bone colliders
        for &(entity, owner) in &inputs.bone_owners {
            if let Some(rec) = self.entity_map.get_mut(&entity) {
                rec.owner = Some(owner);
                if let Some(col) = self.colliders.get_mut(rec.col) {
                    col.set_active_hooks(
                        ActiveHooks::FILTER_CONTACT_PAIRS | ActiveHooks::FILTER_INTERSECTION_PAIR,
                    );
                }
            }
        }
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
            self.trigger_zones.insert(entity, impulse);
        }
        for (entity, shape) in &inputs.shape_changes {
            if let Some(rec) = self.entity_map.get(entity) {
                self.colliders[rec.col].set_shape(shape.0.clone());
            }
        }
        // 3. Apply kinematic targets (characters and rotation motors)
        for &(entity, pos, rot) in &inputs.pose_targets {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                let iso = local_pose(self.physics_origin, pos, rot);
                match rec.kind {
                    BodyKind::Static => body.set_position(iso, false),
                    BodyKind::Kinematic => body.set_next_kinematic_position(iso),
                    BodyKind::Dynamic => {}
                }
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

        // 6. Hard-reset teleports (respawn dynamic characters/bodies that got blasted off ledges)
        for &(entity, pos) in &inputs.teleports {
            let lp = self.world_to_local(pos);
            if let Some(rec) = self.entity_map.get_mut(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                rec.previous = None;
                body.set_translation(lp, true);
                body.set_linvel(vector![0.0, 0.0, 0.0], true);
                body.set_angvel(vector![0.0, 0.0, 0.0], true);
            }
        }
    }

    fn advance(&mut self, inputs: &PhysicsInputBuffer, fixed_dt: f32, steps: u32) {
        self.sync_inputs(inputs);
        if steps <= 1 {
            if steps == 1 {
                self.step(fixed_dt);
            } else {
                // A paused editor can reposition a platform. Do not carry the edit as
                // an artificial launch velocity into the first step after unpausing.
                for (id, _, _) in &inputs.pose_targets {
                    if let Some(rec) = self.entity_map.get(id)
                        && rec.kind == BodyKind::Kinematic
                    {
                        let body = &mut self.bodies[rec.rb];
                        body.set_position(*body.next_position(), false);
                    }
                }
            }
            return;
        }
        // Distribute the frame target over all fixed steps. A platform must not travel
        // the entire frame distance during step one and stop for the remaining steps.
        let targets: Vec<_> = inputs
            .pose_targets
            .iter()
            .filter_map(|(id, _, _)| {
                let record = self.entity_map.get(id)?;
                if record.kind != BodyKind::Kinematic {
                    return None;
                }
                let handle = record.rb;
                let body = self.bodies.get(handle)?;
                Some((handle, *body.position(), *body.next_position()))
            })
            .collect();
        for i in 1..=steps {
            for (handle, start, end) in &targets {
                let target = substep_pose(start, end, i, steps);
                self.bodies[*handle].set_next_kinematic_position(target);
            }
            self.step(fixed_dt);
        }
    }

    fn step(&mut self, fixed_dt: f32) {
        self.substep += 1;
        let t0 = Instant::now();
        self.integration_parameters.dt = fixed_dt;

        // Velocity-threshold on-demand CCD: only engage swept CCD on fast-moving bodies (>8 m/s)!
        for rec in self.entity_map.values_mut() {
            if !matches!(rec.kind, BodyKind::Dynamic) {
                continue;
            }
            if let Some(body) = self.bodies.get_mut(rec.rb) {
                let p = body.translation();
                let q = body.rotation().quaternion();
                rec.previous = Some(DynamicSample {
                    pose: (
                        self.physics_origin + DVec3::new(p.x as f64, p.y as f64, p.z as f64),
                        Quat::from_xyzw(q.i, q.j, q.k, q.w).normalize(),
                    ),
                    center: *body.center_of_mass(),
                    velocity: RigidBodyVelocity::new(*body.linvel(), *body.angvel()),
                });
                let spd_sq = body.linvel().norm_squared();
                if !body.is_ccd_enabled() && spd_sq > CCD_ENABLE_SPEED_SQ {
                    body.enable_ccd(true);
                } else if body.is_ccd_enabled() && spd_sq < CCD_DISABLE_SPEED_SQ {
                    body.enable_ccd(false);
                }
            }
        }

        let hooks = OwnerFilterHooks {
            records: &self.entity_map,
        };
        let contacts = Contacts {
            records: &self.entity_map,
            origin: self.physics_origin,
            substep: self.substep,
            events: Mutex::new(&mut self.last_contacts),
        };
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
            None,
            &hooks,
            &contacts,
        );

        // Rapier 0.22 advances position-based kinematics but only refreshes dynamic
        // world mass properties at the end of a step. A stale COM turns distance
        // travelled into a lever arm, both here and in the next substep's solver.
        for &handle in self.islands.active_kinematic_bodies() {
            let body = &self.bodies[handle];
            let com = body.position() * body.mass_properties().local_mprops.local_com;
            if com != *body.center_of_mass() {
                self.bodies[handle].recompute_mass_properties_from_colliders(&self.colliders);
            }
        }

        // Newly overlapping pairs may be separated by a trigger before any
        // impulse is solved. Report the contact with zero physical impulse.
        let mut trigger_kicks = Vec::new();
        for pair in self.narrow_phase.contact_pairs() {
            if !pair.has_any_active_contact {
                continue;
            }
            if pair.total_impulse_magnitude() == 0. {
                contacts.record(&self.bodies, &self.colliders, pair, 0.);
            }
            if self.trigger_zones.is_empty() {
                continue;
            }
            let [ea, eb] = [pair.collider1, pair.collider2]
                .map(|h| EntityId::from_u64(self.colliders[h].user_data as u64));
            let (ra, rb) = (&self.entity_map[&ea], &self.entity_map[&eb]);
            if let Some(&imp) = self.trigger_zones.get(&ea)
                && rb.kind == BodyKind::Dynamic
            {
                trigger_kicks.push((ea, eb, rb.rb, imp));
            } else if let Some(&imp) = self.trigger_zones.get(&eb)
                && ra.kind == BodyKind::Dynamic
            {
                trigger_kicks.push((eb, ea, ra.rb, imp));
            }
        }
        for (trig_e, other_e, rb_handle, impulse) in trigger_kicks {
            if let Some(body) = self.bodies.get_mut(rb_handle) {
                let v = *body.linvel();
                let mut next_v = v;
                let mut applied = false;
                if (impulse.y > 1e-4 && v.y < impulse.y * 0.6)
                    || (impulse.y < -1e-4 && v.y > impulse.y * 0.6)
                {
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

        self.project_kinematic_anchors();
        self.last_step_ms += t0.elapsed().as_secs_f32() * 1000.0;
    }

    fn write_outputs(&mut self, outputs: &mut PhysicsOutputBuffer) {
        outputs.clear();
        outputs.joint_count = self.links.len() as u32;
        outputs.active_body_count = self.entity_map.len() as u32;
        outputs.physics_origin = self.physics_origin;
        outputs.step_ms = self.last_step_ms;
        let mut sleeping = 0u32;

        let mut dynamic_entities: Vec<EntityId> = self
            .entity_map
            .iter()
            .filter_map(|(&entity, rec)| matches!(rec.kind, BodyKind::Dynamic).then_some(entity))
            .collect();
        dynamic_entities.sort_unstable_by_key(|e| e.to_u64());

        for entity in dynamic_entities {
            let rec = &self.entity_map[&entity];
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
                    rec.previous.map_or(pose, |s| s.pose)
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JointLink;
    use engine_assets::ColliderShape;
    use engine_core::time::FIXED_DT;

    fn sphere(id: u32, kind: BodyKind, position: DVec3) -> PhysicsBodySpawn {
        PhysicsBodySpawn {
            entity: EntityId::new(id, 1),
            kind,
            position,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Sphere { radius: 0.08 }.into(),
            mass: 1.,
            friction: 0.,
            restitution: 0.8,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        }
    }

    #[test]
    fn moving_joint_velocity_is_independent_of_distance_and_rebasing() {
        let mut backend = RapierBackend::new();
        let mut input = PhysicsInputBuffer::default();
        let start = DVec3::new(0., 1., 200.);
        let parent = sphere(1, BodyKind::Kinematic, start);
        let child = sphere(2, BodyKind::Dynamic, start - 0.28 * DVec3::Y);
        let (a, b) = (parent.entity, child.entity);
        input.spawn_bodies.extend([parent, child]);
        input.joints.push((
            b,
            JointLink {
                parent: a,
                parent_anchor: -0.28 * Vec3::Y,
                child_anchor: Vec3::ZERO,
                angular_limit: None,
            },
        ));
        backend.advance(&input, FIXED_DT, 1);
        for frame in 1..=480 {
            input.clear();
            let t = frame as f32 * 2. * FIXED_DT;
            let target = start + DVec3::Z * (5.2 * t as f64);
            input.viewer_origin = Some(target);
            input
                .pose_targets
                .push((a, target, Quat::from_rotation_x(0.6 * (7. * t).sin())));
            backend.advance(&input, FIXED_DT, 2);
            let parent = &backend.bodies[backend.entity_map[&a].rb];
            let child = &backend.bodies[backend.entity_map[&b].rb];
            let anchor = parent.position() * point![0., -0.28, 0.];
            let speed = parent.velocity_at_point(&anchor).norm();
            // 5.2 m/s translation + at most 0.28 m * 4.2 rad/s of swing.
            assert!(speed < 6.5, "frame {frame}: {speed} m/s");
            assert!(child.linvel().norm() < 7.);
            assert!((anchor.coords - child.translation()).norm() < 0.001);
        }
        assert_ne!(backend.physics_origin(), DVec3::ZERO);
    }

    #[test]
    fn rebound_reports_incoming_speed_and_solved_impulse() {
        let mut backend = RapierBackend::new();
        let wall = sphere(1, BodyKind::Kinematic, DVec3::ZERO);
        let mut ball = sphere(2, BodyKind::Dynamic, DVec3::X * 0.20);
        ball.linear_velocity = -Vec3::X * 3.;
        let id = ball.entity;
        let mut input = PhysicsInputBuffer::default();
        input.spawn_bodies.extend([wall, ball]);
        backend.advance(&input, FIXED_DT, 3);
        let hit = backend
            .last_contacts
            .iter()
            .find(|c| c.impulse > 2.)
            .unwrap();
        let source = usize::from(hit.entity_b == id);
        assert!((hit.normal_speeds[source] - 3.).abs() < 0.05);
        assert_eq!(hit.normal_speeds[1 - source], 0.);
        assert!(backend.bodies[backend.entity_map[&id].rb].linvel().x > 0.);
    }

    #[test]
    fn zero_stiffness_and_damping_drive_swings_freely_and_negative_w_converges() {
        let mut backend = RapierBackend::new();
        let a = EntityId::new(1, 1);
        let b = EntityId::new(2, 1);
        let mut input = PhysicsInputBuffer::default();
        input.spawn_bodies.extend([
            sphere(1, BodyKind::Kinematic, DVec3::new(0., 2., 0.)),
            sphere(2, BodyKind::Dynamic, DVec3::new(0., 1.5, 0.)),
        ]);
        input.joints.push((
            b,
            JointLink {
                parent: a,
                parent_anchor: Vec3::new(0., -0.5, 0.),
                child_anchor: Vec3::ZERO,
                angular_limit: None,
            },
        ));
        // Zero stiffness/damping must disable angular motors so angular impulse spins freely.
        input.drives.push(crate::JointDrive {
            child: b,
            relative_rotation: Quat::IDENTITY,
            stiffness: 0.0,
            damping: 0.0,
        });
        backend.advance(&input, FIXED_DT, 1);
        backend.bodies[backend.entity_map[&b].rb].set_angvel(vector![0., 5., 0.], true);
        input.clear();
        input.drives.push(crate::JointDrive {
            child: b,
            relative_rotation: Quat::IDENTITY,
            stiffness: 0.0,
            damping: 0.0,
        });
        backend.advance(&input, FIXED_DT, 4);
        assert!(
            backend.bodies[backend.entity_map[&b].rb].angvel().y > 3.5,
            "zero stiffness/damping motor must not lock angular velocity"
        );

        // Negative-w target quaternion (-q represents the same small rotation as +q).
        let target = -Quat::from_rotation_x(0.35);
        assert!(target.w < 0.0);
        for _ in 0..40 {
            input.clear();
            input.drives.push(crate::JointDrive {
                child: b,
                relative_rotation: target,
                stiffness: 180.0,
                damping: 18.0,
            });
            backend.advance(&input, FIXED_DT, 1);
        }
        let iso = backend.bodies[backend.entity_map[&b].rb].position();
        let r = iso.rotation.quaternion();
        let actual = Quat::from_xyzw(r.i, r.j, r.k, r.w).normalize();
        assert!(
            actual.angle_between(Quat::from_rotation_x(0.35)) < 0.12,
            "negative-w target should converge near +0.35 rad, got angle_err={}",
            actual.angle_between(Quat::from_rotation_x(0.35))
        );
    }

    #[test]
    fn sibling_bones_do_not_self_collide() {
        let mut backend = RapierBackend::new();
        let owner = EntityId::new(10, 1);
        let bone_a = EntityId::new(11, 1);
        let bone_b = EntityId::new(12, 1);
        let mut input = PhysicsInputBuffer::default();
        input.spawn_bodies.extend([
            sphere(11, BodyKind::Dynamic, DVec3::ZERO),
            sphere(12, BodyKind::Dynamic, DVec3::new(0.05, 0., 0.)),
        ]);
        input.bone_owners.extend([(bone_a, owner), (bone_b, owner)]);
        backend.advance(&input, FIXED_DT, 3);
        assert!(
            backend.last_contacts.is_empty(),
            "sibling bones of the same owner must not generate self-contacts"
        );
    }
}
