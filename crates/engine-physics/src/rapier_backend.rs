use crate::backend::{
    BodyKind, ContactEvent, PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer,
    PhysicsOutputBuffer, TriggerEvent,
};
use crate::geometry::{local_pose, next_origin, substep_pose};
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use rapier3d::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const CCD_ENABLE_SPEED_SQ: f32 = 64.0; // Enable CCD on dynamic bodies moving > 8 m/s
const CCD_DISABLE_SPEED_SQ: f32 = 25.0; // Disable CCD once settled below 5 m/s

struct BodyRecord {
    rb: RigidBodyHandle,
    col: ColliderHandle,
    kind: BodyKind,
    previous: Option<(DVec3, Quat)>,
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
    collider_to_entity: HashMap<ColliderHandle, EntityId>,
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
            collider_to_entity: HashMap::new(),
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
        for handle in self.links.values() {
            let Some(joint) = self.impulse_joints.get(*handle) else {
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
                self.collider_to_entity.remove(&rec.col);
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

            self.collider_to_entity.insert(col, spawn.entity);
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
            let col1_iso = *self.colliders[pair.collider1].position();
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
                    substep: self.substep,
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
    }
}
