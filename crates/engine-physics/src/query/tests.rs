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
fn dynamic_sample(
    entity: EntityId,
    position: DVec3,
    linear_velocity: Vec3,
    angular_velocity: Vec3,
) -> crate::DynamicBodySample {
    crate::DynamicBodySample {
        entity,
        position,
        rotation: Quat::IDENTITY,
        linear_velocity,
        angular_velocity,
        prev_position: DVec3::ZERO,
        prev_rotation: Quat::IDENTITY,
    }
}

#[test]
fn streaming_reuses_tree_storage_without_losing_the_resident_floor() {
    let mut w = QueryWorld::default();
    let anchor = EntityId::new(17, 1);
    let mut input = PhysicsInputBuffer::default();
    input
        .spawn_bodies
        .push(body(anchor, BodyKind::Static, DVec3::ZERO));
    w.sync_inputs(&input, 1);
    for generation in 1..=10_000 {
        let id = EntityId::new(42, generation);
        let position = DVec3::X * f64::from(4 + generation % 16);
        input.clear();
        // Alternate small deltas with batches spanning several leaves.
        let count = if generation % 5 == 0 { 8 } else { 1 };
        for offset in 0..count {
            input.spawn_bodies.push(body(
                EntityId::new(id.index + offset, generation),
                BodyKind::Static,
                position + DVec3::Z * (f64::from(offset) * 2.),
            ));
        }
        w.sync_inputs(&input, 1);
        assert_eq!(down(w.view(), position), Some(id));
        input.clear();
        input
            .remove_bodies
            .extend((0..count).map(|offset| EntityId::new(id.index + offset, generation)));
        w.sync_inputs(&input, 1);
        assert_eq!(down(w.view(), position), None);
        if generation % 97 == 0 {
            let floor = w
                .view()
                .sweep_sphere(DVec3::Y * 3., 0.25, -Vec3::Y * 5., None)
                .unwrap();
            assert_eq!(floor.hit_entity, Some(anchor));
            assert!(
                w.statics.tree.raw_nodes().len() <= 64,
                "unreachable QBVH nodes grew across {generation} visits"
            );
        }
    }
    input.clear();
    input.remove_bodies.push(anchor);
    w.sync_inputs(&input, 1);
    assert!(w.statics.tree.raw_nodes().is_empty());
    assert!(w.statics.tree.raw_proxies().is_empty());
    assert_eq!(down(w.view(), DVec3::ZERO), None);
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
        // Kinematic platform carries both translation (+3 m/step) and Y rotation (+0.4 rad/step).
        let (delta, yaw) = q
            .support_delta(id, DVec3::new(3. * f64::from(step), 0.5, 0.))
            .expect("moving platform support delta");
        assert!((delta.x - 3.0).abs() < 1e-4, "step {step} delta {delta:?}");
        assert!((yaw - 0.4).abs() < 1e-4, "step {step} yaw {yaw}");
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
    let (d_idle, y_idle) = w
        .view()
        .support_delta(id, DVec3::new(9.0, 0.5, 0.0))
        .expect("idle support delta");
    assert!(d_idle.length() < 1e-6 && y_idle.abs() < 1e-6);

    // Churn enough remote bodies to compact this partition while the platform moves.
    input.clear();
    for i in 100..228 {
        input.spawn_bodies.push(body(
            EntityId::new(i, 1),
            BodyKind::Kinematic,
            DVec3::Z * f64::from(i),
        ));
    }
    w.sync_inputs(&input, 0);
    input.clear();
    input
        .remove_bodies
        .extend((100..228).map(|i| EntityId::new(i, 1)));
    input
        .pose_targets
        .push((id, DVec3::X * 21., Quat::IDENTITY));
    w.sync_inputs(&input, 3);
    assert_eq!(w.dynamics.tree.raw_proxies().len(), 3);
    for step in 0..3 {
        let query = w.view().at_substep(step);
        let p = DVec3::X * (13. + f64::from(step) * 4.);
        assert_eq!(down(query, p), Some(id));
        assert_eq!(down(query, DVec3::Z * 120.), None);
    }
}

#[test]
fn replacement_platform_targets_keep_the_frame_start_and_other_platform_samples() {
    let platform = EntityId::new(24, 1);
    let other = EntityId::new(25, 1);
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend([
        body(platform, BodyKind::Kinematic, DVec3::ZERO),
        body(other, BodyKind::Kinematic, DVec3::Z * 6.),
    ]);
    input.pose_targets.extend([
        (platform, DVec3::X * 30., Quat::from_rotation_y(1.5)),
        (other, DVec3::Z * 12., Quat::IDENTITY),
        (platform, DVec3::X * 9., Quat::IDENTITY),
    ]);
    for steps in [3, 1] {
        let mut world = QueryWorld::default();
        world.sync_inputs(&input, steps);
        let dx = DVec3::X * (9. / f64::from(steps));
        for step in 0..steps {
            let q = world.view().at_substep(step);
            let start = dx * f64::from(step);
            assert_eq!(down(q, start + dx), Some(platform));
            assert_eq!(q.support_delta(platform, start), Some((dx, 0.)));
            let z = 6. + 6. * f64::from(step + 1) / f64::from(steps);
            assert_eq!(down(q, DVec3::Z * z), Some(other));
        }
        assert_eq!(world.samples.len(), 2 * (steps - 1) as usize);
    }
}

#[test]
fn dynamics_only_import_the_completed_gameplay_pose_without_dirtying_statics() {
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
    assert!(!w.statics.dirty && !w.dynamics.dirty);
    let static_state = (w.statics.rebalance_count, w.statics.edits_since_rebalance);
    let mut out = PhysicsOutputBuffer::default();
    for (e, x) in [(id, 6.), (stale, 9.), (floor, 12.)] {
        out.bodies
            .push(dynamic_sample(e, DVec3::X * x, Vec3::ZERO, Vec3::ZERO));
    }
    w.sync_dynamics(&out);
    assert!(!w.statics.dirty && !w.dynamics.dirty);
    assert_eq!(
        (w.statics.rebalance_count, w.statics.edits_since_rebalance),
        static_state
    );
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
    input.spawn_bodies.extend([
        // Overlapping actor_a & its own bone_a -> MUST be excluded in both Rapier and QueryWorld.
        body(actor_a, BodyKind::Dynamic, DVec3::ZERO),
        body(bone_a, BodyKind::Kinematic, DVec3::ZERO),
        // Overlapping actor_b & bone_b at X=10 -> cross-actor hits allowed in both.
        body(actor_b, BodyKind::Kinematic, DVec3::X * 10.),
        body(bone_b, BodyKind::Dynamic, DVec3::X * 10.),
        // Filtered wall (LAYER_GHOST) vs allowed wall (LAYER_SOLID) at X=20 / X=30.
        body(wall_filtered, BodyKind::Static, DVec3::X * 20.),
        body(wall_allowed, BodyKind::Static, DVec3::X * 30.),
    ]);
    input
        .bone_owners
        .extend([(bone_a, actor_a), (bone_b, actor_b)]);
    input.collision_filters.extend([
        (actor_a, LAYER_PLAYER, LAYER_PLAYER | LAYER_SOLID),
        (bone_b, LAYER_SOLID, LAYER_PLAYER | LAYER_SOLID),
        (wall_filtered, LAYER_GHOST, LAYER_GHOST),
        (wall_allowed, LAYER_SOLID, LAYER_PLAYER | LAYER_SOLID),
    ]);

    let mut qw = QueryWorld::default();
    qw.sync_inputs(&input, 1);
    let mut rapier = RapierBackend::new();
    let mut out = PhysicsOutputBuffer::default();
    rapier.advance(&input, 1. / 60., 2);
    rapier.write_outputs(&mut out);

    let has_contact = |out: &PhysicsOutputBuffer, a: EntityId, b: EntityId| {
        out.contacts
            .iter()
            .any(|c| (c.entity_a == a && c.entity_b == b) || (c.entity_a == b && c.entity_b == a))
    };
    let touches = |out: &PhysicsOutputBuffer, e: EntityId| {
        out.contacts
            .iter()
            .any(|c| c.entity_a == e || c.entity_b == e)
    };
    let step_actor_at = |rapier: &mut RapierBackend, out: &mut PhysicsOutputBuffer, x: f64| {
        let mut teleport = PhysicsInputBuffer::default();
        teleport.teleports.push((actor_a, DVec3::X * x));
        rapier.advance(&teleport, 1. / 60., 2);
        out.clear();
        rapier.write_outputs(out);
    };

    // 1. Own bone vs own actor: no contact in Rapier, no hit in QueryWorld.
    assert!(
        !has_contact(&out, actor_a, bone_a),
        "Rapier must ignore own bone vs own actor"
    );
    assert!(
        !has_contact(&out, actor_b, bone_b),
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

    step_actor_at(&mut rapier, &mut out, 10.);
    assert!(
        has_contact(&out, actor_a, bone_b),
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

    step_actor_at(&mut rapier, &mut out, 20.);
    assert!(
        !touches(&out, wall_filtered),
        "Rapier must not collide actor_a with LAYER_GHOST wall"
    );

    step_actor_at(&mut rapier, &mut out, 30.);
    assert!(
        touches(&out, wall_allowed),
        "Rapier must collide actor_a with LAYER_SOLID wall"
    );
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
    out.bodies.push(dynamic_sample(
        ball,
        DVec3::ZERO,
        Vec3::new(60.0, 0.0, 0.0),
        Vec3::ZERO,
    ));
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
    output
        .bodies
        .push(dynamic_sample(id, new_position, Vec3::ZERO, Vec3::Y * 45.));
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
fn exact_cuboid_capsule_cast_and_walkable_filter_are_accurate_on_wide_slabs_and_ramps() {
    let asphalt = EntityId::new(800, 1);
    let sidewalk = EntityId::new(801, 1);
    let ramp = EntityId::new(802, 1);
    let actor_a = EntityId::new(810, 1);
    let actor_b = EntityId::new(811, 1);

    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend([
        // Wide 640 m asphalt slab under a 42.84 m raised sidewalk (exact Afterlight layout).
        PhysicsBodySpawn {
            shape: PhysicsShape::cuboid([640.0, 0.25, 640.0]),
            ..body(asphalt, BodyKind::Static, DVec3::new(0.0, -0.25, 0.0))
        },
        PhysicsBodySpawn {
            shape: PhysicsShape::cuboid([42.84, 0.0805, 42.84]),
            ..body(sidewalk, BodyKind::Static, DVec3::new(48.0, 0.0805, 12.0))
        },
        // 30-degree tilted ramp far from the sidewalk.
        PhysicsBodySpawn {
            rotation: Quat::from_rotation_z(30.0f32.to_radians()),
            shape: PhysicsShape::cuboid([12.0, 0.10, 4.0]),
            ..body(ramp, BodyKind::Static, DVec3::new(-40.0, 1.0, 0.0))
        },
        // Passing character capsule marked non-walkable right at the sidewalk probe point.
        PhysicsBodySpawn {
            shape: PhysicsShape::capsule_y(0.45, 0.34),
            ..body(
                actor_b,
                BodyKind::Kinematic,
                DVec3::new(8.12, 0.161 + 0.79, 0.0),
            )
        },
    ]);
    input.non_walkable.push(actor_b);

    let mut world = QueryWorld::default();
    world.sync_inputs(&input, 1);
    let view = world.view();
    assert!(!view.can_step_up(actor_b));
    assert!(view.can_step_up(sidewalk));

    // Downward capsule sweep across 50 positions on the 42.84 m slab over the 640 m asphalt:
    // exact distance to `target_distance = 0.005 m` from `0.010 m` hover is strictly `0.005 m`.
    let floor_filter = QueryFilter::ignoring(Some(actor_a)).walkable_only();
    let sweep_dist = 0.315f32;
    for i in 0..50 {
        let z = i as f64 * 0.037 - 1.0;
        let origin = DVec3::new(8.12, 0.161 + 0.45 + 0.34 + 0.01, z);
        let hit = view
            .sweep_capsule_filtered(origin, 0.45, 0.34, -Vec3::Y * sweep_dist, floor_filter)
            .expect("sidewalk hit");
        assert_eq!(hit.hit_entity, Some(sidewalk));
        let dist = hit.toi * sweep_dist;
        assert!(
            (dist - 0.005).abs() < 1e-4,
            "wide-slab sweep distance jitter at z={z}: {dist:.6} (expected 0.005)"
        );
        assert!((hit.point.y - 0.161).abs() < 1e-4);
    }

    // `support()` rejects solid-interior `started_penetrating` hits, while `support_filtered`
    // with `walkable_only` ignores `actor_b` and returns the true sidewalk underneath.
    let feet = DVec3::new(8.12, 0.161, 0.0);
    assert!(view.support(feet, 0.28, 0.35, actor_a).is_none());
    let floor = view
        .support_filtered(feet, 0.28, 0.35, floor_filter)
        .expect("walkable sidewalk underneath overlapping character");
    assert_eq!(floor.hit_entity, Some(sidewalk));
    assert!((floor.point.y - 0.161).abs() < 1e-4);

    // Tilted 30-degree cuboid vs vertical capsule returns exact sloped surface contact & normal.
    let ramp_hit = view
        .sweep_capsule(
            DVec3::new(-40.0, 3.0, 0.0),
            0.45,
            0.34,
            -Vec3::Y * 3.0,
            None,
        )
        .expect("tilted ramp hit");
    assert_eq!(ramp_hit.hit_entity, Some(ramp));
    let expected_ny = 30.0f32.to_radians().cos();
    assert!(
        (ramp_hit.normal.y - expected_ny).abs() < 1e-3,
        "expected tilted ramp normal.y={expected_ny}, got {:?}",
        ramp_hit.normal
    );
}
