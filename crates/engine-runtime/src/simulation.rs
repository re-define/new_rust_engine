//! Reconcile the desired ECS state once before sending the physics packet.
//! Scene-authored bodies and streamed asset proxies share the same exit path.
use crate::{NpcAgent, runtime::RotationMotor};
use engine_assets::{AssetRegistry, PhysicsProxyAsset};
use engine_core::{AssetHandle, EntityId, EntityTags};
use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer};
use engine_world::{Commands, SystemContext, World};
use glam::{DVec3, Quat, Vec3};
use std::collections::HashSet;

struct BodyRecipe {
    body: PhysicsBodySpawn,
    offset: DVec3,
    relative_rotation: Quat,
    first_submission: bool,
}
struct Trigger(Vec3);
struct SuspendedVelocity(Vec3, Vec3);

#[derive(Default)]
pub(crate) struct BodyBindings {
    live: HashSet<EntityId>,
    links: std::collections::HashMap<EntityId, engine_physics::JointLink>,
    dirty: Vec<EntityId>,
    seen: HashSet<EntityId>,
    waiting: HashSet<EntityId>,
    revision: u64,
    // The current input becomes queryable only on the next physics reply.
    pending_cells: HashSet<glam::IVec3>,
}
impl BodyBindings {
    pub fn register(&mut self, world: &mut World, body: PhysicsBodySpawn) {
        let id = body.entity;
        let Some(row) = world.get_row(id) else { return };
        let offset = body.position - world.world_position(id).unwrap();
        let relative_rotation = row.transform.rot().inverse() * body.rotation;
        world.insert_component(
            id,
            BodyRecipe {
                body,
                offset,
                relative_rotation,
                first_submission: true,
            },
        );
        world.set_tags(
            id,
            row.tags | EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE,
        );
        self.dirty.push(id);
    }

    pub fn trigger(&mut self, world: &mut World, id: EntityId, impulse: Vec3) {
        if world.insert_component(id, Trigger(impulse)) {
            self.dirty.push(id);
        }
    }

    pub fn query_ready(&self, world: &World, feet: DVec3, support: Option<glam::IVec3>) -> bool {
        let cell = world.chunk_coord_for_pos(feet);
        self.cell_ready(world, cell)
            && support.is_none_or(|c| c == cell || self.cell_ready(world, c))
    }
    fn cell_ready(&self, world: &World, cell: glam::IVec3) -> bool {
        !self.pending_cells.contains(&cell)
            && (!world.blueprints().contains_key(&cell)
                || world
                    .chunk(cell)
                    .is_some_and(|c| c.residency == engine_world::ChunkResidency::ActiveSim))
    }
    pub fn sync(
        &mut self,
        world: &mut World,
        assets: &AssetRegistry,
        previous: &PhysicsOutputBuffer,
        input: &mut PhysicsInputBuffer,
    ) {
        self.pending_cells.clear();
        let (entered, exited) = world.take_streaming_physics_events();
        // A suspended entity survives in the world. Preserve its linear and
        // angular velocities without allocating per-frame storage for all dynamic bodies.
        if !exited.is_empty() {
            for (i, &(id, _, _, velocity)) in previous.dynamic_transforms.iter().enumerate() {
                if self.live.contains(&id)
                    && world
                        .get_row(id)
                        .is_some_and(|row| !row.tags.contains(EntityTags::PHYSICS_ACTIVE))
                {
                    world.insert_component(
                        id,
                        SuspendedVelocity(
                            velocity,
                            previous
                                .angular_velocities
                                .get(i)
                                .copied()
                                .unwrap_or_default(),
                        ),
                    );
                }
            }
        }
        self.dirty.extend(entered);
        self.dirty.extend(exited);
        let revision = assets.revision();
        if self.revision != revision {
            self.revision = revision;
            let start = self.dirty.len();
            self.dirty.extend(self.waiting.drain());
            self.dirty[start..].sort_unstable_by_key(|id| id.to_u64());
        }
        // A cell can enter and leave before the solver gets another step.
        // Resolve only the final state and preserve the full handle generation.
        // Preserve scene registration order. Reordering collider insertion
        // changes solver contact ordering even when the entity set is identical.
        self.seen.clear();
        for id in self.dirty.drain(..) {
            if !self.seen.insert(id) {
                continue;
            }
            let first = world
                .component_mut::<BodyRecipe>(id)
                .is_some_and(|recipe| std::mem::take(&mut recipe.first_submission));
            let Some(row) = world
                .get_row(id)
                .filter(|row| row.tags.contains(EntityTags::PHYSICS_ACTIVE))
            else {
                self.waiting.remove(&id);
                if self.live.remove(&id) {
                    input.remove_bodies.push(id);
                }
                continue;
            };
            let trigger = world.component::<Trigger>(id);
            if self.live.contains(&id) {
                if let Some(t) = trigger {
                    input.trigger_zones.push((id, t.0));
                }
                continue;
            }
            let position = world.world_position(id).unwrap();
            let mut body = if let Some(recipe) = world.component::<BodyRecipe>(id) {
                let mut body = recipe.body.clone();
                // Use the exact initial pose, especially for kinematic motors.
                // Their target for this same tick is submitted separately.
                if !first {
                    body.position = position + recipe.offset;
                    body.rotation = row.transform.rot() * recipe.relative_rotation;
                }
                body
            } else {
                let Some(&engine_world::PhysicsProxyComponent(proxy_id)) = world.component(id)
                else {
                    continue;
                };
                let Some(proxy) = assets.get(AssetHandle::<PhysicsProxyAsset>::new(proxy_id))
                else {
                    self.waiting.insert(id);
                    continue;
                };
                let kind = if row.tags.contains(EntityTags::DYNAMIC_BODY) {
                    BodyKind::Dynamic
                } else if row.tags.contains(EntityTags::KINEMATIC) {
                    BodyKind::Kinematic
                } else {
                    BodyKind::Static
                };
                PhysicsBodySpawn {
                    entity: id,
                    kind,
                    position,
                    rotation: row.transform.rot(),
                    shape: proxy.shape.clone(),
                    mass: proxy.mass,
                    friction: proxy.friction,
                    restitution: proxy.restitution,
                    linear_velocity: Vec3::ZERO,
                    angular_velocity: Vec3::ZERO,
                }
            };
            if let Some(t) = trigger {
                input.trigger_zones.push((id, t.0));
            }
            if let Some(velocity) = world.remove_component::<SuspendedVelocity>(id) {
                body.linear_velocity = velocity.0;
                body.angular_velocity = velocity.1;
            }
            self.waiting.remove(&id);
            if body.kind == BodyKind::Static {
                self.pending_cells
                    .insert(world.chunk_coord_for_pos(position));
            }
            const BONE: u32 = 1 << 31;
            const CAPSULE: u32 = 1 << 30;
            if let Some(bone) = world.component::<crate::BoneCollider>(id) {
                input.bone_owners.push((id, bone.owner));
                input.collision_filters.push((id, BONE, !CAPSULE));
            } else if row.tags.contains(EntityTags::MOVER_ENABLED) {
                input.collision_filters.push((id, CAPSULE, !BONE));
            }
            self.live.insert(id);
            input.spawn_bodies.push(body);
        }
        self.links.retain(|child, link| {
            let keep = self.live.contains(child)
                && self.live.contains(&link.parent)
                && world.component::<engine_physics::JointLink>(*child) == Some(link);
            if !keep {
                input.remove_joints.push(*child);
            }
            keep
        });
        for (child, link) in world.query::<engine_physics::JointLink>() {
            if child != link.parent
                && self.live.contains(&child)
                && self.live.contains(&link.parent)
                && self.links.insert(child, *link).is_none()
            {
                input.joints.push((child, *link));
            }
        }
        for id in &self.waiting {
            if let Some(pos) = world.world_position(*id) {
                self.pending_cells.insert(world.chunk_coord_for_pos(pos));
            }
        }
    }
}

impl RotationMotor {
    /// Feed both consumers from the simulated angle. Reading back the visual
    /// transform introduces extra quaternion normalization into the solver.
    pub(crate) fn rotation(&self) -> Quat {
        let axis = if self.axis.length_squared() > 1e-4 {
            self.axis.normalize()
        } else {
            Vec3::Y
        };
        self.base_rot * Quat::from_axis_angle(axis, self.angle)
    }
}

pub(crate) fn advance_motors(
    id: EntityId,
    motor: &mut RotationMotor,
    ctx: SystemContext,
    cmd: &mut Commands,
) {
    motor.angle += motor.omega * ctx.dt;
    cmd.transform(id, motor.center, motor.rotation(), None);
}

/// A dormant actor may initialize its display palette without enabling
/// a controller or registering a transient physics body.
#[derive(Clone, Copy, Debug)]
pub struct AgentPolicy {
    pub enabled: bool,
    /// Optional upper bound for non-critical display poses. Zero uses screen size only.
    pub max_pose_hz: f32,
}
impl Default for AgentPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_pose_hz: 0.,
        }
    }
}
impl AgentPolicy {
    pub(crate) fn interval(self, base: f32, critical: bool) -> f32 {
        if critical {
            0.
        } else if self.max_pose_hz.is_finite() && self.max_pose_hz > 0. {
            base.max(1. / self.max_pose_hz.clamp(1., 240.))
        } else {
            base
        }
    }
}

/// Index into the runtime controller pool, valid after lifecycle reconciliation.
pub struct AgentActivity {
    pub(crate) slot: usize,
    pub active: bool,
    pub resumed: bool,
    // A bridge can support actors across multiple cells. Retain the owner
    // when the collider becomes dormant or its handle is retired.
    pub support: Option<glam::IVec3>,
    ground: Option<EntityId>,
}
pub(crate) fn bind_agent(world: &mut World, id: EntityId, slot: usize) -> bool {
    if world.component::<AgentActivity>(id).is_some() {
        return false;
    }
    world.insert_component(
        id,
        AgentActivity {
            slot,
            active: false,
            resumed: false,
            support: None,
            ground: None,
        },
    )
}
/// Owned attachments are retired with the owner's generation. Ordinary scene graph
/// children remain independent and may be reparented.
pub struct AgentPart(pub EntityId);
mod agents;
pub use agents::AgentCounts;
pub(crate) use agents::{AgentSets, selected_mut};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
    use engine_assets::ColliderShape;
    use engine_core::AssetId;
    use engine_mover::MoverComponent;
    use engine_physics::{PhysicsBackend, PhysicsOutputBuffer, RapierBackend};
    use engine_uaf::UafInstance;
    use engine_world::EntitySpawnDesc;

    struct Idle;
    impl AgentBehavior for Idle {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            unreachable!()
        }
    }

    #[test]
    fn sparse_agents_handle_policy_multiple_origins_and_recycling() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 4)?;
        let mut sets = AgentSets::default();
        let mut agents = Vec::new();
        for n in 0..2048 {
            let feet = DVec3::X * (1000. * n as f64);
            let id = w.spawn(EntitySpawnDesc {
                world_position: feet,
                tags: EntityTags::PERSISTENT,
                ..Default::default()
            })?;
            bind_agent(&mut w, id, n);
            let mut uaf = UafInstance::new(id, 1, 0., false);
            uaf.palette.push(glam::Mat4::IDENTITY);
            agents.push(NpcAgent {
                entity: id,
                mover: MoverComponent::new(id, feet, Quat::IDENTITY),
                uaf,
                mesh_root_rot: Quat::IDENTITY,
                behavior: Box::new(Idle),
                warp_targets: vec![],
            });
        }
        let id = agents[0].entity;
        let other = agents[2047].entity;
        let child = w.spawn(Default::default())?;
        w.insert_component(child, AgentPart(id));
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(sets.work, [0]);
        assert_eq!(sets.counts.checked, 1);
        w.set_simulation_origins(&[agents[2047].mover.state.position])?;
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(sets.work, [0, 2047]);
        w.insert_component(
            other,
            AgentPolicy {
                enabled: false,
                ..Default::default()
            },
        );
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(sets.work, [0]);
        w.remove_component::<AgentPolicy>(other);
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(sets.work, [0, 2047]);
        let mid = (w.config().active_radius_m + w.config().prefetch_radius_m) * 0.5;
        sets.refresh(&mut w, &mut agents, DVec3::X * mid as f64);
        assert_eq!(sets.counts.background, 1);
        sets.tick_background(&mut agents, 0.25, 0.25);
        assert_eq!(sets.counts.background_ticks, 1);
        w.despawn(id);
        let replacement = w.spawn(Default::default())?;
        assert_eq!(id.index, replacement.index);
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert!(!w.is_alive(child));
        assert!(w.is_alive(replacement));
        assert_eq!(sets.work, [2046]);
        assert_eq!(w.component::<AgentActivity>(other).unwrap().slot, 2046);
        Ok(())
    }

    #[test]
    fn npc_sleep_and_resume_unify_pose_body_and_trigger_lifetime() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let id = w.spawn(EntitySpawnDesc {
            tags: EntityTags::HAS_SKELETON | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
            ..Default::default()
        })?;
        let mut agents = vec![NpcAgent {
            entity: id,
            mover: MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY),
            uaf: UafInstance::new(id, 1, 0., false),
            mesh_root_rot: Quat::IDENTITY,
            behavior: Box::new(Idle),
            warp_targets: vec![],
        }];
        let mut bindings = BodyBindings::default();
        let assets = AssetRegistry::new();
        bindings.register(
            &mut w,
            PhysicsBodySpawn {
                entity: id,
                kind: BodyKind::Kinematic,
                position: DVec3::Y,
                rotation: Quat::IDENTITY,
                shape: ColliderShape::Sphere { radius: 0.5 },
                mass: 1.,
                friction: 0.5,
                restitution: 0.,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            },
        );
        bindings.trigger(&mut w, id, Vec3::Y);
        let mut backend = RapierBackend::new();
        let mut previous = PhysicsOutputBuffer::default();
        let mut submit = |world: &mut World, expected| {
            let mut input = PhysicsInputBuffer::default();
            bindings.sync(world, &assets, &previous, &mut input);
            backend.advance(&input, 1. / 60., 0);
            backend.write_outputs(&mut previous);
            assert_eq!(previous.active_body_count, expected);
            input
        };
        let flags = EntityTags::UAF_ACTIVE | EntityTags::PHYSICS_ACTIVE;

        let mut sets = AgentSets::default();
        // A cold, distant actor must not enter the solver for one frame.
        sets.refresh(&mut w, &mut agents, DVec3::Z * 500.);
        assert!(!w.component::<AgentActivity>(id).unwrap().active);
        assert!(submit(&mut w, 0).spawn_bodies.is_empty());
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(submit(&mut w, 1).spawn_bodies.len(), 1);
        assert!(w.get_row(id).unwrap().tags.contains(flags));
        agents[0].uaf.palette.push(glam::Mat4::IDENTITY);
        let feet = DVec3::X * 400.;
        let pos = feet + DVec3::Y;
        agents[0].mover.state.position = feet;
        agents[0].mover.state.velocity = Vec3::X;
        w.set_world_transform(id, feet, Quat::IDENTITY, None);
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert!(!w.get_row(id).unwrap().tags.intersects(flags));
        assert_eq!(submit(&mut w, 0).remove_bodies, vec![id]);
        assert_eq!(w.world_position(id), Some(feet));
        w.set_simulation_origins(&[feet])?;
        w.insert_component(
            id,
            AgentPolicy {
                enabled: false,
                max_pose_hz: 10.,
            },
        );
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert!(!w.component::<AgentActivity>(id).unwrap().active);
        let policy = w.component_mut::<AgentPolicy>(id).unwrap();
        assert_eq!(policy.interval(0., false), 0.1);
        assert_eq!(policy.interval(0.1, true), 0.);
        policy.enabled = true;
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert!(w.component::<AgentActivity>(id).unwrap().resumed);
        let resumed = submit(&mut w, 1);
        assert_eq!(resumed.spawn_bodies[0].position, pos);
        assert_eq!(agents[0].mover.state.velocity, Vec3::X);
        assert_eq!(resumed.trigger_zones, vec![(id, Vec3::Y)]);
        sets.refresh(&mut w, &mut agents, feet);
        assert!(!w.component::<AgentActivity>(id).unwrap().resumed);
        assert!(submit(&mut w, 1).spawn_bodies.is_empty());
        w.despawn(id);
        sets.refresh(&mut w, &mut agents, feet);
        assert!(agents.is_empty());
        assert_eq!(submit(&mut w, 0).remove_bodies, vec![id]);
        Ok(())
    }

    #[test]
    fn delayed_proxy_and_cancelled_spawns_respect_generation() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let mut bindings = BodyBindings::default();
        let assets = AssetRegistry::new();
        let asset = AssetId::from_path("crate.proxy");
        let row = || EntitySpawnDesc {
            tags: EntityTags::PHYSICS_ACTIVE | EntityTags::PHYSICS_CAPABLE,
            physics_proxy: asset,
            ..Default::default()
        };
        let old = w.spawn(row())?;
        bindings.trigger(&mut w, old, Vec3::Y);
        let mut input = PhysicsInputBuffer::default();
        bindings.sync(&mut w, &assets, &PhysicsOutputBuffer::default(), &mut input);
        assert!(input.trigger_zones.is_empty() && input.spawn_bodies.is_empty());
        assert!(bindings.waiting.contains(&old));
        assert!(!bindings.query_ready(&w, DVec3::ZERO, None));
        assert!(bindings.query_ready(&w, DVec3::X * 500., None));
        w.despawn(old);
        let cancelled = w.spawn(row())?;
        w.set_entity_sim_active(cancelled, false);
        let live = w.spawn(row())?;
        bindings.sync(&mut w, &assets, &PhysicsOutputBuffer::default(), &mut input);
        assert_eq!(bindings.waiting, HashSet::from([live]));
        assets.insert_with_id(
            asset,
            PhysicsProxyAsset {
                name: "crate".into(),
                shape: ColliderShape::Sphere { radius: 1. },
                mass: 1.,
                friction: 0.5,
                restitution: 0.,
            },
        );
        bindings.sync(&mut w, &assets, &PhysicsOutputBuffer::default(), &mut input);
        assert_eq!(input.spawn_bodies.len(), 1);
        assert_eq!(input.spawn_bodies[0].entity, live);
        assert!(input.remove_bodies.is_empty() && bindings.waiting.is_empty());
        assert!(!bindings.query_ready(&w, DVec3::ZERO, None));
        let mut backend = RapierBackend::new();
        backend.advance(&input, 1. / 60., 0);
        let mut reply = PhysicsOutputBuffer::default();
        backend.write_outputs(&mut reply);
        bindings.sync(&mut w, &assets, &reply, &mut PhysicsInputBuffer::default());
        assert!(bindings.query_ready(&w, DVec3::ZERO, None));
        assert!(
            reply
                .query_snapshot
                .unwrap()
                .raycast_down(DVec3::Y * 2., 3., None)
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn streamed_actors_wait_for_their_source_and_pause_on_eviction() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let p = DVec3::new(2., 0., 1.);
        let bindings = BodyBindings::default();
        assert!(bindings.query_ready(&w, p, None));
        w.register_chunk_blueprint(engine_world::ChunkBlueprint {
            coord: w.chunk_coord_for_pos(p),
            ..Default::default()
        });
        assert!(!bindings.query_ready(&w, p, None));
        w.update_streaming(p)?;
        assert!(bindings.query_ready(&w, p, None));
        let owner = w.chunk_coord_for_pos(p);
        let across = p + DVec3::X * f64::from(w.config().chunk_size_m);
        assert!(bindings.query_ready(&w, across, Some(owner)));
        w.update_streaming(p + DVec3::X * 4000.)?;
        assert!(bindings.query_ready(&w, across, None));
        assert!(!bindings.query_ready(&w, across, Some(owner)));
        assert!(!bindings.query_ready(&w, p, None));
        Ok(())
    }
}
