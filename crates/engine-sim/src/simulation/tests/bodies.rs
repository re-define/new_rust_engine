use super::*;
use engine_assets::{AssetRegistry, ColliderShape, PhysicsProxyAsset};
use engine_core::{AssetId, EntityTags};
use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer};
use engine_world::{EntitySpawnDesc, PhysicsProxyComponent};
use glam::Quat;
use std::collections::HashSet;

#[test]
fn missed_platform_pose_rebuilds_queries_from_live_bodies() -> anyhow::Result<()> {
    use engine_physics::{PhysicsSceneQuery, QueryWorld};

    let mut world = World::new(Default::default(), 1)?;
    let assets = AssetRegistry::new();
    let proxy = assets.insert_named(
        "platform",
        PhysicsProxyAsset {
            name: "platform".into(),
            shape: ColliderShape::Box {
                half_extents: [1.; 3],
            },
            mass: 1.,
            friction: 0.5,
            restitution: 0.,
        },
    );
    let mut spawn = |x, kind| {
        world.spawn(EntitySpawnDesc {
            tags: EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE | kind,
            physics_proxy: proxy.id,
            world_position: DVec3::X * x,
            ..Default::default()
        })
    };
    let platform = spawn(0., EntityTags::KINEMATIC)?;
    let floor = spawn(10., EntityTags::STATIC_COLLIDER)?;
    let _ball = spawn(20., EntityTags::DYNAMIC_BODY)?;
    let mut bindings = BodyBindings::default();
    let mut queries = QueryWorld::default();
    let mut sync = |world: &mut World| {
        let mut input = PhysicsInputBuffer::default();
        bindings.sync(world, &assets, &Default::default(), &mut input);
        queries.sync_inputs(&input, 1);
        let hits = [0., 4., 10., 14.].map(|x| {
            queries
                .view()
                .raycast_down(DVec3::new(x, 3., 0.), 5., None)
                .and_then(|hit| hit.hit_entity)
        });
        (hits, input)
    };
    assert_eq!(
        sync(&mut world).0,
        [Some(platform), None, Some(floor), None]
    );
    world.set_world_transform(platform, DVec3::X * 4., Quat::IDENTITY, None);
    for _ in 0..4 {
        world.advance_message_epoch();
    }
    // A newer edit is still in the channel. The recovery must also include
    // the expired platform edit, exactly once, without driving dynamic bodies.
    world.set_world_transform(floor, DVec3::X * 14., Quat::IDENTITY, None);
    let (hits, input) = sync(&mut world);
    assert_eq!(hits, [None, Some(platform), None, Some(floor)]);
    assert_eq!(input.pose_targets.len(), 2);
    assert!(input.spawn_bodies.is_empty() && input.remove_bodies.is_empty());
    assert!(sync(&mut world).1.pose_targets.is_empty());
    Ok(())
}

#[test]
fn mover_only_receives_the_impulse_of_the_current_platform_binding() -> anyhow::Result<()> {
    use engine_core::time::{EngineClock, FrameInput};
    use engine_mover::{MoverComponent, MoverInputCmd};
    use engine_physics::QueryWorld;

    let mut world = World::new(Default::default(), 1)?;
    let assets = AssetRegistry::new();
    let actor = world.spawn(Default::default())?;
    let platform = world.spawn(EntitySpawnDesc {
        world_position: -DVec3::Y * 0.25,
        tags: EntityTags::STATIC_COLLIDER | EntityTags::PHYSICS_CAPABLE,
        physics_proxy: assets
            .insert_named(
                "pad",
                PhysicsProxyAsset {
                    name: "pad".into(),
                    shape: ColliderShape::Box {
                        half_extents: [2., 0.25, 2.],
                    },
                    mass: 0.,
                    friction: 0.5,
                    restitution: 0.,
                },
            )
            .id,
        ..Default::default()
    })?;
    let mut bindings = BodyBindings::default();
    let mut queries = QueryWorld::default();
    let mut clock = EngineClock::default();
    let mut land = |world: &mut World, origin, spring| {
        let mut input = PhysicsInputBuffer::default();
        bindings.refresh_activity(world, origin, &split_activation().physics);
        bindings.sync(world, &assets, &Default::default(), &mut input);
        // Surface metadata lives for one binding of the platform.
        if spring {
            assert_eq!(input.spawn_bodies.len(), 1);
            assert_eq!(input.spawn_bodies[0].entity, platform);
            input.trigger_zones.push((platform, Vec3::Y * 8.));
        }
        let steps = clock.advance(FrameInput::BENCHMARK).steps;
        queries.sync_inputs(&input, steps.count);
        let mut mover = MoverComponent::new(actor, DVec3::ZERO, Quat::IDENTITY);
        mover.simulate_frame(&MoverInputCmd::default(), Some(&queries.view()), steps);
        mover
    };
    let kicked = land(&mut world, DVec3::ZERO, true);
    assert_eq!(kicked.events.jump, 1);
    assert!(kicked.state.velocity.y > 7. && !kicked.state.grounded);
    // Static support remains bound while the Mover domain is active.
    let away = DVec3::X * 500.;
    assert_eq!(land(&mut world, away, false).events.jump, 1);
    world.set_entity_domain_active(platform, engine_world::SimulationDomain::Mover, false);
    let absent = land(&mut world, away, false);
    assert!(!absent.state.grounded && absent.events.jump == 0);
    let normal = land(&mut world, DVec3::ZERO, false);
    assert_eq!(normal.state.support, Some(platform));
    assert!(normal.state.grounded && normal.events.jump == 0);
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

    let mut next = World::new(Default::default(), 2)?;
    assert_eq!(next.spawn(Default::default())?, id);
    let proxy = next.spawn(Default::default())?;
    next.insert_component(
        proxy,
        PhysicsProxyComponent(AssetId::from_path("new.proxy")),
    );
    bindings.refresh_activity(&mut next, DVec3::ZERO, &phys_cfg);
    assert_eq!(bindings.tracked, [proxy]);
    let mut input = PhysicsInputBuffer::default();
    bindings.sync(&mut next, &assets, &prev, &mut input);
    assert_eq!(input.remove_bodies, [id]);
    assert_eq!(bindings.waiting, HashSet::from([proxy]));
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

    // A missing journal only requires reconciliation. The active binding is unchanged.
    for _ in 0..4097 {
        w.remove_component::<PhysicsProxyComponent>(child);
        w.insert_component(child, PhysicsProxyComponent(ball));
    }
    let reconciled = step(&mut w, &previous);
    assert!(reconciled.spawn_bodies.is_empty() && reconciled.remove_bodies.is_empty());
    assert!(reconciled.joints.is_empty() && reconciled.remove_joints.is_empty());

    // Two independent worlds can assign identical handles and proxy assets.
    // The new body must start at its own pose without the old solver velocity.
    w = World::new(Default::default(), 2)?;
    let origin = DVec3::X * 16.;
    assert_eq!(
        parent,
        w.spawn(EntitySpawnDesc {
            physics_proxy: fixed,
            world_position: origin,
            ..Default::default()
        })?
    );
    assert_eq!(
        child,
        w.spawn(EntitySpawnDesc {
            tags: EntityTags::DYNAMIC_BODY,
            world_position: origin + DVec3::Y,
            ..Default::default()
        })?
    );
    w.insert_bundle(child, (PhysicsProxyComponent(ball), link));
    let switched = step(&mut w, &previous);
    assert_eq!(switched.remove_bodies, [parent, child]);
    assert_eq!(switched.remove_joints, [child]);
    assert_eq!(switched.joints, [(child, link)]);
    assert_eq!(switched.spawn_bodies.len(), 2);
    let spawned = switched
        .spawn_bodies
        .iter()
        .find(|b| b.entity == child)
        .unwrap();
    assert_eq!(spawned.position, origin + DVec3::Y);
    assert_eq!(spawned.linear_velocity, Vec3::ZERO);
    assert_eq!(spawned.angular_velocity, Vec3::ZERO);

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
    let mut input = PhysicsInputBuffer::default();
    bindings.sync(&mut w, &assets, &PhysicsOutputBuffer::default(), &mut input);
    assert!(input.spawn_bodies.is_empty());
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
fn fast_geo_sync_uses_the_last_mount_and_keeps_neighbors_independent() -> anyhow::Result<()> {
    use engine_physics::{PhysicsSceneQuery, QueryWorld};
    use engine_world::{FastGeoCollider, FastGeoPage, FastGeoShape};
    use glam::IVec3;
    use std::sync::Arc;

    let assets = AssetRegistry::new();
    let mut w = World::new(Default::default(), 1)?;
    let page = |coord, tag, x: f64| {
        let mut page = FastGeoPage::new(coord, tag);
        for i in 0..2 {
            page.colliders.push(FastGeoCollider::new(
                DVec3::new(x + f64::from(i) * 4., 0., 0.),
                Quat::IDENTITY,
                Vec3::ONE,
                FastGeoShape::Box {
                    half_extents: [1.; 3],
                },
            ));
        }
        Arc::new(page)
    };
    let mut bindings = BodyBindings::default();
    let mut qw = QueryWorld::default();
    let mut solver = engine_physics::RapierBackend::default();
    let mut sync = |w: &mut World, qw: &mut QueryWorld| {
        use engine_physics::PhysicsBackend;
        let mut input = PhysicsInputBuffer::default();
        bindings.sync(w, &assets, &PhysicsOutputBuffer::default(), &mut input);
        qw.sync_inputs(&input, 1);
        solver.sync_inputs(&input);
        let mut output = PhysicsOutputBuffer::default();
        solver.write_outputs(&mut output);
        assert_eq!(output.active_body_count as usize, qw.len());
        (input.remove_bodies.len(), input.spawn_bodies.len())
    };
    let hit = |q: &QueryWorld, x| {
        q.view()
            .raycast(DVec3::new(x, 5., 0.), Vec3::NEG_Y, 10., None)
            .map(|h| {
                assert!((h.point.y - 1.).abs() < 1e-3);
                h.hit_entity.unwrap()
            })
    };

    w.mount_fast_geo_page(page(IVec3::ZERO, 0, 0.));
    w.mount_fast_geo_page(page(IVec3::X, 0, 20.));
    assert_eq!(w.arena().used_blocks_count(), 0);
    assert_eq!(sync(&mut w, &mut qw), (0, 4));
    let ids = [0., 4., 20., 24.].map(|x| hit(&qw, x).expect("adjacent page lost a collider"));
    assert_eq!(ids.into_iter().collect::<HashSet<_>>().len(), 4);
    w.unmount_fast_geo_page(IVec3::ZERO, 0);
    w.mount_fast_geo_page(page(IVec3::Z, 1, 40.));
    w.unmount_fast_geo_page(IVec3::Z, 1);
    assert_eq!(sync(&mut w, &mut qw), (2, 0));
    assert_eq!(hit(&qw, 20.), Some(ids[2]));
    assert!(hit(&qw, 0.).is_none() && hit(&qw, 40.).is_none());

    w.mount_fast_geo_page(page(IVec3::X, 0, 60.));
    w.mount_fast_geo_page(page(IVec3::X, 0, 80.));
    w.mount_fast_geo_page(page(IVec3::X + IVec3::Z, 1, 100.));
    assert_eq!(sync(&mut w, &mut qw), (2, 4));
    assert!(hit(&qw, 20.).is_none() && hit(&qw, 60.).is_none());
    assert!(!ids.contains(&hit(&qw, 80.).unwrap()));
    assert!(hit(&qw, 100.).is_some());
    w.unmount_fast_geo_page(IVec3::X, 0);
    for _ in 0..5 {
        w.advance_message_epoch();
    }
    sync(&mut w, &mut qw);
    assert!(hit(&qw, 80.).is_none() && hit(&qw, 100.).is_some());
    let mut next = World::new(Default::default(), 1)?;
    sync(&mut next, &mut qw);
    assert!(hit(&qw, 100.).is_none());
    Ok(())
}

#[test]
fn fast_geo_proxy_blocks_readiness_until_loaded_and_retires_on_replacement() -> anyhow::Result<()> {
    use engine_physics::{PhysicsSceneQuery, QueryWorld};
    use engine_world::{FastGeoCollider, FastGeoPage, FastGeoShape};

    let mut w = World::new(Default::default(), 1)?;
    let assets = AssetRegistry::new();
    let key = AssetId::from_path("floor.proxy");
    let mut page = FastGeoPage::new(glam::IVec3::ZERO, 5);
    page.colliders.push(FastGeoCollider::new(
        DVec3::ZERO,
        Quat::IDENTITY,
        Vec3::ONE,
        FastGeoShape::ProxyAsset(key),
    ));
    let page = std::sync::Arc::new(page);
    let retired = std::sync::Arc::downgrade(&page);
    w.mount_fast_geo_page(page);
    let mut bindings = BodyBindings::default();
    let mut qw = QueryWorld::default();
    let mut sync = |world: &mut World| {
        let mut input = PhysicsInputBuffer::default();
        bindings.sync(world, &assets, &PhysicsOutputBuffer::default(), &mut input);
        qw.sync_inputs(&input, 1);
        let ready = bindings.query_ready(world, DVec3::ZERO, None);
        let top = qw
            .view()
            .raycast(DVec3::Y * 5., Vec3::NEG_Y, 10., None)
            .map(|h| h.point.y.round() as i32);
        (ready, top)
    };
    assert_eq!(sync(&mut w), (false, None));
    for radius in [1, 2] {
        assets.insert_with_id(
            key,
            PhysicsProxyAsset {
                name: "floor".into(),
                shape: ColliderShape::Sphere {
                    radius: radius as f32,
                },
                mass: 0.,
                friction: 0.4,
                restitution: 0.,
            },
        );
        assert_eq!(sync(&mut w), (true, Some(radius)));
    }
    w.unmount_fast_geo_page(glam::IVec3::ZERO, 5);
    assert!(
        retired.upgrade().is_none(),
        "message history retained the page"
    );
    assert_eq!(sync(&mut w), (true, None));
    Ok(())
}

#[test]
fn large_static_ground_slab_remains_query_active_when_viewer_moves_across_city()
-> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    crate::simulation::register_runtime_ecs_metadata(&mut w)?;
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

#[test]
fn cutting_away_before_physics_suspension_restores_proxy_motion_under_a_new_handle()
-> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    register_runtime_ecs_metadata(&mut w)?;
    let mut bindings = BodyBindings::default();
    let assets = AssetRegistry::new();
    let proxy = assets.insert_named(
        "ball",
        PhysicsProxyAsset {
            name: "ball".into(),
            shape: ColliderShape::Sphere { radius: 0.5 },
            mass: 1.,
            friction: 0.3,
            restitution: 0.1,
        },
    );
    let old = w.spawn(EntitySpawnDesc {
        tags: EntityTags::SPATIALLY_LOADED
            | EntityTags::MOVABLE
            | EntityTags::DYNAMIC_BODY
            | EntityTags::PHYSICS_CAPABLE
            | EntityTags::PHYSICS_ACTIVE,
        physics_proxy: proxy.id,
        ..Default::default()
    })?;
    let mut packet = PhysicsInputBuffer::default();
    let cfg = split_activation().physics;
    bindings.refresh_activity(&mut w, DVec3::ZERO, &cfg);
    bindings.sync(&mut w, &assets, &Default::default(), &mut packet);
    assert_eq!(packet.spawn_bodies[0].entity, old);
    let sample = engine_physics::DynamicBodySample {
        entity: old,
        position: DVec3::new(1.25, 2., 0.5),
        rotation: Quat::from_rotation_z(0.25),
        linear_velocity: Vec3::Y * -3.,
        angular_velocity: Vec3::X * 0.25,
        prev_position: DVec3::ZERO,
        prev_rotation: Quat::IDENTITY,
    };
    writeback_body(&mut w, &sample);
    let away = DVec3::X * 4000.;
    assert_eq!(w.update_streaming(away)?.archived_this_frame, 1);
    packet.clear();
    bindings.refresh_activity(&mut w, away, &cfg);
    bindings.sync(&mut w, &assets, &Default::default(), &mut packet);
    assert_eq!(packet.remove_bodies, [old]);
    assert!(bindings.tracked.is_empty());
    assert_eq!(w.update_streaming(DVec3::ZERO)?.restored_this_frame, 1);
    let id = w.query::<PhysicsProxyComponent>().next().unwrap().0;
    assert_ne!(id, old);
    assert!(!w.location(id).unwrap().activity().physics);
    packet.clear();
    bindings.refresh_activity(&mut w, DVec3::ZERO, &cfg);
    bindings.sync(&mut w, &assets, &Default::default(), &mut packet);
    assert_eq!(packet.spawn_bodies.len(), 1);
    let body = &packet.spawn_bodies[0];
    assert_eq!(body.entity, id);
    assert_eq!(body.position, sample.position);
    assert_eq!(body.linear_velocity, sample.linear_velocity);
    assert_eq!(body.angular_velocity, sample.angular_velocity);
    Ok(())
}
