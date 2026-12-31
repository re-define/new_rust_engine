use super::*;

#[test]
fn fixed_movement_preserves_short_press_and_frame_rate_independent_travel() {
    let run = |fps: u32| {
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        let mut clock = EngineClock::default();
        for i in 0..fps {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::X,
                    jump_pressed: i == 0,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::offline(fps).unwrap()).steps,
            );
            if i == fps / 4 {
                assert!(mover.state.position.y > 0.5);
            }
        }
        mover.state.position
    };
    let reference = run(60);
    for fps in [30, 144] {
        assert!(reference.distance(run(fps)) < 1e-5);
    }
}

#[test]
fn edge_survives_a_zero_step_and_is_consumed_once_across_six_steps() {
    let mut clock = EngineClock::default();
    let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
    let press = MoverInputCmd {
        jump_pressed: true,
        ..Default::default()
    };
    mover.simulate_frame(
        &press,
        None,
        clock.advance(FrameInput::offline(120).unwrap()).steps,
    );
    assert_eq!(mover.state.jumps, 0);
    let plan = clock.advance(FrameInput::offline(10).unwrap()).steps;
    assert_eq!(plan.count, 6);
    mover.simulate_frame(&MoverInputCmd::default(), None, plan);
    assert_eq!((mover.events.jump, mover.state.jumps), (1, 1));
    assert!(mover.display_pose(plan.alpha).unwrap().0.y < mover.state.position.y);
    mover.reset_frame();
    assert!(mover.display_pose(plan.alpha).is_none());
}
#[test]
fn a_hold_cannot_consume_the_second_jump_and_landing_rearms_both() {
    let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
    let mut clock = EngineClock::default();
    let mut step = |down| {
        mover.simulate_frame(
            &MoverInputCmd {
                jump_pressed: down,
                ..Default::default()
            },
            None,
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        (mover.events, mover.state.jumps)
    };
    assert_eq!(step(true).0.jump, 1);
    for _ in 0..12 {
        assert_eq!(step(true).1, 1);
    }
    step(false);
    assert_eq!(step(true).0.jump, 2);
    step(false);
    assert_eq!(step(true).0.jump, 0);
    assert!((0..90).any(|_| step(false).0.landed));
    assert_eq!(step(true).0.jump, 1);
}

#[test]
fn small_capsule_lands_then_loses_support_beyond_the_platform() {
    let floor = static_cuboid(100, -DVec3::Y * 0.25, [1., 0.25, 1.]);
    let id = floor.entity;
    let world = world_with_bodies([floor]);
    let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::Y * 0.02, Quat::IDENTITY);
    mover.capsule_radius = 0.05;
    mover.state.grounded = false;
    mover.state.active_mode = ModeId::FALLING;
    let mut clock = EngineClock::default();
    mover.simulate_frame(
        &MoverInputCmd::default(),
        Some(&world.view()),
        clock.advance(FrameInput::BENCHMARK).steps,
    );
    assert!(mover.events.landed && mover.state.grounded);
    assert_eq!(mover.state.support, Some(id));
    assert!(mover.state.position.y.abs() < 1e-5);

    mover.state.position.x = 1.06;
    mover.simulate_frame(
        &MoverInputCmd::default(),
        Some(&world.view()),
        clock.advance(FrameInput::BENCHMARK).steps,
    );
    assert!(!mover.state.grounded);
    assert_eq!(mover.state.support, None);
    assert_eq!(mover.state.active_mode, ModeId::FALLING);
}

#[test]
fn slow_and_diagonal_walkers_climb_and_descend_narrow_tread_staircase_without_sticking() {
    let mut bodies = vec![
        // Ground floor at y = 0.0
        static_cuboid(100, DVec3::new(0.0, -0.25, 0.0), [25.0, 0.25, 25.0]),
    ];
    // 8-step narrow-tread staircase: tread depth 0.26 m (< capsule_radius 0.34 m!), riser 0.18 m.
    let step_count = 8usize;
    let tread = 0.26f64;
    let riser = 0.18f64;
    let start_x = 1.0f64;
    for s in 0..step_count {
        let top_y = (s + 1) as f64 * riser;
        let x0 = start_x + s as f64 * tread;
        // Extend top landing for 3.0 m so character can turn around and walk back down.
        let width = if s + 1 == step_count { 3.0 } else { tread };
        bodies.push(static_cuboid(
            101 + s as u32,
            DVec3::new(x0 + width * 0.5, top_y * 0.5, 0.0),
            [(width * 0.5) as f32, (top_y * 0.5) as f32, 8.0],
        ));
    }
    // Unclimbable 0.38 m barrier (> max_step_height 0.28 m) at the far end of the top landing
    let top_y = step_count as f64 * riser;
    let barrier_x = start_x + (step_count - 1) as f64 * tread + 2.6;
    bodies.push(static_cuboid(
        130,
        DVec3::new(barrier_x + 0.25, top_y + 0.19, 0.0),
        [0.25, 0.19, 8.0],
    ));
    let world = world_with_bodies(bodies);
    let view = world.view();

    // Test both slow pedestrian speed (0.96 m/s, which previously froze in the 5 mm target_distance
    // band on 0.161 m curbs!) and diagonal 22-degree approach angle.
    for (speed, z_bias) in [(0.96f32, 0.0f32), (1.17f32, 0.40f32), (3.2f32, -0.25f32)] {
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.45;
        mover.max_step_height = 0.28;
        mover.set_speeds(speed, speed * 1.4);
        let dir = Vec3::new(1.0, 0.0, z_bias).normalize();
        let mut clock = EngineClock::default();

        // Ascend all 8 steps up onto the top landing (`y = 1.44 m`).
        for frame in 0..420 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: dir,
                    look_dir: dir,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            assert!(
                mover.state.grounded,
                "lost grounded while ascending stairs at speed={speed} frame={frame} pos={:?}",
                mover.state.position
            );
        }
        assert!(
            (mover.state.position.y - top_y).abs() < 0.02,
            "expected top landing y={top_y} at speed={speed}, got pos={:?}",
            mover.state.position
        );
        assert!(
            mover.state.position.x < barrier_x - 0.25,
            "must NOT climb the 0.38 m > max_step_height barrier (x={}, barrier_x={barrier_x})",
            mover.state.position.x
        );

        // Walk back DOWN all 8 steps to y = 0.0 while remaining grounded on every step.
        let back_dir = Vec3::new(-1.0, 0.0, -z_bias * 0.5).normalize();
        for frame in 0..420 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: back_dir,
                    look_dir: back_dir,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            assert!(
                mover.state.grounded,
                "lost grounded while descending stairs at speed={speed} frame={frame} pos={:?}",
                mover.state.position
            );
            if mover.state.position.x < 0.1 {
                break;
            }
        }
        assert!(
            mover.state.position.x < 0.25 && mover.state.position.y.abs() < 0.02,
            "expected clean descent back to ground floor at speed={speed}, got pos={:?}",
            mover.state.position
        );
    }
}

#[test]
fn unwalkable_steep_slope_is_rejected_and_cliff_edge_drops_past_perch() {
    // Steep 65-degree unwalkable ramp leaning against x = -2.2 m on top of the platform
    let slope_angle = 65.0f32.to_radians();
    let world = world_with_bodies([
        // Elevated 2.5 m cliff platform ending at x = 2.0 m (spanning x in [-4.0, 2.0])
        static_cuboid(200, DVec3::new(-1.0, 1.25, 0.0), [3.0, 1.25, 4.0]),
        PhysicsBodySpawn {
            rotation: Quat::from_rotation_z(-slope_angle),
            ..static_cuboid(201, DVec3::new(-2.8, 2.5 + 0.6, 0.0), [2.0, 0.12, 3.0])
        },
        // Lower abyss floor at y = 0.0
        static_cuboid(202, DVec3::new(0.0, -0.25, 0.0), [20.0, 0.25, 20.0]),
    ]);
    let view = world.view();

    let mut mover = MoverComponent::new(
        EntityId::new(1, 1),
        DVec3::new(-0.5, 2.5, 0.0),
        Quat::IDENTITY,
    );
    mover.capsule_radius = 0.34;
    mover.capsule_half_height = 0.45;
    mover.max_step_height = 0.28;
    mover.set_speeds(2.2, 3.0);
    let mut clock = EngineClock::default();

    // 1. Walk -X into the 65-degree steep slope: must NOT scale it above platform height + 0.05 m.
    for _ in 0..120 {
        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: -Vec3::X,
                look_dir: -Vec3::X,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
    }
    assert!(
        mover.state.position.y < 2.58,
        "walker must not climb 65-deg unwalkable slope (pos={:?})",
        mover.state.position
    );

    // 2. Walk +X off the 2.5 m cliff edge at x = 2.0 m: must detach past perch radius and land on y = 0.0.
    for _ in 0..180 {
        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::X,
                look_dir: Vec3::X,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
    }
    assert!(
        mover.state.position.x > 2.5 && mover.state.position.y.abs() < 0.03 && mover.state.grounded,
        "walker should drop off the 2.5 m cliff and land on y = 0.0, got pos={:?}",
        mover.state.position
    );
}

#[test]
fn wide_flat_sidewalk_over_asphalt_and_passing_pedestrian_capsules_have_zero_vertical_jitter() {
    use engine_physics::{PhysicsSceneQuery, QueryFilter};
    let sidewalk_y = 0.161f64;
    let walker_a = EntityId::new(1, 1);
    let walker_b = EntityId::new(2, 1);
    let asphalt = EntityId::new(1000, 1);
    let sidewalk = EntityId::new(1001, 1);

    let mut world = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend([
        static_cuboid(1000, DVec3::new(0.0, -0.25, 0.0), [640.0, 0.25, 640.0]),
        static_cuboid(
            1001,
            DVec3::new(48.0, sidewalk_y * 0.5, 12.0),
            [42.84, (sidewalk_y * 0.5) as f32, 42.84],
        ),
        // Overlapping/passing neighboring pedestrian capsule `0.30 m` ahead along the sidewalk.
        PhysicsBodySpawn {
            entity: walker_b,
            position: DVec3::new(8.12, sidewalk_y + 0.79, 0.30),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Kinematic,
            shape: PhysicsShape::capsule_y(0.45, 0.34),
            mass: 0.0,
            friction: 0.3,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        },
    ]);
    input.non_walkable.push(walker_b);
    world.sync_inputs(&input, 1);

    let mut mover =
        MoverComponent::new(walker_a, DVec3::new(8.12, sidewalk_y, 0.0), Quat::IDENTITY);
    mover.capsule_radius = 0.34;
    mover.capsule_half_height = 0.45;
    mover.max_step_height = 0.28;
    mover.set_speeds(1.2, 2.5);
    let mut clock = EngineClock::default();

    let floor_filter = QueryFilter::ignoring(Some(walker_a)).walkable_only();
    for frame in 0..180 {
        // Place neighbor directly overlapping walker_a for the first 30 frames (d = 0.30 m),
        // grazing at d = 0.50 m for frames 30..60, then clear on the wide flat slab.
        let mut mover_pos = mover.state.position;
        if frame == 30 || frame == 60 {
            let offset_z = if frame == 30 { 0.50 } else { 10.0 };
            world.sync_edits(
                &[(
                    walker_b,
                    DVec3::new(mover_pos.x, sidewalk_y + 0.79, mover_pos.z + offset_z),
                    Quat::IDENTITY,
                )],
                &[],
                &[],
            );
        }
        let view = world.view();
        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::Z,
                look_dir: Vec3::Z,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        mover_pos = mover.state.position;
        assert!(
            mover.state.grounded,
            "walker lost grounded on flat sidewalk at frame={frame} pos={mover_pos:?}"
        );
        assert_eq!(
            mover.state.support,
            Some(sidewalk),
            "walker support switched away from sidewalk (e.g. asphalt {asphalt:?}) at frame={frame}: {:?}",
            mover.state.support
        );
        assert!(
            (mover_pos.y - sidewalk_y).abs() < 1e-4,
            "vertical jitter on flat 42.84 m sidewalk at frame={frame}: y={:.6} (expected {sidewalk_y})",
            mover_pos.y
        );
        let ik_floor = view
            .support_filtered(mover_pos, 0.28, 0.35, floor_filter)
            .expect("walkable FootIK ground support");
        assert!(
            (ik_floor.point.y - sidewalk_y).abs() < 1e-4,
            "FootIK ground support spiked at frame={frame}: y={:.6}",
            ik_floor.point.y
        );
    }
    // Also verify unfiltered `support()` rejects solid-interior hits (`started_penetrating`).
    let inside_b = DVec3::new(8.12, sidewalk_y, 0.30);
    world.sync_edits(
        &[(
            walker_b,
            DVec3::new(8.12, sidewalk_y + 0.79, 0.30),
            Quat::IDENTITY,
        )],
        &[],
        &[],
    );
    let view = world.view();
    assert!(
        view.support(inside_b, 0.28, 0.35, walker_a)
            .is_none_or(|h| (h.point.y - sidewalk_y).abs() < 1e-4),
        "support() must never report a fake +28 cm solid-interior roof hit"
    );
}
