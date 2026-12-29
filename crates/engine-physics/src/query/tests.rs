use super::*;
use crate::{
    PhysicsBackend, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery,
    PhysicsThread, QueryFilter,
};
use engine_assets::ColliderShape;
use engine_core::time::{EngineClock, FrameInput};
use std::time::Duration;

fn body(id: EntityId, kind: BodyKind, position: DVec3) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity: id,
        kind,
        position,
        rotation: Quat::IDENTITY,
        shape: ColliderShape::Box {
            half_extents: [0.5; 3],
        }
        .into(),
        mass: 1.,
        friction: 0.5,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}
fn down(q: QueryView<'_>, origin: DVec3) -> Option<EntityId> {
    q.raycast_down(origin + DVec3::Y * 2., 4., None)?.hit_entity
}

#[test]
fn zero_step_spawn_move_resize_rebase_remove_and_reuse_slot() {
    let mut w = QueryWorld::default();
    let far = DVec3::new(8_000_000., 0., -4_000_000.);
    let mut input = PhysicsInputBuffer {
        viewer_origin: Some(far),
        ..Default::default()
    };
    let old = EntityId::new(4, 1);
    let new = EntityId::new(4, 2);
    let tail = EntityId::new(9, 1);
    input.spawn_bodies.push(body(old, BodyKind::Static, far));
    input
        .spawn_bodies
        .push(body(tail, BodyKind::Kinematic, far + DVec3::X * 10.));
    input.trigger_zones.push((old, Vec3::Y * 8.));
    w.sync_inputs(&input, 0);
    assert_eq!(w.origin(), far);
    assert_eq!(w.view().surface_impulse(old), Some(Vec3::Y * 8.));
    let ray = w
        .view()
        .raycast(far + DVec3::Y * 2., -Vec3::Y * 9., 5., None)
        .unwrap();
    assert_eq!(ray.toi, 1.5);
    assert_eq!(ray.hit_entity, Some(old));
    let hit = w
        .view()
        .sweep_sphere(far - DVec3::X * 2., 0.25, Vec3::X * 4., None)
        .unwrap();
    assert!((hit.toi - 0.31125).abs() < 0.002 && hit.normal.x < -0.99);
    input.clear();
    input.remove_bodies.push(old);
    input
        .spawn_bodies
        .push(body(new, BodyKind::Dynamic, far + 2. * DVec3::Z));
    input.teleports.push((old, far));
    w.sync_inputs(&input, 0);
    assert_eq!(w.len(), 2);
    assert_eq!(down(w.view(), far), None);
    assert_eq!(w.view().surface_impulse(old), None);
    assert_eq!(down(w.view(), far + DVec3::X * 10.), Some(tail));
    assert_eq!(down(w.view(), far + DVec3::Z * 2.), Some(new));
    w.sync_edits(
        &[(tail, far, Quat::IDENTITY)],
        &[(new, far + DVec3::Z * 5.)],
        &[(tail, PhysicsShape::capsule_y(0.3, 0.1))],
    );
    assert_eq!(down(w.view(), far + DVec3::X * 10.), None);
    assert_eq!(down(w.view(), far + DVec3::X * 0.25), None);
    assert_eq!(down(w.view(), far), Some(tail));
    assert_eq!(down(w.view(), far + DVec3::Z * 5.), Some(new));
    input.clear();
    input.viewer_origin = Some(far + 384. * DVec3::X);
    w.sync_inputs(&input, 0);
    assert_eq!(down(w.view(), far), Some(tail));
    input.remove_bodies.extend([tail, new]);
    w.sync_inputs(&input, 0);
    assert!(w.is_empty());
    assert_eq!(down(w.view(), far), None);
}

#[test]
fn platform_steps_match_the_solver_path_and_ignore_owned_bones() {
    let mut w = QueryWorld::default();
    let id = EntityId::new(30, 1);
    let bone = EntityId::new(11, 1);
    let actor = EntityId::new(10, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(id, BodyKind::Kinematic, DVec3::ZERO));
    input
        .spawn_bodies
        .push(body(bone, BodyKind::Kinematic, DVec3::Y));
    input
        .spawn_bodies
        .push(body(actor, BodyKind::Kinematic, DVec3::ZERO));
    input.bone_owners.push((bone, actor));
    input
        .pose_targets
        .push((id, DVec3::X * 9., Quat::from_rotation_y(1.2)));
    w.sync_inputs(&input, 3);
    let mut hits = vec![id];
    for step in 0..3 {
        let q = w.view().at_substep(step);
        let p = DVec3::X * (3. * f64::from(step + 1));
        assert_eq!(down(q, p), Some(id));
        q.overlap_sphere(p, 0.1, Some(actor), &mut hits);
        assert_eq!(hits, [id]);
        assert_eq!(down(q, DVec3::X * 9.).is_some(), step == 2);
        let hit = q
            .sweep_capsule(p - DVec3::Z * 2., 0.3, 0.1, Vec3::Z * 4., Some(actor))
            .unwrap();
        assert_eq!(hit.hit_entity, Some(id));
    }
    let q = w.view();
    assert!(q.raycast_down(DVec3::Y * 3., 5., Some(actor)).is_none());
    assert!(
        q.sweep_sphere(DVec3::Y * 3., 0.5, Vec3::NEG_Y * 5., Some(actor))
            .is_none()
    );
    q.overlap_sphere(DVec3::ZERO, 2., Some(actor), &mut hits);
    assert!(hits.is_empty());
    q.overlap_sphere(DVec3::ZERO, 2., None, &mut hits);
    assert_eq!(hits, [actor, bone]);
    w.sync_inputs(&Default::default(), 2);
    assert_eq!(down(w.view().at_substep(0), DVec3::X * 9.), Some(id));
}

#[test]
fn dynamics_only_import_the_completed_gameplay_pose() {
    let mut w = QueryWorld::default();
    let id = EntityId::new(13, 3);
    let stale = EntityId::new(13, 2);
    let floor = EntityId::new(5, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(id, BodyKind::Dynamic, DVec3::ZERO));
    input
        .spawn_bodies
        .push(body(floor, BodyKind::Static, DVec3::Z * 3.));
    w.sync_inputs(&input, 0);
    let mut out = PhysicsOutputBuffer::default();
    for (e, x) in [(id, 6.), (stale, 9.), (floor, 12.)] {
        out.bodies.push(crate::DynamicBodySample {
            entity: e,
            position: DVec3::X * x,
            rotation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            prev_position: DVec3::ZERO,
            prev_rotation: Quat::IDENTITY,
        });
    }
    w.sync_dynamics(&out);
    assert_eq!(down(w.view(), DVec3::X * 6.), Some(id));
    assert_eq!(down(w.view(), DVec3::ZERO), None);
    assert_eq!(down(w.view(), DVec3::Z * 3.), Some(floor));
    w.sync_dynamics(&Default::default());
    assert_eq!(down(w.view(), DVec3::X * 6.), Some(id));
}

#[test]
fn a_blocked_solver_does_not_block_queries_or_new_edits() -> anyhow::Result<()> {
    struct Blocked(
        crossbeam_channel::Sender<()>,
        crossbeam_channel::Receiver<()>,
    );
    impl PhysicsBackend for Blocked {
        fn sync_inputs(&mut self, _: &PhysicsInputBuffer) {}
        fn step(&mut self, _: f32) {
            self.0.send(()).unwrap();
            self.1.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        fn write_outputs(&mut self, _: &mut PhysicsOutputBuffer) {}
    }
    let (entered, wait) = crossbeam_channel::bounded(1);
    let (release, resume) = crossbeam_channel::bounded(1);
    let mut worker = PhysicsThread::spawn(Blocked(entered, resume))?;
    let time = EngineClock::default().advance(FrameInput::BENCHMARK);
    worker.submit_step(Default::default(), time)?;
    wait.recv_timeout(Duration::from_secs(5))?;
    let mut w = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    let id = EntityId::new(2, 1);
    input
        .spawn_bodies
        .push(body(id, BodyKind::Static, DVec3::ZERO));
    w.sync_inputs(&input, 0);
    assert_eq!(down(w.view(), DVec3::ZERO), Some(id));
    w.sync_edits(&[(id, DVec3::X * 5., Quat::IDENTITY)], &[], &[]);
    let q = w.view();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(move || assert_eq!(down(q, DVec3::X * 5.), Some(id)));
        }
    });
    release.send(())?;
    assert_eq!(
        worker
            .collect_previous_output()?
            .unwrap()
            .stamp
            .submission_frame,
        time.frame_id
    );
    Ok(())
}

#[test]
fn rapier_and_query_world_agree_on_collision_filters_and_bone_owners() {
    use crate::RapierBackend;

    let actor_a = EntityId::new(100, 1);
    let bone_a = EntityId::new(101, 1);
    let actor_b = EntityId::new(200, 1);
    let bone_b = EntityId::new(201, 1);
    let wall_filtered = EntityId::new(300, 1);
    let wall_allowed = EntityId::new(301, 1);

    const LAYER_PLAYER: u32 = 1 << 0;
    const LAYER_GHOST: u32 = 1 << 1;
    const LAYER_SOLID: u32 = 1 << 2;

    let mut input = PhysicsInputBuffer::default();
    // Overlapping actor_a & its own bone_a -> MUST be excluded in both Rapier and QueryWorld.
    input
        .spawn_bodies
        .push(body(actor_a, BodyKind::Dynamic, DVec3::ZERO));
    input
        .spawn_bodies
        .push(body(bone_a, BodyKind::Kinematic, DVec3::ZERO));
    input.bone_owners.push((bone_a, actor_a));

    // Overlapping actor_b & bone_b at X=10; test actor_a querying at X=10 hits bone_b,
    // and Rapier collides actor_a with bone_b if overlapping.
    input
        .spawn_bodies
        .push(body(actor_b, BodyKind::Kinematic, DVec3::X * 10.));
    input
        .spawn_bodies
        .push(body(bone_b, BodyKind::Dynamic, DVec3::X * 10.));
    input.bone_owners.push((bone_b, actor_b));

    // Filtered wall (LAYER_GHOST) vs allowed wall (LAYER_SOLID) at X=20 / X=30.
    input
        .spawn_bodies
        .push(body(wall_filtered, BodyKind::Static, DVec3::X * 20.));
    input
        .spawn_bodies
        .push(body(wall_allowed, BodyKind::Static, DVec3::X * 30.));

    input
        .collision_filters
        .push((actor_a, LAYER_PLAYER, LAYER_PLAYER | LAYER_SOLID));
    input
        .collision_filters
        .push((bone_b, LAYER_SOLID, LAYER_PLAYER | LAYER_SOLID));
    input
        .collision_filters
        .push((wall_filtered, LAYER_GHOST, LAYER_GHOST));
    input
        .collision_filters
        .push((wall_allowed, LAYER_SOLID, LAYER_PLAYER | LAYER_SOLID));

    let mut qw = QueryWorld::default();
    qw.sync_inputs(&input, 1);
    let mut rapier = RapierBackend::new();
    let mut out = PhysicsOutputBuffer::default();
    rapier.advance(&input, 1. / 60., 2);
    rapier.write_outputs(&mut out);

    // 1. Own bone vs own actor: no contact in Rapier, no hit in QueryWorld.
    assert!(
        !out.contacts
            .iter()
            .any(|c| (c.entity_a == actor_a && c.entity_b == bone_a)
                || (c.entity_a == bone_a && c.entity_b == actor_a)),
        "Rapier must ignore own bone vs own actor"
    );
    assert!(
        !out.contacts
            .iter()
            .any(|c| (c.entity_a == actor_b && c.entity_b == bone_b)
                || (c.entity_a == bone_b && c.entity_b == actor_b)),
        "Rapier must ignore own bone vs own actor_b"
    );
    let q = qw.view();
    assert_eq!(
        q.raycast_down(DVec3::Y * 2., 4., Some(actor_a)),
        None,
        "QueryWorld must ignore own bone"
    );
    // Bone querying also ignores its own owning actor.
    assert_eq!(
        q.raycast_down(DVec3::Y * 2., 4., Some(bone_a)),
        None,
        "QueryWorld must ignore bone's own actor"
    );

    // 2. Cross-actor bone vs capsule: collides in BOTH QueryWorld and Rapier!
    let cross_hit = q
        .raycast_down(DVec3::new(10., 2., 0.), 4., Some(actor_a))
        .expect("actor_a must hit actor_b's bone in QueryWorld");
    assert!(cross_hit.hit_entity == Some(bone_b) || cross_hit.hit_entity == Some(actor_b));

    let mut cross_in = PhysicsInputBuffer::default();
    cross_in.teleports.push((actor_a, DVec3::X * 10.));
    rapier.advance(&cross_in, 1. / 60., 2);
    out.clear();
    rapier.write_outputs(&mut out);
    assert!(
        out.contacts
            .iter()
            .any(|c| (c.entity_a == actor_a && c.entity_b == bone_b)
                || (c.entity_a == bone_b && c.entity_b == actor_a)),
        "Rapier must allow actor_a to collide with actor_b's bone"
    );

    // 3. Collision group masks: LAYER_PLAYER ignores LAYER_GHOST wall, hits LAYER_SOLID wall
    //    in BOTH QueryWorld and Rapier!
    assert_eq!(
        q.raycast_down(DVec3::new(20., 2., 0.), 4., Some(actor_a)),
        None,
        "QueryWorld must honor collision_filters for actor_a against LAYER_GHOST"
    );
    assert_eq!(
        q.raycast_down(DVec3::new(30., 2., 0.), 4., Some(actor_a))
            .and_then(|h| h.hit_entity),
        Some(wall_allowed),
        "QueryWorld must hit LAYER_SOLID wall"
    );
    // Explicit QueryFilter override works without an entity ignore handle.
    let ghost_filter = QueryFilter::all().with_groups(LAYER_GHOST, LAYER_GHOST);
    assert_eq!(
        q.raycast_filtered(DVec3::new(20., 2., 0.), Vec3::NEG_Y, 4., ghost_filter)
            .and_then(|h| h.hit_entity),
        Some(wall_filtered)
    );

    let mut ghost_in = PhysicsInputBuffer::default();
    ghost_in.teleports.push((actor_a, DVec3::X * 20.));
    rapier.advance(&ghost_in, 1. / 60., 2);
    out.clear();
    rapier.write_outputs(&mut out);
    assert!(
        !out.contacts
            .iter()
            .any(|c| c.entity_a == wall_filtered || c.entity_b == wall_filtered),
        "Rapier must not collide actor_a with LAYER_GHOST wall"
    );

    let mut solid_in = PhysicsInputBuffer::default();
    solid_in.teleports.push((actor_a, DVec3::X * 30.));
    rapier.advance(&solid_in, 1. / 60., 2);
    out.clear();
    rapier.write_outputs(&mut out);
    assert!(
        out.contacts
            .iter()
            .any(|c| c.entity_a == wall_allowed || c.entity_b == wall_allowed),
        "Rapier must collide actor_a with LAYER_SOLID wall"
    );
}

#[test]
fn dynamic_updates_do_not_dirty_static_partition() {
    let mut w = QueryWorld::default();
    let st = EntityId::new(1, 1);
    let dyn_id = EntityId::new(2, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(st, BodyKind::Static, DVec3::ZERO));
    input
        .spawn_bodies
        .push(body(dyn_id, BodyKind::Dynamic, DVec3::X * 5.));
    w.sync_inputs(&input, 1);
    assert!(!w.statics.dirty && !w.dynamics.dirty);

    let mut out = PhysicsOutputBuffer::default();
    out.bodies.push(crate::DynamicBodySample {
        entity: dyn_id,
        position: DVec3::X * 8.,
        rotation: Quat::IDENTITY,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
        prev_position: DVec3::X * 8.,
        prev_rotation: Quat::IDENTITY,
    });
    w.sync_dynamics(&out);
    assert!(!w.statics.dirty && !w.dynamics.dirty);
    assert_eq!(down(w.view(), DVec3::X * 8.), Some(dyn_id));
    assert_eq!(down(w.view(), DVec3::ZERO), Some(st));
}

#[test]
fn lwc_origin_quantizes_3d_without_rebalancing_static_qbvh_on_128m_crossings() {
    let mut w = QueryWorld::default();
    let floor = EntityId::new(41, 1);
    let dyn_id = EntityId::new(42, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(floor, BodyKind::Static, DVec3::ZERO));
    input
        .spawn_bodies
        .push(body(dyn_id, BodyKind::Dynamic, DVec3::Y * 10.));
    w.sync_inputs(&input, 1);
    let static_rebalances_before = w.statics.rebalance_count;
    assert_eq!(w.origin(), DVec3::ZERO);
    assert_eq!(w.static_origin(), DVec3::ZERO);

    // Move viewer vertically > 256 m (elevator / skyscraper) -> 3D dynamic origin rebases in Y,
    // while `static_origin` stays put and `statics` QBVH suffers ZERO rebalances!
    input.clear();
    input.viewer_origin = Some(DVec3::new(384.0, 512.0, -256.0));
    w.sync_inputs(&input, 1);
    assert_eq!(w.origin(), DVec3::new(384.0, 512.0, -256.0));
    assert_eq!(w.static_origin(), DVec3::ZERO);
    assert_eq!(w.statics.rebalance_count, static_rebalances_before);

    // Queries against BOTH partitions still return exact world hits despite split origins!
    assert_eq!(down(w.view(), DVec3::ZERO), Some(floor));
    assert_eq!(down(w.view(), DVec3::Y * 10.), Some(dyn_id));
    let hit = w
        .view()
        .sweep_sphere(DVec3::new(-2.0, 0.0, 0.0), 0.25, Vec3::X * 4.0, None)
        .expect("static sweep hit across split origins");
    assert_eq!(hit.hit_entity, Some(floor));
    assert!((hit.point.x - (-0.5)).abs() < 0.02);
}

#[test]
fn fast_dynamic_bodies_extrapolate_substep_poses_from_velocity() {
    let mut w = QueryWorld::default();
    let ball = EntityId::new(50, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(ball, BodyKind::Dynamic, DVec3::ZERO));
    w.sync_inputs(&input, 2);

    // Ball moving at +60 m/s along X -> 1.0 m per 60 Hz substep!
    let mut out = PhysicsOutputBuffer::default();
    out.bodies.push(crate::DynamicBodySample {
        entity: ball,
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        linear_velocity: Vec3::new(60.0, 0.0, 0.0),
        angular_velocity: Vec3::ZERO,
        prev_position: DVec3::ZERO,
        prev_rotation: Quat::IDENTITY,
    });
    w.sync_dynamics(&out);

    // Substep 0 predicts X = 1.0 m; Substep 1 predicts X = 2.0 m.
    assert_eq!(down(w.view().at_substep(0), DVec3::X * 1.0), Some(ball));
    assert_eq!(down(w.view().at_substep(1), DVec3::X * 2.0), Some(ball));
    assert_eq!(down(w.view().at_substep(1), DVec3::ZERO), None);
}

#[test]
fn staged_snapshot_and_teleport_discard_predicted_rotation() {
    let mut world = QueryWorld::default();
    let id = EntityId::new(77, 1);
    let mut input = PhysicsInputBuffer::default();
    let mut plank = body(id, BodyKind::Dynamic, DVec3::ZERO);
    plank.shape = PhysicsShape::cuboid([2., 0.2, 0.2]);
    input.spawn_bodies.push(plank);
    world.sync_inputs(&input, 1);

    let new_position = DVec3::Z * 8.;
    let mut output = PhysicsOutputBuffer::default();
    output.bodies.push(crate::DynamicBodySample {
        entity: id,
        position: new_position,
        rotation: Quat::IDENTITY,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::Y * 45.,
        prev_position: DVec3::ZERO,
        prev_rotation: Quat::IDENTITY,
    });
    world.sync_dynamics_staged(&output);
    assert_eq!(down(world.view(), DVec3::X), Some(id));
    input.clear();
    world.sync_inputs(&input, 0);
    assert_eq!(down(world.view(), DVec3::X), None);
    assert_eq!(down(world.view(), new_position + DVec3::X), Some(id));

    // The plank would turn almost a quarter revolution over two steps. A teleport
    // cancels that prediction and leaves the long axis pointing along X throughout.
    let destination = DVec3::X * 12.;
    input.teleports.push((id, destination));
    world.sync_inputs(&input, 2);
    for step in 0..2 {
        let view = world.view().at_substep(step);
        assert_eq!(down(view, destination + DVec3::X), Some(id));
        assert_eq!(down(view, destination + DVec3::Z), None);
        assert_eq!(view.support_delta(id, destination), Some((DVec3::ZERO, 0.)));
    }
}

#[test]
fn kinematic_support_delta_carries_translation_and_rotation_per_substep() {
    let mut w = QueryWorld::default();
    let plat = EntityId::new(60, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(plat, BodyKind::Kinematic, DVec3::ZERO));
    w.sync_inputs(&input, 1);

    // Move platform +2 m in X and rotate +0.4 rad around Y across 2 substeps.
    input.clear();
    input
        .pose_targets
        .push((plat, DVec3::new(2.0, 0.0, 0.0), Quat::from_rotation_y(0.4)));
    w.sync_inputs(&input, 2);

    let (d0, y0) = w
        .view()
        .at_substep(0)
        .support_delta(plat, DVec3::new(0.0, 0.5, 0.0))
        .expect("substep 0 support delta");
    assert!((d0.x - 1.0).abs() < 1e-4);
    assert!((y0 - 0.2).abs() < 1e-4);

    let (d1, y1) = w
        .view()
        .at_substep(1)
        .support_delta(plat, DVec3::new(1.0, 0.5, 0.0))
        .expect("substep 1 support delta");
    assert!((d1.x - 1.0).abs() < 1e-4);
    assert!((y1 - 0.2).abs() < 1e-4);

    // Next frame platform stops -> delta is zero.
    input.clear();
    w.sync_inputs(&input, 1);
    let (d_idle, y_idle) = w
        .view()
        .support_delta(plat, DVec3::new(2.0, 0.5, 0.0))
        .expect("idle support delta");
    assert!(d_idle.length() < 1e-6 && y_idle.abs() < 1e-6);
}
