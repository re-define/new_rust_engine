//! Activity, controller registration and simulation lifetimes.
use crate::{NpcAgent, runtime::RotationMotor};
use engine_core::EntityId;
use engine_world::{Commands, SystemActivity, SystemContext, World};
use glam::{DVec3, Quat, Vec3};
mod bodies;
pub(crate) use bodies::BodyBindings;

impl RotationMotor {
    fn rotation_at(&self, angle: f32) -> Quat {
        let axis = if self.axis.length_squared() > 1e-4 {
            self.axis.normalize()
        } else {
            Vec3::Y
        };
        self.base_rot * Quat::from_axis_angle(axis, angle)
    }

    /// Feed both consumers from the simulated angle. Reading back the visual
    /// transform introduces extra quaternion normalization into the solver.
    pub(crate) fn rotation(&self) -> Quat {
        self.rotation_at(self.angle)
    }

    /// Interpolated display rotation at fixed-step remainder `alpha` (`0..=1`).
    pub(crate) fn display_rotation(&self, alpha: f32) -> Quat {
        let prev = self.prev_angle.unwrap_or(self.angle);
        let interp = prev + (self.angle - prev) * alpha.clamp(0., 1.);
        self.rotation_at(interp)
    }
}

pub(crate) fn advance_motors(
    id: EntityId,
    motor: &mut RotationMotor,
    ctx: SystemContext,
    cmd: &mut Commands,
) {
    motor.prev_angle = Some(motor.angle);
    motor.angle += motor.omega * ctx.dt();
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

/// Slot in the dense handle list, valid after lifecycle reconciliation.
pub struct AgentActivity {
    pub(crate) slot: usize,
    pub systems: SystemActivity,
    pub resumed: bool,
    pub pose_resumed: bool,
    // A bridge can support actors across multiple cells. Retain the owner
    // when the collider becomes dormant or its handle is retired.
    pub support: Option<glam::IVec3>,
    ground: Option<EntityId>,
}
impl NpcAgent {
    /// Install during a spawn or a streaming commit. AgentActivity indexes
    /// newly installed components before movement and physics are submitted.
    pub fn install(self, world: &mut World) -> bool {
        self.install_at(world, usize::MAX)
    }
    /// Defer installation from a read system. A cancelled cell or a second
    /// request for the same live actor cannot bind a replacement generation.
    pub fn enqueue(self, commands: &mut Commands) {
        commands.edit_entity(self.entity, move |world, _| {
            self.install(world);
        });
    }
    fn install_at(self, world: &mut World, slot: usize) -> bool {
        use engine_core::EntityTags;
        let id = self.entity;
        let Some(row) = world.get_row(id) else {
            return false;
        };
        if world.component::<AgentActivity>(id).is_some()
            || self.mover.entity != id
            || self.uaf.entity != id
        {
            return false;
        }
        let Some(recipe) = bodies::BodyRecipe::new(
            world,
            engine_physics::PhysicsBodySpawn {
                entity: id,
                kind: engine_physics::BodyKind::Kinematic,
                position: self.mover.state.position + self.mover.body_offset(),
                rotation: self.mover.state.orientation,
                shape: engine_assets::ColliderShape::CapsuleY {
                    half_height: self.mover.capsule_half_height,
                    radius: self.mover.capsule_radius,
                }
                .into(),
                mass: 0.,
                friction: 0.3,
                restitution: 0.,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            },
        ) else {
            return false;
        };
        let controller = crate::AgentController {
            behavior: self.behavior,
            mesh_root_rot: self.mesh_root_rot,
            warp_targets: self.warp_targets,
        };
        let activity = AgentActivity {
            slot,
            systems: SystemActivity::NONE,
            resumed: false,
            pose_resumed: false,
            support: None,
            ground: None,
        };
        let policy = world
            .component::<AgentPolicy>(id)
            .copied()
            .unwrap_or_default();
        if !world.insert_bundle(
            id,
            (activity, self.mover, self.uaf, controller, policy, recipe),
        ) {
            return false;
        }
        let mut tags = row.tags
            | EntityTags::KINEMATIC
            | EntityTags::MOVABLE
            | EntityTags::MOVER_ENABLED
            | EntityTags::PHYSICS_CAPABLE;
        // Activation is the job of AgentActivity. A late command or an actor
        // outside the simulation radius must not enter the solver for one tick.
        tags.remove(EntityTags::DYNAMIC_BODY | EntityTags::PHYSICS_ACTIVE);
        world.set_tags(id, tags);
        true
    }
}
pub(crate) fn bind_agent(world: &mut World, npc: NpcAgent, roster: &mut Vec<EntityId>) -> bool {
    let id = npc.entity;
    if !npc.install_at(world, roster.len()) {
        return false;
    }
    roster.push(id);
    true
}
/// Owned attachments are retired with the owner's generation. Ordinary scene graph
/// children remain independent and may be reparented.
pub struct AgentPart(pub EntityId);
mod agents;
pub use agents::AgentCounts;
pub(crate) use agents::AgentSets;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
    use engine_assets::{AssetRegistry, ColliderShape, PhysicsProxyAsset};
    use engine_core::AssetId;
    use engine_core::EntityTags;
    use engine_mover::MoverComponent;
    use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer};
    use engine_physics::{PhysicsBackend, PhysicsOutputBuffer, RapierBackend};
    use engine_uaf::UafInstance;
    use engine_world::EntitySpawnDesc;
    use engine_world::PhysicsProxyComponent;
    use std::collections::HashSet;

    struct Idle;
    impl AgentBehavior for Idle {
        fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
            unreachable!()
        }
    }

    fn split_ranges() -> engine_world::StreamingConfig {
        use engine_world::{ActivationBand, SimulationRanges};
        let band = |r: f32| ActivationBand {
            enter_m: r,
            exit_m: r + 2.,
        };
        engine_world::StreamingConfig {
            simulation: Some(SimulationRanges {
                physics: band(7.),
                ai: band(10.),
                mover: band(20.),
                animation: band(30.),
                background_ai_m: 40.,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn agent_domains_wake_independently_including_outside_the_physics_ring() -> anyhow::Result<()> {
        let mut w = World::new(split_ranges(), 2)?;
        let mut sets = AgentSets::default();
        let mut roster = Vec::new();
        let id = w.spawn(EntitySpawnDesc {
            tags: EntityTags::HAS_SKELETON | EntityTags::PERSISTENT,
            ..Default::default()
        })?;
        let mut uaf = UafInstance::new(id, 1, 0., false);
        uaf.palette.push(glam::Mat4::IDENTITY);
        assert!(bind_agent(
            &mut w,
            NpcAgent {
                entity: id,
                mover: MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY),
                uaf,
                mesh_root_rot: Quat::IDENTITY,
                behavior: Box::new(Idle),
                warp_targets: vec![]
            },
            &mut roster
        ));
        for (x, active) in [
            (90., [0, 0, 0, 0]),
            (28., [0, 1, 0, 0]),
            (18., [0, 1, 1, 0]),
            (9., [0, 1, 1, 1]),
            (6., [1, 1, 1, 1]),
            (8., [1, 1, 1, 1]),
            (12., [0, 1, 1, 1]),
            (34., [0, 0, 0, 0]),
        ] {
            sets.refresh(&mut w, &mut roster, DVec3::X * x);
            let a = sets.counts;
            assert_eq!([a.physics, a.animation, a.mover, a.ai], active);
            let tags = w.get_row(id).unwrap().tags;
            assert_eq!(tags.contains(EntityTags::PHYSICS_ACTIVE), active[0] != 0);
            assert_eq!(tags.contains(EntityTags::UAF_ACTIVE), active[1] != 0);
        }
        assert_eq!(sets.counts.background, 1);
        Ok(())
    }

    #[test]
    fn independent_rigid_body_resumes_with_both_velocities() -> anyhow::Result<()> {
        let mut w = World::new(split_ranges(), 2)?;
        let mut bindings = BodyBindings::default();
        let assets = AssetRegistry::new();
        let id = w.spawn(EntitySpawnDesc {
            tags: EntityTags::DYNAMIC_BODY | EntityTags::MOVABLE,
            ..Default::default()
        })?;
        bindings.register(
            &mut w,
            PhysicsBodySpawn {
                entity: id,
                kind: BodyKind::Dynamic,
                position: DVec3::ZERO,
                rotation: Quat::IDENTITY,
                shape: ColliderShape::Sphere { radius: 0.5 }.into(),
                mass: 2.,
                friction: 0.5,
                restitution: 0.,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            },
        );
        let mut step = |x, prev: &PhysicsOutputBuffer| {
            let mut packet = PhysicsInputBuffer::default();
            bindings.refresh_activity(&mut w, DVec3::X * x);
            bindings.sync(&mut w, &assets, prev, &mut packet);
            packet
        };
        let mut prev = PhysicsOutputBuffer::default();
        assert_eq!(step(0., &prev).spawn_bodies.len(), 1);
        prev.dynamic_transforms
            .push((id, DVec3::ZERO, Quat::IDENTITY, Vec3::Z * 2.));
        prev.angular_velocities.push(Vec3::X);
        assert_eq!(step(15., &prev).remove_bodies, [id]);
        let resumed = step(0., &Default::default());
        assert_eq!(resumed.spawn_bodies[0].linear_velocity, Vec3::Z * 2.);
        assert_eq!(resumed.spawn_bodies[0].angular_velocity, Vec3::X);
        Ok(())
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
            let mut uaf = UafInstance::new(id, 1, 0., false);
            uaf.palette.push(glam::Mat4::IDENTITY);
            assert!(bind_agent(
                &mut w,
                NpcAgent {
                    entity: id,
                    mover: MoverComponent::new(id, feet, Quat::IDENTITY),
                    uaf,
                    mesh_root_rot: Quat::IDENTITY,
                    behavior: Box::new(Idle),
                    warp_targets: vec![],
                },
                &mut agents
            ));
        }
        let id = agents[0];
        let other = agents[2047];
        let child = w.spawn(Default::default())?;
        w.insert_component(child, AgentPart(id));
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(w.take_streaming_physics_events().0, [id]);
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(sets.work, [0]);
        assert_eq!(sets.counts.checked, 1);
        w.set_simulation_origins(&[w.component::<MoverComponent>(other).unwrap().state.position])?;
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
        sets.tick_background(&mut w, &agents, 0.25, 0.25);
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
    fn streamed_agent_joins_at_commit_and_leaves_with_its_generation() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 4)?;
        let mut sets = AgentSets::default();
        let mut ids = Vec::new();
        let mut bodies = BodyBindings::default();
        let assets = AssetRegistry::new();
        let mut submit = |w: &mut World| {
            let mut input = PhysicsInputBuffer::default();
            bodies.sync(w, &assets, &PhysicsOutputBuffer::default(), &mut input);
            input
        };
        let actor = |id| NpcAgent {
            entity: id,
            mover: MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY),
            uaf: UafInstance::new(id, 1, 0., false),
            mesh_root_rot: Quat::IDENTITY,
            behavior: Box::new(Idle),
            warp_targets: vec![],
        };
        w.register_chunk_blueprint(engine_world::ChunkBlueprint {
            detail_entities: vec![EntitySpawnDesc {
                tags: EntityTags::PHYSICS_CAPABLE | EntityTags::HAS_SKELETON,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut edits = Commands::default();
        sets.refresh(&mut w, &mut ids, DVec3::ZERO);
        let mut retired = None;
        for _ in 0..3 {
            w.update_streaming(DVec3::ZERO)?;
            let id = w.take_streaming_physics_events().0[0];
            assert_ne!(retired, Some(id));
            edits.apply(&mut w)?;
            assert!(w.component::<AgentActivity>(id).is_none());
            actor(id).enqueue(&mut edits);
            edits.apply(&mut w)?;
            assert!(!actor(id).install(&mut w));
            assert!(submit(&mut w).spawn_bodies.is_empty());
            sets.refresh(&mut w, &mut ids, DVec3::ZERO);
            assert_eq!(ids, [id]);
            assert_eq!(sets.work, [0]);
            let input = submit(&mut w);
            assert_eq!(input.spawn_bodies.len(), 1);
            assert_eq!(input.spawn_bodies[0].entity, id);
            assert!(input.spawn_bodies[0].shape.capsule_dimensions().is_some());
            assert_eq!(input.spawn_bodies[0].kind, BodyKind::Kinematic);
            // Rebinding before the old slot is compacted must still produce one job.
            w.remove_component::<AgentActivity>(id);
            assert!(bind_agent(&mut w, actor(id), &mut ids));
            sets.refresh(&mut w, &mut ids, DVec3::ZERO);
            assert_eq!(ids, [id]);
            assert_eq!(sets.work, [0]);
            let rebound = submit(&mut w);
            assert_eq!(rebound.remove_bodies, [id]);
            assert_eq!(rebound.spawn_bodies.len(), 1);
            actor(id).enqueue(&mut edits);
            w.update_streaming(DVec3::Z * 4000.)?;
            sets.refresh(&mut w, &mut ids, DVec3::ZERO);
            assert!(!w.is_alive(id));
            assert!(ids.is_empty());
            assert!(sets.work.is_empty());
            assert_eq!(submit(&mut w).remove_bodies, [id]);
            retired = Some(id);
        }
        Ok(())
    }

    #[test]
    fn npc_sleep_and_resume_unify_pose_body_and_trigger_lifetime() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let id = w.spawn(EntitySpawnDesc {
            tags: EntityTags::HAS_SKELETON | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
            ..Default::default()
        })?;
        let mut agents = Vec::new();
        assert!(bind_agent(
            &mut w,
            NpcAgent {
                entity: id,
                mover: MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY),
                uaf: UafInstance::new(id, 1, 0., false),
                mesh_root_rot: Quat::IDENTITY,
                behavior: Box::new(Idle),
                warp_targets: vec![],
            },
            &mut agents
        ));
        let mut bindings = BodyBindings::default();
        let assets = AssetRegistry::new();
        bindings.register(
            &mut w,
            PhysicsBodySpawn {
                entity: id,
                kind: BodyKind::Kinematic,
                position: DVec3::Y,
                rotation: Quat::IDENTITY,
                shape: ColliderShape::Sphere { radius: 0.5 }.into(),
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
        assert!(!w.component::<AgentActivity>(id).unwrap().systems.mover);
        assert!(submit(&mut w, 0).spawn_bodies.is_empty());
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert_eq!(submit(&mut w, 1).spawn_bodies.len(), 1);
        assert!(w.get_row(id).unwrap().tags.contains(flags));
        w.component_mut::<UafInstance>(id)
            .unwrap()
            .palette
            .push(glam::Mat4::IDENTITY);
        let feet = DVec3::X * 400.;
        let pos = feet + DVec3::Y;
        w.component_mut::<MoverComponent>(id)
            .unwrap()
            .state
            .position = feet;
        w.component_mut::<MoverComponent>(id)
            .unwrap()
            .state
            .velocity = Vec3::X;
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
        assert!(!w.component::<AgentActivity>(id).unwrap().systems.mover);
        let policy = w.component_mut::<AgentPolicy>(id).unwrap();
        assert_eq!(policy.interval(0., false), 0.1);
        assert_eq!(policy.interval(0.1, true), 0.);
        policy.enabled = true;
        sets.refresh(&mut w, &mut agents, DVec3::ZERO);
        assert!(w.component::<AgentActivity>(id).unwrap().resumed);
        let resumed = submit(&mut w, 1);
        assert_eq!(resumed.spawn_bodies[0].position, pos);
        assert_eq!(
            w.component_mut::<MoverComponent>(id)
                .unwrap()
                .state
                .velocity,
            Vec3::X
        );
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
    fn swapping_a_live_proxy_rebinds_its_joint_and_preserves_motion() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        let mut bindings = BodyBindings::default();
        let assets = AssetRegistry::new();
        let proxy = |mass| PhysicsProxyAsset {
            name: "ball".into(),
            shape: ColliderShape::Sphere { radius: 1. },
            mass,
            friction: 0.5,
            restitution: 0.,
        };
        let fixed = assets.insert_named("anchor", proxy(1.)).id;
        let ball = assets.insert_named("ball", proxy(2.)).id;
        let delayed = AssetId::from_path("delayed");
        let parent = w.spawn(EntitySpawnDesc {
            physics_proxy: fixed,
            ..Default::default()
        })?;
        let child = w.spawn(EntitySpawnDesc {
            tags: EntityTags::DYNAMIC_BODY,
            ..Default::default()
        })?;
        let link = engine_physics::JointLink {
            parent,
            parent_anchor: Vec3::ZERO,
            child_anchor: Vec3::Y,
            angular_limit: None,
        };
        w.insert_bundle(child, (PhysicsProxyComponent(ball), link));
        let mut step = |world: &mut World, prev: &PhysicsOutputBuffer| {
            let mut input = PhysicsInputBuffer::default();
            bindings.sync(world, &assets, prev, &mut input);
            input
        };
        let mut previous = PhysicsOutputBuffer::default();
        let initial = step(&mut w, &previous);
        assert_eq!(initial.spawn_bodies.len(), 2);
        assert_eq!(initial.joints, [(child, link)]);
        previous
            .dynamic_transforms
            .push((child, DVec3::Y, Quat::IDENTITY, Vec3::X));
        previous.angular_velocities.push(Vec3::Z);
        w.insert_component(child, PhysicsProxyComponent(ball));
        let unchanged = step(&mut w, &previous);
        assert!(unchanged.spawn_bodies.is_empty() && unchanged.remove_bodies.is_empty());
        assets.insert_with_id(ball, proxy(3.));
        let reloaded = step(&mut w, &previous);
        assert_eq!(reloaded.remove_joints, [child]);
        assert_eq!(reloaded.remove_bodies, [child]);
        assert_eq!(reloaded.spawn_bodies.len(), 1);
        assert_eq!(reloaded.spawn_bodies[0].mass, 3.);
        assert_eq!(reloaded.spawn_bodies[0].linear_velocity, Vec3::X);
        assert_eq!(reloaded.joints, [(child, link)]);
        w.insert_component(child, PhysicsProxyComponent(delayed));
        let waiting = step(&mut w, &previous);
        assert_eq!(waiting.remove_bodies, [child]);
        assert_eq!(waiting.remove_joints, [child]);
        assert!(waiting.spawn_bodies.is_empty());
        assets.insert_with_id(delayed, proxy(4.));
        let empty = PhysicsOutputBuffer::default();
        let resumed = step(&mut w, &empty);
        assert_eq!(resumed.spawn_bodies[0].mass, 4.);
        assert_eq!(resumed.spawn_bodies[0].linear_velocity, Vec3::X);
        assert_eq!(resumed.spawn_bodies[0].angular_velocity, Vec3::Z);
        assert_eq!(resumed.joints, [(child, link)]);
        w.remove_component::<PhysicsProxyComponent>(child);
        let removed = step(&mut w, &empty);
        assert_eq!(removed.remove_bodies, [child]);
        assert_eq!(removed.remove_joints, [child]);
        assert!(removed.spawn_bodies.is_empty());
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
        use engine_physics::{PhysicsSceneQuery, QueryWorld};
        let mut queries = QueryWorld::default();
        queries.sync_inputs(&input, 0);
        assert!(bindings.query_ready(&w, DVec3::ZERO, None));
        assert_eq!(
            queries
                .view()
                .raycast_down(DVec3::Y * 2., 3., None)
                .unwrap()
                .hit_entity,
            Some(live)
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

    #[test]
    fn fast_geo_colliders_sync_directly_to_query_world_without_ecs_entities() -> anyhow::Result<()>
    {
        use engine_physics::{
            PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, QueryWorld,
        };

        let assets = AssetRegistry::new();
        let mut w = World::new(Default::default(), 1)?;
        let mut page = engine_world::FastGeoPage::new(glam::IVec3::ZERO, 0);
        page.colliders.push(engine_world::FastGeoCollider::new(
            glam::IVec3::ZERO,
            0,
            0,
            DVec3::new(0.0, 0.0, 0.0),
            glam::Quat::IDENTITY,
            glam::Vec3::ONE,
            engine_world::FastGeoShape::Box {
                half_extents: [10.0, 1.0, 10.0],
            },
        ));
        w.mount_fast_geo_page(std::sync::Arc::new(page));
        assert_eq!(w.arena().used_blocks_count(), 0);

        let mut bindings = BodyBindings::default();
        let prev = PhysicsOutputBuffer::default();
        let mut input = PhysicsInputBuffer::default();
        bindings.sync(&mut w, &assets, &prev, &mut input);
        assert_eq!(input.spawn_bodies.len(), 1);

        let mut qw = QueryWorld::default();
        qw.sync_inputs(&input, 1);
        let hit = qw
            .view()
            .raycast(DVec3::new(0.0, 5.0, 0.0), glam::Vec3::NEG_Y, 10.0, None);
        assert!(hit.is_some(), "FastGeo static box must be raycast-hittable");
        assert!((hit.unwrap().point.y - 1.0).abs() < 1e-3);

        // Unmount page and verify static collider is cleanly removed from QueryWorld.
        w.unmount_fast_geo_page(glam::IVec3::ZERO, 0);
        input.clear();
        bindings.sync(&mut w, &assets, &prev, &mut input);
        assert_eq!(input.remove_bodies.len(), 1);
        qw.sync_inputs(&input, 1);
        assert!(
            qw.view()
                .raycast(DVec3::new(0.0, 5.0, 0.0), glam::Vec3::NEG_Y, 10.0, None)
                .is_none()
        );
        Ok(())
    }
}
