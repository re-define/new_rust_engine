use super::*;
use engine_assets::{AssetRegistry, ColliderShape};
use engine_core::EntityTags;
use engine_mover::MoverComponent;
use engine_physics::{
    BodyKind, PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer,
    RapierBackend,
};
use engine_uaf::UafInstance;
use engine_world::EntitySpawnDesc;
use glam::Quat;

#[test]
fn agent_domains_wake_independently_including_outside_the_physics_ring() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    let sim_cfg = split_activation();
    let mut sets = AgentSets::default();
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
        sets.refresh(&mut w, DVec3::X * x, &sim_cfg);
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
fn sparse_agents_handle_policy_multiple_origins_and_recycling() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 4)?;
    let mut sets = AgentSets::default();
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
        ));
    }
    let sim_cfg = SimulationActivationConfig::default();
    let id = w.resource::<AgentRoster>().unwrap().ids()[0];
    let other = w.resource::<AgentRoster>().unwrap().ids()[2047];
    let child = w.spawn(Default::default())?;
    w.insert_component(child, AgentPart(id));
    let mut phys_cursor = engine_world::MessageCursor::<engine_world::PhysicsActivityEvent>::new();
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(
        w.read_messages(&mut phys_cursor)
            .filter(|e| e.active)
            .map(|e| e.entity)
            .collect::<Vec<_>>(),
        [id]
    );
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.work, [0]);
    assert_eq!(sets.counts.checked, 1);
    let since = w.change_tick();
    sets.tick_background(&mut w, 0.1, 0.1);
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert!(!w.is_resource_changed::<AgentRoster>(since));
    assert_eq!(sets.lod_buckets.stats().total_entities, 1);
    // A project can teleport a dormant actor without moving the viewer.
    // Only that actor and the already awake one need a fresh activity check.
    let far = w.component::<MoverComponent>(other).unwrap().state.position;
    for pos in [DVec3::ZERO, far] {
        w.component_mut::<MoverComponent>(other)
            .unwrap()
            .teleport(pos);
        w.set_world_transform(other, pos, Quat::IDENTITY, None);
        sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
        assert_eq!(sets.counts.checked, 2);
        assert_eq!(sets.work.contains(&2047), pos == DVec3::ZERO);
        assert_eq!(
            sets.sync_only.as_slice(),
            if pos == far { &[2047][..] } else { &[] }
        );
    }
    // The awake actor and an already queued sleeper also receive late edits.
    // Overlapping requests must not produce duplicate mutable selections.
    let roster = AgentRoster::snapshot(&w);
    for slot in [800, 7, 2047, 0] {
        let mover = w
            .component_mut::<MoverComponent>(roster.ids()[slot])
            .unwrap();
        mover.teleport(mover.state.position);
    }
    sets.collect_late_teleports(&w, roster.ids());
    assert_eq!(sets.work, [0]);
    assert_eq!(sets.sync_only, [7, 800, 2047]);
    assert_eq!(sets.counts.checked, 2);
    for slot in [0, 7, 800, 2047] {
        let mover = w
            .component_mut::<MoverComponent>(roster.ids()[slot])
            .unwrap();
        assert_eq!(mover.take_teleport(), Some(mover.state.position));
    }
    w.set_simulation_origins(&[w.component::<MoverComponent>(other).unwrap().state.position])?;
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.work, [0, 2047]);
    w.insert_component(
        other,
        AgentPolicy {
            enabled: false,
            ..Default::default()
        },
    );
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.work, [0]);
    w.remove_component::<AgentPolicy>(other);
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.work, [0, 2047]);
    let mid = (sim_cfg.ai.exit_m + sim_cfg.background_ai_m) * 0.5;
    sets.refresh(&mut w, DVec3::X * mid as f64, &sim_cfg);
    assert_eq!(sets.counts.background, 1);
    sets.tick_background(&mut w, 0.25, 0.25);
    assert_eq!(sets.counts.background_ticks, 1);
    assert_eq!(sets.lod_buckets.stats().total_entities, 2);
    sets.tick_background(&mut w, 0.25, 0.0);
    assert_eq!(sets.counts.background_ticks, 0);
    w.despawn(id);
    let replacement = w.spawn(Default::default())?;
    assert_eq!(id.index, replacement.index);
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert!(!w.is_alive(child));
    assert!(w.is_alive(replacement));
    assert_eq!(sets.work, [2046]);
    assert!(sets.lod_buckets.state(id).is_none());
    assert_eq!(w.component::<AgentActivity>(other).unwrap().slot, 2046);

    // The activation cursor must still see the new feet after the movement
    // phase consumes the request. No viewer or policy changes can wake it.
    let roster = AgentRoster::snapshot(&w);
    let sleeper = roster.ids()[123];
    w.component_mut::<MoverComponent>(sleeper)
        .unwrap()
        .teleport(DVec3::ZERO);
    sets.collect_late_teleports(&w, roster.ids());
    assert_eq!(sets.sync_only, [123]);
    assert_eq!(
        w.component_mut::<MoverComponent>(sleeper)
            .unwrap()
            .take_teleport(),
        Some(DVec3::ZERO)
    );
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.work, [123, 2046]);
    assert_eq!(sets.counts.checked, 2);
    assert!(sets.sync_only.is_empty());
    Ok(())
}

#[test]
fn lone_background_tick_time_belongs_to_the_actor_generation() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 1)?;
    let mut sets = AgentSets::default();
    let origin = DVec3::X * 35.;
    let mut install = |world: &mut World| -> anyhow::Result<_> {
        let id = world.spawn(Default::default())?;
        assert!(bind_agent(
            world,
            NpcAgent {
                entity: id,
                mover: MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY),
                uaf: UafInstance::new(id, 1, 0., false),
                mesh_root_rot: Quat::IDENTITY,
                behavior: Box::new(Idle),
                warp_targets: vec![],
            },
        ));
        sets.refresh(world, origin, &split_activation());
        assert_eq!(sets.counts.background, 1);
        sets.tick_background(world, 0.125, 0.125);
        assert_eq!(sets.counts.background_ticks, 0);
        Ok(id)
    };
    let first = install(&mut world)?;
    world.despawn(first);
    let next = install(&mut world)?;
    assert_eq!(first.index, next.index);
    assert_ne!(first, next);
    sets.tick_background(&mut world, 0.25, 0.125);
    assert_eq!(sets.counts.background_ticks, 1);
    Ok(())
}

#[test]
fn streamed_agent_joins_at_commit_and_leaves_with_its_generation() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 4)?;
    let mut sets = AgentSets::default();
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
    let sim_cfg = SimulationActivationConfig::default();
    let mut edits = Commands::default();
    let mut res_cursor = engine_world::MessageCursor::<engine_world::ResidencyEvent>::new();
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    let mut retired = None;
    for _ in 0..3 {
        w.update_streaming(DVec3::ZERO)?;
        let id = w
            .read_messages(&mut res_cursor)
            .find(|e| e.activated)
            .unwrap()
            .entity;
        assert_ne!(retired, Some(id));
        edits.apply(&mut w)?;
        assert!(w.component::<AgentActivity>(id).is_none());
        actor(id).enqueue(&mut edits);
        edits.apply(&mut w)?;
        assert!(!actor(id).install(&mut w));
        assert!(submit(&mut w).spawn_bodies.is_empty());
        sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
        assert_eq!(w.resource::<AgentRoster>().unwrap().ids(), [id]);
        assert_eq!(sets.work, [0]);
        let input = submit(&mut w);
        assert_eq!(input.spawn_bodies.len(), 1);
        assert_eq!(input.spawn_bodies[0].entity, id);
        assert!(input.spawn_bodies[0].shape.capsule_dimensions().is_some());
        assert_eq!(input.spawn_bodies[0].kind, BodyKind::Kinematic);
        // Rebinding before the old slot is compacted must still produce one job.
        w.remove_component::<AgentActivity>(id);
        assert!(bind_agent(&mut w, actor(id)));
        sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
        assert_eq!(w.resource::<AgentRoster>().unwrap().ids(), [id]);
        assert_eq!(sets.work, [0]);
        let rebound = submit(&mut w);
        assert_eq!(rebound.remove_bodies, [id]);
        assert_eq!(rebound.spawn_bodies.len(), 1);
        actor(id).enqueue(&mut edits);
        w.update_streaming(DVec3::Z * 4000.)?;
        sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
        assert!(!w.is_alive(id));
        assert!(w.resource::<AgentRoster>().unwrap().ids().is_empty());
        assert!(sets.work.is_empty());
        assert_eq!(submit(&mut w).remove_bodies, [id]);
        retired = Some(id);
    }
    Ok(())
}

#[test]
fn npc_sleep_and_resume_restore_pose_and_non_walkable_body() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    let id = w.spawn(EntitySpawnDesc {
        tags: EntityTags::HAS_SKELETON | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
        ..Default::default()
    })?;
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

    let sim_cfg = SimulationActivationConfig::default();
    let mut sets = AgentSets::default();
    // A cold, distant actor must not enter the solver for one frame.
    sets.refresh(&mut w, DVec3::Z * 500., &sim_cfg);
    assert!(!w.component::<AgentActivity>(id).unwrap().systems.mover);
    assert!(submit(&mut w, 0).spawn_bodies.is_empty());
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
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
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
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
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert!(!w.component::<AgentActivity>(id).unwrap().systems.mover);
    let policy = w.component_mut::<AgentPolicy>(id).unwrap();
    assert_eq!(policy.interval(0., false), 0.1);
    assert_eq!(policy.interval(0.1, true), 0.);
    policy.enabled = true;
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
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
    assert_eq!(resumed.non_walkable, [id]);
    sets.refresh(&mut w, feet, &sim_cfg);
    assert!(!w.component::<AgentActivity>(id).unwrap().resumed);
    assert!(submit(&mut w, 1).spawn_bodies.is_empty());
    w.despawn(id);
    sets.refresh(&mut w, feet, &sim_cfg);
    assert!(w.resource::<AgentRoster>().unwrap().ids().is_empty());
    assert_eq!(submit(&mut w, 0).remove_bodies, vec![id]);
    Ok(())
}

#[test]
fn runtime_relationships_cascade_despawn_and_resource_ticks_wake_sleeping_agents()
-> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    register_runtime_ecs_metadata(&mut w)?;

    // 1. Registered `AgentPart` & `BoneCollider` relationships cascade-despawn immediately on
    // owner despawn without waiting for any manual sweep!
    let owner = w.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    let part = w.spawn(Default::default())?;
    let bone = w.spawn(Default::default())?;
    w.insert_component(part, AgentPart(owner));
    // `AgentPart` on_insert hook automatically links `ChildOf(owner)` without manual `world.attach`!
    assert_eq!(w.parent(part), Some(owner));
    w.insert_component(
        bone,
        crate::BoneCollider {
            owner,
            joint: 2,
            weight: 1.0,
            stiffness: 0.0,
            damping: 0.0,
        },
    );
    let joint_child = w.spawn(Default::default())?;
    w.insert_component(
        joint_child,
        engine_physics::JointLink {
            parent: owner,
            parent_anchor: Vec3::ZERO,
            child_anchor: Vec3::Y,
            angular_limit: None,
        },
    );
    assert_eq!(
        w.component::<JointChildren>(owner).map(|c| c.0.as_slice()),
        Some(&[joint_child][..])
    );
    assert_eq!(
        w.component::<AgentParts>(owner).map(|p| p.0.as_slice()),
        Some(&[part][..])
    );
    assert_eq!(
        w.component::<crate::physical::BoneColliders>(owner)
            .map(|p| p.0.as_slice()),
        Some(&[bone][..])
    );
    w.despawn(owner);
    assert!(!w.is_alive(part));
    assert!(!w.is_alive(bone));
    assert!(w.is_alive(joint_child));
    assert!(
        w.component::<engine_physics::JointLink>(joint_child)
            .is_none()
    );

    // 2. Expanding `SimulationActivationConfig` as a tracked resource automatically wakes
    // sleeping agents on the next refresh even while the camera stays stationary!
    let mut sim_cfg = split_activation();
    w.insert_resource(sim_cfg);
    let mut sets = AgentSets::default();
    let actor = w.spawn(EntitySpawnDesc {
        world_position: DVec3::X * 60.0,
        tags: EntityTags::HAS_SKELETON | EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    let mut uaf = UafInstance::new(actor, 1, 0., false);
    uaf.palette.push(glam::Mat4::IDENTITY);
    assert!(bind_agent(
        &mut w,
        NpcAgent {
            entity: actor,
            mover: MoverComponent::new(actor, DVec3::X * 60.0, Quat::IDENTITY),
            uaf,
            mesh_root_rot: Quat::IDENTITY,
            behavior: Box::new(Idle),
            warp_targets: vec![],
        },
    ));
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.counts.active, 0);
    assert_eq!(sets.counts.dormant, 1);

    // Widen AI/Mover/Anim activation band via tracked resource mutation while origin stays at ZERO.
    sim_cfg.animation.active = engine_core::ActivationBand::new(80.0, 90.0);
    *w.resource_mut::<SimulationActivationConfig>().unwrap() = sim_cfg;
    sets.refresh(&mut w, DVec3::ZERO, &sim_cfg);
    assert_eq!(sets.counts.animation, 1);
    assert_eq!(sets.counts.active, 1);
    Ok(())
}
