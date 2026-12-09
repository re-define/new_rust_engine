use crate::backend::{
    BodyKind, ContactEvent, PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer,
    PhysicsOutputBuffer, PhysicsSceneQuery, SweepHit,
};
use engine_assets::ColliderShape;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use rapier3d::prelude::*;
use std::collections::HashMap;
use std::time::Instant;

struct BodyRecord {
    rb: RigidBodyHandle,
    col: ColliderHandle,
    kind: BodyKind,
    is_spring_pad: bool,
    spring_impulse: f32,
}

/// Pure-Rust deterministic physics engine backend powered by `rapier3d`.
pub struct RapierBackend {
    gravity: Vector<f32>,
    integration_parameters: IntegrationParameters,
    pipeline: PhysicsPipeline,
    islands: IslandManager,
    broad_phase: DefaultBroadPhase,
    narrow_phase: NarrowPhase,
    bodies: RigidBodySet,
    colliders: ColliderSet,
    impulse_joints: ImpulseJointSet,
    multibody_joints: MultibodyJointSet,
    ccd_solver: CCDSolver,
    query_pipeline: QueryPipeline,
    entity_map: HashMap<EntityId, BodyRecord>,
    collider_to_entity: HashMap<ColliderHandle, EntityId>,
    last_contacts: Vec<ContactEvent>,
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
            impulse_joints: ImpulseJointSet::new(),
            multibody_joints: MultibodyJointSet::new(),
            ccd_solver: CCDSolver::new(),
            query_pipeline: QueryPipeline::new(),
            entity_map: HashMap::new(),
            collider_to_entity: HashMap::new(),
            last_contacts: Vec::new(),
            last_step_ms: 0.0,
        }
    }

    fn build_collider(spawn: &PhysicsBodySpawn) -> Collider {
        let mut builder = match spawn.shape {
            ColliderShape::Box { half_extents } => {
                ColliderBuilder::cuboid(half_extents[0].max(0.05), half_extents[1].max(0.05), half_extents[2].max(0.05))
            }
            ColliderShape::Sphere { radius } => ColliderBuilder::ball(radius.max(0.05)),
            ColliderShape::CapsuleY { half_height, radius } => {
                ColliderBuilder::capsule_y(half_height.max(0.05), radius.max(0.05))
            }
        };
        builder = builder
            .friction(spawn.friction)
            .restitution(spawn.restitution)
            .user_data(spawn.entity.to_u64() as u128);
        if matches!(spawn.kind, BodyKind::Dynamic | BodyKind::DynamicCharacter) && spawn.mass > 0.0 {
            builder = builder.mass(spawn.mass);
        }
        builder.build()
    }
}

impl PhysicsBackend for RapierBackend {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer) {
        // 1. Remove deactivated entities (e.g. chunk left near active ring)
        for &entity in &inputs.remove_bodies {
            if let Some(rec) = self.entity_map.remove(&entity) {
                self.collider_to_entity.remove(&rec.col);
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

        // 2. Spawn newly activated near-chunk physics proxies
        for spawn in &inputs.spawn_bodies {
            if self.entity_map.contains_key(&spawn.entity) {
                continue;
            }
            let pos = vector![
                spawn.position.x as f32,
                spawn.position.y as f32,
                spawn.position.z as f32
            ];
            let rot = nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
                spawn.rotation.w,
                spawn.rotation.x,
                spawn.rotation.y,
                spawn.rotation.z,
            ));
            let iso = Isometry::from_parts(Translation::from(pos), rot);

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
                    .ccd_enabled(true),
                BodyKind::DynamicCharacter => RigidBodyBuilder::dynamic()
                    .lock_rotations()
                    .linvel(vector![
                        spawn.linear_velocity.x,
                        spawn.linear_velocity.y,
                        spawn.linear_velocity.z
                    ])
                    .linear_damping(0.35)
                    .ccd_enabled(true),
            };
            rb_builder = rb_builder
                .position(iso)
                .user_data(spawn.entity.to_u64() as u128);
            let rb = self.bodies.insert(rb_builder.build());
            let col = self
                .colliders
                .insert_with_parent(Self::build_collider(spawn), rb, &mut self.bodies);

            self.collider_to_entity.insert(col, spawn.entity);
            self.entity_map.insert(
                spawn.entity,
                BodyRecord {
                    rb,
                    col,
                    kind: spawn.kind,
                    is_spring_pad: spawn.is_spring_pad,
                    spring_impulse: spawn.spring_impulse,
                },
            );
        }

        // 3. Apply kinematic targets (Mover characters & rotating Citadel turntables)
        for &(entity, pos, rot) in &inputs.kinematic_targets {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                let iso = Isometry::from_parts(
                    Translation::new(pos.x as f32, pos.y as f32, pos.z as f32),
                    nalgebra::UnitQuaternion::from_quaternion(nalgebra::Quaternion::new(
                        rot.w, rot.x, rot.y, rot.z,
                    )),
                );
                body.set_next_kinematic_position(iso);
            }
        }

        // 4. Apply gameplay / spring impulses
        for &(entity, imp) in &inputs.impulses {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                body.apply_impulse(vector![imp.x, imp.y, imp.z], true);
            }
        }

        // 5. Apply proportional horizontal steering velocity onto DynamicCharacter bodies
        //    (preserves vertical gravity, spring-catapult bounces & heavy bowling-ball knockbacks!)
        for &(entity, desired_xz) in &inputs.character_drives {
            if let Some(rec) = self.entity_map.get(&entity)
                && rec.kind == BodyKind::DynamicCharacter
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                let v = *body.linvel();
                let blend = if v.y.abs() < 1.8 { 0.14 } else { 0.03 };
                let nx = v.x + (desired_xz.x - v.x) * blend;
                let nz = v.z + (desired_xz.z - v.z) * blend;
                body.set_linvel(vector![nx, v.y, nz], true);
            }
        }

        // 6. Hard-reset teleports (respawn dynamic characters/bodies that got blasted off floating ledges)
        for &(entity, pos) in &inputs.teleports {
            if let Some(rec) = self.entity_map.get(&entity)
                && let Some(body) = self.bodies.get_mut(rec.rb)
            {
                body.set_translation(vector![pos.x as f32, pos.y as f32, pos.z as f32], true);
                body.set_linvel(vector![0.0, 0.0, 0.0], true);
            }
        }
    }

    fn step(&mut self, fixed_dt: f32) {
        let t0 = Instant::now();
        self.integration_parameters.dt = fixed_dt;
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
        self.query_pipeline.update(&self.colliders);

        // Harvest active contacts & trigger spring-pad trampoline bounces
        self.last_contacts.clear();
        let mut spring_kicks: Vec<(RigidBodyHandle, f32)> = Vec::new();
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
            let mut max_imp = 0.0f32;
            let mut best_n = Vec3::Y;
            let mut best_pt = DVec3::ZERO;
            for m in &pair.manifolds {
                best_n = Vec3::new(m.data.normal.x, m.data.normal.y, m.data.normal.z);
                for pt in &m.points {
                    if pt.data.impulse > max_imp {
                        max_imp = pt.data.impulse;
                        best_pt = DVec3::new(
                            pt.local_p1.x as f64,
                            pt.local_p1.y as f64,
                            pt.local_p1.z as f64,
                        );
                    }
                }
            }
            if let (Some(ra), Some(rb)) = (self.entity_map.get(&ea), self.entity_map.get(&eb)) {
                let a_dyn = matches!(ra.kind, BodyKind::Dynamic | BodyKind::DynamicCharacter);
                let b_dyn = matches!(rb.kind, BodyKind::Dynamic | BodyKind::DynamicCharacter);
                if ra.is_spring_pad && b_dyn {
                    spring_kicks.push((rb.rb, ra.spring_impulse));
                } else if rb.is_spring_pad && a_dyn {
                    spring_kicks.push((ra.rb, rb.spring_impulse));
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
        for (rb_handle, impulse_y) in spring_kicks {
            if let Some(body) = self.bodies.get_mut(rb_handle) {
                let v = body.linvel();
                if v.y < impulse_y * 0.6 {
                    body.set_linvel(vector![v.x, impulse_y, v.z], true);
                }
            }
        }

        self.last_step_ms = t0.elapsed().as_secs_f32() * 1000.0;
    }

    fn write_outputs(&self, outputs: &mut PhysicsOutputBuffer) {
        outputs.clear();
        outputs.active_body_count = self.entity_map.len() as u32;
        outputs.step_ms = self.last_step_ms;
        for (&entity, rec) in &self.entity_map {
            if !matches!(rec.kind, BodyKind::Dynamic | BodyKind::DynamicCharacter) {
                continue;
            }
            if let Some(body) = self.bodies.get(rec.rb) {
                let iso = body.position();
                let t = iso.translation.vector;
                let r = iso.rotation.quaternion();
                let lv = body.linvel();
                outputs.dynamic_transforms.push((
                    entity,
                    DVec3::new(t.x as f64, t.y as f64, t.z as f64),
                    Quat::from_xyzw(r.i, r.j, r.k, r.w).normalize(),
                    Vec3::new(lv.x, lv.y, lv.z),
                ));
            }
        }
        outputs.contacts.extend_from_slice(&self.last_contacts);
    }

    fn scene_query(&self) -> &dyn PhysicsSceneQuery {
        self
    }
}

impl PhysicsSceneQuery for RapierBackend {
    fn raycast_down(&self, origin: DVec3, max_dist: f32, ignore: Option<EntityId>) -> Option<SweepHit> {
        let ray = Ray::new(
            point![origin.x as f32, origin.y as f32, origin.z as f32],
            vector![0.0, -1.0, 0.0],
        );
        let ignore_col = ignore.and_then(|e| self.entity_map.get(&e).map(|r| r.col));
        let mut filter = QueryFilter::default();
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
            point: DVec3::new(pt.x as f64, pt.y as f64, pt.z as f64),
            hit_entity: self.collider_to_entity.get(&handle).copied(),
        })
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
        if len < 1e-6 {
            return None;
        }
        let dir = delta / len;
        let shape = Capsule::new_y(half_height.max(0.05), radius.max(0.05));
        let pos = Isometry::translation(origin.x as f32, origin.y as f32, origin.z as f32);
        let vel = vector![dir.x, dir.y, dir.z];
        let ignore_col = ignore.and_then(|e| self.entity_map.get(&e).map(|r| r.col));
        let mut filter = QueryFilter::default();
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
            &shape,
            opts,
            filter,
        )?;
        Some(SweepHit {
            toi: hit.time_of_impact / len,
            normal: Vec3::new(hit.normal1.x, hit.normal1.y, hit.normal1.z),
            point: DVec3::new(
                hit.witness1.x as f64,
                hit.witness1.y as f64,
                hit.witness1.z as f64,
            ),
            hit_entity: self.collider_to_entity.get(&handle).copied(),
        })
    }
}
