use super::*;
use crate::JointLink;
use crate::geometry::na_to_quat;
use engine_assets::ColliderShape;
use engine_core::time::FIXED_DT;

fn sphere(id: u32, kind: BodyKind, position: DVec3) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity: EntityId::new(id, 1),
        kind,
        position,
        rotation: Quat::IDENTITY,
        shape: ColliderShape::Sphere { radius: 0.08 }.into(),
        mass: 1.,
        friction: 0.,
        restitution: 0.8,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}

#[test]
fn a_removed_trigger_cannot_kick_a_body_after_the_same_entity_returns() {
    use crate::{PhysicsSceneQuery, QueryWorld};

    let mut backend = RapierBackend::new();
    let mut queries = QueryWorld::default();
    let floor = sphere(1, BodyKind::Static, DVec3::ZERO);
    let id = floor.entity;
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.push(floor.clone());
    input.trigger_zones.push((id, Vec3::Y * 8.));
    queries.sync_inputs(&input, 0);
    backend.advance(&input, FIXED_DT, 0);
    assert_eq!(queries.view().surface_impulse(id), Some(Vec3::Y * 8.));

    input.clear();
    input.remove_bodies.push(id);
    input.trigger_zones.push((id, Vec3::Y * 12.));
    queries.sync_inputs(&input, 0);
    backend.advance(&input, FIXED_DT, 0);
    input.clear();
    input
        .spawn_bodies
        .extend([floor, sphere(2, BodyKind::Dynamic, DVec3::Y * 0.15)]);
    queries.sync_inputs(&input, 1);
    backend.advance(&input, FIXED_DT, 1);
    let mut output = PhysicsOutputBuffer::default();
    backend.write_outputs(&mut output);
    assert_eq!(queries.view().surface_impulse(id), None);
    assert!(!output.contacts.is_empty());
    assert!(
        output.trigger_events.is_empty(),
        "{:?}",
        output.trigger_events
    );
}

#[test]
fn settling_is_reported_once_per_sleep_and_resets_on_recreation() {
    let mut backend = RapierBackend::new();
    let mut input = PhysicsInputBuffer::default();
    let mut output = PhysicsOutputBuffer::default();
    let body = sphere(2, BodyKind::Dynamic, DVec3::Y);
    let id = body.entity;
    input.spawn_bodies.push(body);
    backend.advance(&input, FIXED_DT, 1);
    let rb = backend.entity_map[&id].rb;
    for _ in 0..2 {
        backend.bodies[rb].wake_up(true);
        backend.write_outputs(&mut output);
        assert_eq!(output.bodies.len(), 1);
        backend.bodies[rb].sleep();
        backend.write_outputs(&mut output);
        let [sample] = output.bodies.as_slice() else {
            panic!("missing settled pose");
        };
        assert_eq!(sample.position, sample.prev_position);
        backend.write_outputs(&mut output);
        assert!(output.bodies.is_empty());
    }
    input.remove_bodies.push(id);
    input.spawn_bodies[0].position = DVec3::X * 10.;
    backend.advance(&input, FIXED_DT, 0);
    backend.bodies[backend.entity_map[&id].rb].sleep();
    backend.write_outputs(&mut output);
    assert_eq!(output.bodies.len(), 1);
    assert_eq!(output.bodies[0].position, DVec3::X * 10.);
}

#[test]
fn moving_joint_velocity_is_independent_of_distance_and_rebasing() {
    let mut backend = RapierBackend::new();
    let mut input = PhysicsInputBuffer::default();
    let start = DVec3::new(0., 1., 200.);
    let parent = sphere(1, BodyKind::Kinematic, start);
    let child = sphere(2, BodyKind::Dynamic, start - 0.28 * DVec3::Y);
    let (a, b) = (parent.entity, child.entity);
    input.spawn_bodies.extend([parent, child]);
    input.joints.push((
        b,
        JointLink {
            parent: a,
            parent_anchor: -0.28 * Vec3::Y,
            child_anchor: Vec3::ZERO,
            angular_limit: None,
        },
    ));
    backend.advance(&input, FIXED_DT, 1);
    for frame in 1..=480 {
        input.clear();
        let t = frame as f32 * 2. * FIXED_DT;
        let target = start + DVec3::Z * (5.2 * t as f64);
        input.viewer_origin = Some(target);
        input
            .pose_targets
            .push((a, target, Quat::from_rotation_x(0.6 * (7. * t).sin())));
        backend.advance(&input, FIXED_DT, 2);
        let parent = &backend.bodies[backend.entity_map[&a].rb];
        let child = &backend.bodies[backend.entity_map[&b].rb];
        let anchor = parent.position() * point![0., -0.28, 0.];
        let speed = parent.velocity_at_point(&anchor).norm();
        // 5.2 m/s translation + at most 0.28 m * 4.2 rad/s of swing.
        assert!(speed < 6.5, "frame {frame}: {speed} m/s");
        assert!(child.linvel().norm() < 7.);
        assert!((anchor.coords - child.translation()).norm() < 0.001);
    }
    assert_ne!(backend.physics_origin(), DVec3::ZERO);
}

#[test]
fn rebound_reports_incoming_speed_and_solved_impulse() {
    let mut backend = RapierBackend::new();
    let wall = sphere(1, BodyKind::Kinematic, DVec3::ZERO);
    let mut ball = sphere(2, BodyKind::Dynamic, DVec3::X * 0.20);
    ball.linear_velocity = -Vec3::X * 3.;
    let id = ball.entity;
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend([wall, ball]);
    backend.advance(&input, FIXED_DT, 3);
    let hit = backend
        .last_contacts
        .iter()
        .find(|c| c.impulse > 2.)
        .unwrap();
    let source = usize::from(hit.entity_b == id);
    assert!((hit.normal_speeds[source] - 3.).abs() < 0.05);
    assert_eq!(hit.normal_speeds[1 - source], 0.);
    assert!(backend.bodies[backend.entity_map[&id].rb].linvel().x > 0.);
}

#[test]
fn zero_stiffness_and_damping_drive_swings_freely_and_negative_w_converges() {
    let mut backend = RapierBackend::new();
    let a = EntityId::new(1, 1);
    let b = EntityId::new(2, 1);
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend([
        sphere(1, BodyKind::Kinematic, DVec3::new(0., 2., 0.)),
        sphere(2, BodyKind::Dynamic, DVec3::new(0., 1.5, 0.)),
    ]);
    input.joints.push((
        b,
        JointLink {
            parent: a,
            parent_anchor: Vec3::new(0., -0.5, 0.),
            child_anchor: Vec3::ZERO,
            angular_limit: None,
        },
    ));
    // Zero stiffness/damping must disable angular motors so angular impulse spins freely.
    input.drives.push(crate::JointDrive {
        child: b,
        relative_rotation: Quat::IDENTITY,
        stiffness: 0.0,
        damping: 0.0,
    });
    backend.advance(&input, FIXED_DT, 1);
    backend.bodies[backend.entity_map[&b].rb].set_angvel(vector![0., 5., 0.], true);
    input.clear();
    input.drives.push(crate::JointDrive {
        child: b,
        relative_rotation: Quat::IDENTITY,
        stiffness: 0.0,
        damping: 0.0,
    });
    backend.advance(&input, FIXED_DT, 4);
    assert!(
        backend.bodies[backend.entity_map[&b].rb].angvel().y > 3.5,
        "zero stiffness/damping motor must not lock angular velocity"
    );

    // Negative-w target quaternion (-q represents the same small rotation as +q).
    let target = -Quat::from_rotation_x(0.35);
    assert!(target.w < 0.0);
    for _ in 0..40 {
        input.clear();
        input.drives.push(crate::JointDrive {
            child: b,
            relative_rotation: target,
            stiffness: 180.0,
            damping: 18.0,
        });
        backend.advance(&input, FIXED_DT, 1);
    }
    let actual = na_to_quat(
        &backend.bodies[backend.entity_map[&b].rb]
            .position()
            .rotation,
    );
    assert!(
        actual.angle_between(Quat::from_rotation_x(0.35)) < 0.12,
        "negative-w target should converge near +0.35 rad, got angle_err={}",
        actual.angle_between(Quat::from_rotation_x(0.35))
    );
}

#[test]
fn sibling_bones_do_not_self_collide() {
    let mut backend = RapierBackend::new();
    let owner = EntityId::new(10, 1);
    let bone_a = EntityId::new(11, 1);
    let bone_b = EntityId::new(12, 1);
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend([
        sphere(11, BodyKind::Dynamic, DVec3::ZERO),
        sphere(12, BodyKind::Dynamic, DVec3::new(0.05, 0., 0.)),
    ]);
    input.bone_owners.extend([(bone_a, owner), (bone_b, owner)]);
    backend.advance(&input, FIXED_DT, 3);
    assert!(
        backend.last_contacts.is_empty(),
        "sibling bones of the same owner must not generate self-contacts"
    );
}
