use super::*;
use crate::backend::{BodyKind, PhysicsBodySpawn};
use crate::rapier_backend::RapierBackend;
use crate::{PhysicsSceneQuery, QueryWorld};
use engine_assets::ColliderShape;
use engine_core::{
    EntityId,
    time::{EngineClock, FrameInput},
};
use glam::{DVec3, Quat, Vec3};

fn spawn(
    entity: EntityId,
    kind: BodyKind,
    position: DVec3,
    shape: ColliderShape,
    (mass, friction, restitution): (f32, f32, f32),
) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity,
        kind,
        position,
        rotation: Quat::IDENTITY,
        shape: shape.into(),
        mass,
        friction,
        restitution,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}

#[test]
fn interpolation_uses_final_substep_and_resets_on_teleport() {
    let mut clock = EngineClock::default();
    let mut phys = PhysicsThread::spawn(RapierBackend::new()).unwrap();
    let actor = EntityId::new(88, 1);
    let mut input = PhysicsInputBuffer::default();
    let mut actor_body = spawn(
        actor,
        BodyKind::Dynamic,
        DVec3::ZERO,
        ColliderShape::Sphere { radius: 0.3 },
        (1., 0.5, 0.),
    );
    actor_body.linear_velocity = Vec3::X * 6.;
    actor_body.angular_velocity = Vec3::Y;
    input.spawn_bodies.push(actor_body);
    phys.submit_step(input, clock.advance(FrameInput::offline(24).unwrap()))
        .unwrap();
    assert!(
        phys.submit_step(PhysicsInputBuffer::default(), clock.current())
            .is_err()
    );
    let out = phys.collect_previous_output().unwrap().unwrap();
    assert_eq!(out.stamp.steps, clock.current().steps);
    assert_eq!(out.stamp.submission_frame, 1);
    assert_eq!(out.stamp.steps.count, 2);
    let current = out.bodies[0].position;
    let previous = out.bodies[0].prev_position;
    assert!(previous.x > 0.09 && previous.x < 0.11);
    assert!((out.display_pose(0).0 - previous.lerp(current, 0.5)).length() < 1e-5);
    let mut input = PhysicsInputBuffer::default();
    let reset = DVec3::X * 1024.;
    input.viewer_origin = Some(reset);
    input.teleports.push((actor, reset));
    phys.submit_step(input, clock.advance(FrameInput::WARMUP))
        .unwrap();
    let new = phys.collect_previous_output().unwrap().unwrap();
    assert_eq!(new.stamp.submission_frame, 2);
    assert_eq!(new.stamp.steps.last_step, 2);
    assert_eq!(new.display_pose(0).0, reset);
}

#[test]
fn rapier_double_buffered_fall_and_spring_bounce() {
    let mut clock = EngineClock::default();
    let mut phys = PhysicsThread::spawn(RapierBackend::new()).unwrap();
    let floor = EntityId::new(1, 1);
    let ball = EntityId::new(2, 1);

    let mut inputs = PhysicsInputBuffer::default();
    inputs.spawn_bodies.push(spawn(
        floor,
        BodyKind::Static,
        DVec3::new(0.0, -0.5, 0.0),
        ColliderShape::Box {
            half_extents: [20.0, 0.5, 20.0],
        },
        (0.0, 0.5, 0.6),
    ));
    inputs.trigger_zones.push((floor, Vec3::new(0.0, 8.5, 0.0)));
    inputs.spawn_bodies.push(spawn(
        ball,
        BodyKind::Dynamic,
        DVec3::new(0.0, 2.5, 0.0),
        ColliderShape::Sphere { radius: 0.4 },
        (2.0, 0.4, 0.5),
    ));

    let mut hit_spring = false;
    let mut saw_trigger_event = false;
    let mut saw_world_contact = false;
    let mut contacts_seen = 0usize;
    let mut last_pt = DVec3::ZERO;

    for frame in 0..70 {
        let step_in = if frame == 0 {
            std::mem::take(&mut inputs)
        } else {
            PhysicsInputBuffer::default()
        };
        phys.submit_step(step_in, clock.advance(FrameInput::BENCHMARK))
            .unwrap();
        let out = phys.collect_previous_output().unwrap().unwrap();
        for c in &out.contacts {
            contacts_seen += 1;
            last_pt = c.point;
            if c.point.y.abs() < 0.6 {
                saw_world_contact = true;
            }
        }
        if !out.trigger_events.is_empty() {
            saw_trigger_event = true;
            // A fast render frame without a physics step must not replay contacts.
            phys.submit_step(
                PhysicsInputBuffer::default(),
                clock.advance(FrameInput::WARMUP),
            )
            .unwrap();
            let idle = phys.collect_previous_output().unwrap().unwrap();
            assert_eq!(idle.stamp.steps.count, 0);
            assert!(idle.trigger_events.is_empty() && idle.contacts.is_empty());
            assert_eq!(idle.step_ms, 0.0);
        }
        for sample in &out.bodies {
            if sample.entity == ball && frame > 20 && sample.linear_velocity.y > 4.0 {
                hit_spring = true;
            }
        }
        phys.recycle_output(out);
    }
    assert!(
        hit_spring,
        "dynamic body should fall onto spring pad and bounce upward"
    );
    assert!(
        saw_trigger_event,
        "generic trigger impulse event should fire"
    );
    assert!(
        saw_world_contact,
        "contact points must be transformed into world space (contacts_seen={contacts_seen}, last_pt={last_pt:?})"
    );
}

#[test]
fn lwc_floating_origin_and_extended_shapes_work() {
    let mut backend = RapierBackend::new();
    let far_base = DVec3::new(1024.0, 0.0, -2048.0);
    let hf_e = EntityId::new(10, 1);
    let hull_e = EntityId::new(11, 1);
    let tri_e = EntityId::new(12, 1);
    let comp_e = EntityId::new(13, 1);

    let mut inputs = PhysicsInputBuffer {
        viewer_origin: Some(far_base),
        ..Default::default()
    };
    inputs.spawn_bodies.extend([
        spawn(
            hf_e,
            BodyKind::Static,
            far_base,
            ColliderShape::HeightField {
                nrows: 3,
                ncols: 3,
                heights: vec![0.0; 9],
                scale: [40.0, 1.0, 40.0],
            },
            (0.0, 0.6, 0.1),
        ),
        spawn(
            hull_e,
            BodyKind::Dynamic,
            far_base + DVec3::new(0.0, 4.0, 0.0),
            ColliderShape::ConvexHull {
                points: vec![
                    [-0.5, -0.5, -0.5],
                    [0.5, -0.5, -0.5],
                    [0.0, -0.5, 0.5],
                    [0.0, 0.5, 0.0],
                ],
            },
            (3.0, 0.5, 0.2),
        ),
        spawn(
            tri_e,
            BodyKind::Static,
            far_base + DVec3::new(5.0, 0.0, 0.0),
            ColliderShape::TriMesh {
                vertices: vec![[-2.0, 0.0, -2.0], [2.0, 0.0, -2.0], [0.0, 0.0, 2.0]],
                indices: vec![[0, 1, 2]],
            },
            (0.0, 0.5, 0.1),
        ),
        spawn(
            comp_e,
            BodyKind::Dynamic,
            far_base + DVec3::new(-3.0, 3.0, 0.0),
            ColliderShape::Compound {
                parts: vec![
                    (
                        [0.0, 0.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        Box::new(ColliderShape::Box {
                            half_extents: [0.4, 0.4, 0.4],
                        }),
                    ),
                    (
                        [0.0, 0.6, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        Box::new(ColliderShape::Sphere { radius: 0.3 }),
                    ),
                ],
            },
            (2.0, 0.5, 0.2),
        ),
    ]);

    backend.sync_inputs(&inputs);
    assert_eq!(backend.physics_origin(), far_base);
    for _ in 0..30 {
        backend.step(1.0 / 60.0);
    }
    let mut out = PhysicsOutputBuffer::default();
    backend.write_outputs(&mut out);
    assert_eq!(out.physics_origin, far_base);
    let mut queries = QueryWorld::default();
    queries.sync_inputs(&inputs, 0);
    queries.sync_dynamics(&out);
    let q = queries.view();
    let hit = q
        .raycast_down(far_base + DVec3::new(1.0, 5.0, 1.0), 10.0, None)
        .expect("heightfield hit at LWC coordinates");
    assert!((hit.point.x - (far_base.x + 1.0)).abs() < 0.05);
    assert!(hit.point.y.abs() < 0.2);
}
