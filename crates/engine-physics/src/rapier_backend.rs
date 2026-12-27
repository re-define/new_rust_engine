mod contacts;
mod joints;
#[cfg(test)]
mod tests;

use self::contacts::{Contacts, OwnerFilterHooks};
use crate::backend::{
    BodyKind, ContactEvent, PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer,
    PhysicsOutputBuffer, TriggerEvent,
};
use crate::geometry::{
    local_pose, local_to_world, na_to_quat, next_origin, substep_pose, world_to_local,
};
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
    /// Persistent sorted index of `BodyKind::Dynamic` entities eliminating full-map scans & sorts.
    dynamic_entities: Vec<EntityId>,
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
            dynamic_entities: Vec::new(),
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

    fn remove_bodies(&mut self, entities: &[EntityId]) {
        for &entity in entities {
            if let Some(rec) = self.entity_map.remove(&entity) {
                if matches!(rec.kind, BodyKind::Dynamic)
                    && let Ok(idx) = self
                        .dynamic_entities
                        .binary_search_by_key(&entity.to_u64(), |e| e.to_u64())
                {
                    self.dynamic_entities.remove(idx);
                }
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
    }

    fn spawn_bodies(&mut self, spawns: &[PhysicsBodySpawn]) {
        for spawn in spawns {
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
                if let Err(idx) = self
                    .dynamic_entities
                    .binary_search_by_key(&spawn.entity.to_u64(), |e| e.to_u64())
                {
                    self.dynamic_entities.insert(idx, spawn.entity);
                }
                self.awake_last_step.insert(spawn.entity);
            }
        }
    }

    fn apply_collider_metadata(&mut self, inputs: &PhysicsInputBuffer) {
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
    }

    fn apply_motion_commands(&mut self, inputs: &PhysicsInputBuffer) {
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
        for &(entity, imp) in &inputs.impulses {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                body.apply_impulse(vector![imp.x, imp.y, imp.z], true);
            }
        }
        for &(entity, pos) in &inputs.teleports {
            let lp = world_to_local(self.physics_origin, pos);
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

    fn prepare_dynamic_bodies_for_step(&mut self) {
        // Velocity-threshold on-demand CCD: only iterate live dynamic bodies (never static world).
        for &entity in &self.dynamic_entities {
            let Some(rec) = self.entity_map.get_mut(&entity) else {
                continue;
            };
            if let Some(body) = self.bodies.get_mut(rec.rb) {
                rec.previous = Some(DynamicSample {
                    pose: (
                        local_to_world(self.physics_origin, *body.translation()),
                        na_to_quat(body.rotation()),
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
    }

    fn refresh_kinematic_mass_properties(&mut self) {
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
    }
}

impl PhysicsBackend for RapierBackend {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer) {
        // Output covers exactly this submission, which may advance zero or several steps.
        self.last_contacts.clear();
        self.substep = 0;
        self.last_triggers.clear();
        self.last_step_ms = 0.0;
        if let Some(viewer) = inputs.viewer_origin {
            self.maybe_rebase_origin(viewer);
        }
        self.remove_bodies(&inputs.remove_bodies);
        self.spawn_bodies(&inputs.spawn_bodies);
        self.sync_joints(inputs);
        self.apply_collider_metadata(inputs);
        self.apply_motion_commands(inputs);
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

        self.prepare_dynamic_bodies_for_step();
        {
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
        }
        self.refresh_kinematic_mass_properties();
        self.process_post_step_contacts_and_triggers();
        self.project_kinematic_anchors();
        self.last_step_ms += t0.elapsed().as_secs_f32() * 1000.0;
    }

    fn write_outputs(&mut self, outputs: &mut PhysicsOutputBuffer) {
        outputs.clear();
        outputs.active_body_count = self.entity_map.len() as u32;
        outputs.physics_origin = self.physics_origin;
        outputs.step_ms = self.last_step_ms;

        for &entity in &self.dynamic_entities {
            let rec = &self.entity_map[&entity];
            if let Some(body) = self.bodies.get(rec.rb) {
                let is_sleep = body.is_sleeping();
                if is_sleep {
                    // Skip steady-state sleeping bodies; emit only 1 final settled transform on sleep transition!
                    if !self.awake_last_step.remove(&entity) {
                        continue;
                    }
                } else {
                    self.awake_last_step.insert(entity);
                }
                let iso = body.position();
                let av = body.angvel();
                let lv = body.linvel();
                let pose = (
                    local_to_world(self.physics_origin, iso.translation.vector),
                    na_to_quat(&iso.rotation),
                );
                let prev = if is_sleep {
                    pose
                } else {
                    rec.previous.map_or(pose, |s| s.pose)
                };
                outputs.bodies.push(crate::DynamicBodySample {
                    entity,
                    position: pose.0,
                    rotation: pose.1,
                    linear_velocity: Vec3::new(lv.x, lv.y, lv.z),
                    angular_velocity: Vec3::new(av.x, av.y, av.z),
                    prev_position: prev.0,
                    prev_rotation: prev.1,
                });
            }
        }
        outputs.contacts.extend_from_slice(&self.last_contacts);
        outputs
            .trigger_events
            .extend_from_slice(&self.last_triggers);
    }
}
