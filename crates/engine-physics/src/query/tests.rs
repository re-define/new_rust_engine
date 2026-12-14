use super::*;
use crate::{PhysicsBackend, PhysicsBodySpawn, PhysicsThread};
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
        out.dynamic_transforms
            .push((e, DVec3::X * x, Quat::IDENTITY, Vec3::ZERO));
        out.previous_dynamic.push((DVec3::ZERO, Quat::IDENTITY));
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
