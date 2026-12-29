use super::*;
use crate::{AgentBehavior, AgentMotion, AgentUpdate};
use engine_assets::{AssetRegistry, ColliderShape, PhysicsProxyAsset};
use engine_core::AssetId;
use engine_core::EntityTags;
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer};
use engine_physics::{PhysicsBackend, PhysicsOutputBuffer, RapierBackend};
use engine_uaf::UafInstance;
use engine_world::EntitySpawnDesc;
use engine_world::PhysicsProxyComponent;
use glam::Quat;
use std::collections::HashSet;

struct Idle;
impl AgentBehavior for Idle {
    fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
        unreachable!()
    }
}

fn split_activation() -> SimulationActivationConfig {
    let band = |r: f32| engine_core::ActivationBand::new(r, r + 2.);
    SimulationActivationConfig {
        physics: engine_physics::PhysicsActivationConfig {
            body: band(7.),
            query: band(14.),
        },
        animation: engine_uaf::UafActivationConfig {
            active: band(30.),
            reduced_rate_m: 15.,
        },
        mover: engine_mover::MoverActivationConfig { active: band(20.) },
        ai: band(10.),
        background_ai_m: 40.,
    }
}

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
fn independent_rigid_body_resumes_with_both_velocities() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    let phys_cfg = split_activation().physics;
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
        bindings.refresh_activity(&mut w, DVec3::X * x, &phys_cfg);
        bindings.sync(&mut w, &assets, prev, &mut packet);
        packet
    };
    let mut prev = PhysicsOutputBuffer::default();
    assert_eq!(step(0., &prev).spawn_bodies.len(), 1);
    prev.bodies.push(engine_physics::DynamicBodySample {
        entity: id,
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        linear_velocity: Vec3::Z * 2.,
        angular_velocity: Vec3::X,
        prev_position: DVec3::ZERO,
        prev_rotation: Quat::IDENTITY,
    });
    assert_eq!(step(15., &prev).remove_bodies, [id]);
    let resumed = step(0., &Default::default());
    assert_eq!(resumed.spawn_bodies[0].linear_velocity, Vec3::Z * 2.);
    assert_eq!(resumed.spawn_bodies[0].angular_velocity, Vec3::X);
    Ok(())
}

#[test]
fn loaded_staged_cell_never_activates_physics_until_promoted_to_activated() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    let phys_cfg = engine_physics::PhysicsActivationConfig {
        body: engine_core::ActivationBand::new(500.0, 520.0),
        query: engine_core::ActivationBand::new(500.0, 520.0),
    };
    let assets = AssetRegistry::new();
    let proxy = assets
        .insert_named(
            "rock_col",
            PhysicsProxyAsset {
                name: "rock_col".into(),
                shape: ColliderShape::Sphere { radius: 1.0 },
                mass: 0.0,
                friction: 0.5,
                restitution: 0.0,
            },
        )
        .id;
    w.register_chunk_blueprint(engine_world::ChunkBlueprint {
        coord: glam::IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc {
            world_position: DVec3::new(64.0, 0.0, 64.0),
            tags: EntityTags::STATIC_COLLIDER | EntityTags::PHYSICS_CAPABLE,
            physics_proxy: proxy,
            ..Default::default()
        }],
        ..Default::default()
    });
    let mut bindings = BodyBindings::default();
    let mut observer_cursor = engine_world::MessageCursor::<engine_world::ResidencyEvent>::new();
    let prev = PhysicsOutputBuffer::default();

    // Camera at x = 440m -> cell (0,0) is Loaded (staged hidden), NOT Activated!
    let s_loaded = w.update_streaming(DVec3::new(440.0, 0.0, 64.0))?;
    assert_eq!(s_loaded.loaded_chunks, 1);
    assert_eq!(s_loaded.activated_chunks, 0);
    assert!(w.read_messages(&mut observer_cursor).next().is_none());
    let mut packet = PhysicsInputBuffer::default();
    bindings.refresh_activity(&mut w, DVec3::new(440.0, 0.0, 64.0), &phys_cfg);
    bindings.sync(&mut w, &assets, &prev, &mut packet);
    assert!(packet.spawn_bodies.is_empty());

    // Move closer (x = 120m) -> cell promotes Loaded -> Activated; BOTH BodyBindings and our
    // independent observer cursor receive the ResidencyEvent without destructive drain!
    let s_act = w.update_streaming(DVec3::new(120.0, 0.0, 64.0))?;
    assert_eq!(s_act.activated_chunks, 1);
    let entered: Vec<_> = w
        .read_messages(&mut observer_cursor)
        .filter(|e| e.activated)
        .collect();
    assert_eq!(entered.len(), 1);
    packet.clear();
    bindings.refresh_activity(&mut w, DVec3::new(120.0, 0.0, 64.0), &phys_cfg);
    bindings.sync(&mut w, &assets, &prev, &mut packet);
    assert_eq!(packet.spawn_bodies.len(), 1);

    // Move back to preload ring (x = 440m) -> cell toggles Activated -> Loaded; physics removes body immediately!
    w.update_streaming(DVec3::new(440.0, 0.0, 64.0))?;
    let exited: Vec<_> = w
        .read_messages(&mut observer_cursor)
        .filter(|e| !e.activated)
        .collect();
    assert_eq!(exited.len(), 1);
    packet.clear();
    bindings.refresh_activity(&mut w, DVec3::new(440.0, 0.0, 64.0), &phys_cfg);
    bindings.sync(&mut w, &assets, &prev, &mut packet);
    assert_eq!(packet.remove_bodies.len(), 1);
    assert!(bindings.tracked.is_empty());

    // A delayed consumer may observe several residency changes in one tick.
    // Keep a single final registration and recover it even across a cursor gap.
    let near = DVec3::new(120., 0., 64.);
    let far = DVec3::new(440., 0., 64.);
    for missed in [false, true] {
        for origin in [near, far, near] {
            w.update_streaming(origin)?;
        }
        if missed {
            for _ in 0..4 {
                w.advance_message_epoch();
            }
        }
        packet.clear();
        bindings.refresh_activity(&mut w, near, &phys_cfg);
        bindings.sync(&mut w, &assets, &prev, &mut packet);
        assert_eq!(bindings.tracked.len(), 1);
        assert_eq!(packet.spawn_bodies.len(), 1);

        w.update_streaming(far)?;
        packet.clear();
        bindings.refresh_activity(&mut w, far, &phys_cfg);
        bindings.sync(&mut w, &assets, &prev, &mut packet);
        assert!(bindings.tracked.is_empty());
        assert_eq!(packet.remove_bodies.len(), 1);
    }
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
fn npc_sleep_and_resume_unify_pose_body_and_trigger_lifetime() -> anyhow::Result<()> {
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
    assert_eq!(resumed.trigger_zones, vec![(id, Vec3::Y)]);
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
    previous.bodies.push(engine_physics::DynamicBodySample {
        entity: child,
        position: DVec3::Y,
        rotation: Quat::IDENTITY,
        linear_velocity: Vec3::X,
        angular_velocity: Vec3::Z,
        prev_position: DVec3::Y,
        prev_rotation: Quat::IDENTITY,
    });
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
fn fast_geo_colliders_sync_directly_to_query_world_without_ecs_entities() -> anyhow::Result<()> {
    use engine_physics::{PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, QueryWorld};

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

#[test]
fn runtime_relationships_cascade_despawn_and_resource_ticks_wake_sleeping_agents()
-> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    register_runtime_ecs_metadata(&mut w);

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

#[test]
fn large_static_ground_slab_remains_query_active_when_viewer_moves_across_city()
-> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    crate::simulation::register_runtime_ecs_metadata(&mut w);
    let mut bindings = BodyBindings::default();
    let assets = AssetRegistry::new();
    let road = w.spawn(EntitySpawnDesc {
        world_position: DVec3::new(0.0, -0.25, 0.0),
        tags: EntityTags::PERSISTENT | EntityTags::PHYSICS_CAPABLE | EntityTags::STATIC_COLLIDER,
        ..Default::default()
    })?;
    bindings.register(
        &mut w,
        PhysicsBodySpawn {
            entity: road,
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: ColliderShape::Box {
                half_extents: [640.0, 0.25, 640.0],
            }
            .into(),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        },
    );

    let cfg = PhysicsActivationConfig {
        body: engine_core::ActivationBand::new(96.0, 112.0),
        query: engine_core::ActivationBand::new(160.0, 184.0),
    };
    let prev = PhysicsOutputBuffer::default();

    // Activate at city origin (0, 0, 0).
    bindings.refresh_activity(&mut w, DVec3::ZERO, &cfg);
    let mut input = PhysicsInputBuffer::default();
    bindings.sync(&mut w, &assets, &prev, &mut input);
    assert_eq!(input.spawn_bodies.len(), 1);

    // Move viewer to (-360, 244, 10) — well outside 184 m from (0, 0), yet still inside the 640 m road slab.
    bindings.refresh_activity(&mut w, DVec3::new(-360.0, 244.0, 10.0), &cfg);
    let mut input2 = PhysicsInputBuffer::default();
    bindings.sync(&mut w, &assets, &prev, &mut input2);
    assert!(
        input2.remove_bodies.is_empty(),
        "citywide ground slab must stay resident while viewer is within its horizontal footprint"
    );
    Ok(())
}
