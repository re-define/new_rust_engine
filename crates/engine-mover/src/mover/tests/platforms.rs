use super::*;

    #[test]
    fn grounded_character_rides_moving_and_rotating_kinematic_platform() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let plat = EntityId::new(90, 1);
        let mut input = PhysicsInputBuffer::default();
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: plat,
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Kinematic,
            shape: PhysicsShape::cuboid([3.0, 0.25, 3.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);

        // Stand off-center at (1.5, 0.0, 0.0) so platform rotation exercises orbital carry + yaw.
        let mut mover =
            MoverComponent::new(EntityId::new(1, 1), DVec3::new(1.5, 0.0, 0.0), Quat::IDENTITY);
        let mut clock = EngineClock::default();
        // Establish initial ground contact.
        mover.simulate_frame(
            &MoverInputCmd::default(),
            Some(&world.view()),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(mover.state.grounded);
        assert_eq!(mover.state.support, Some(plat));

        // Translate platform +6 m in X and rotate +PI/2 around Y across 60 steps.
        let total_steps = 60u32;
        for step in 1..=total_steps {
            let t = step as f64 / total_steps as f64;
            let px = 6.0 * t;
            let yaw = (std::f32::consts::FRAC_PI_2 as f64 * t) as f32;
            let mut batch = PhysicsInputBuffer::default();
            batch
                .pose_targets
                .push((plat, DVec3::new(px, -0.25, 0.0), Quat::from_rotation_y(yaw)));
            let plan = clock.advance(FrameInput::BENCHMARK).steps;
            world.sync_inputs(&batch, plan.count);
            mover.simulate_frame(&MoverInputCmd::default(), Some(&world.view()), plan);
            assert!(
                mover.state.grounded && mover.state.support == Some(plat),
                "character slipped off platform on step {step}: pos={:?}",
                mover.state.position
            );
        }

        // Local offset (1.5, 0, 0) rotated by +PI/2 around Y is (0, 0, -1.5), shifted by +6 m in X -> (6.0, 0.0, -1.5).
        let expected = DVec3::new(6.0, 0.0, -1.5);
        assert!(
            (mover.state.position - expected).length() < 0.08,
            "expected character carried to {expected:?}, got {:?}",
            mover.state.position
        );
        // Character yaw followed platform rotation (+PI/2).
        let fwd = mover.state.orientation * Vec3::Z;
        let yaw = fwd.x.atan2(fwd.z);
        assert!(
            (yaw - std::f32::consts::FRAC_PI_2).abs() < 0.05,
            "expected yaw ~PI/2, got {yaw}"
        );
        // Standing still on the platform must NOT report spurious locomotion speed.
        assert!(
            mover.state.velocity.length() < 0.05,
            "idle rider must report ~0 own velocity, got {:?}",
            mover.state.velocity
        );
    }


    #[test]
    fn departing_moving_platform_inherits_tangential_velocity_on_jump_and_walkoff() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let platform_id = EntityId::new(400, 1);
        let speed_x = 6.0f32;
        let dt = engine_core::time::FIXED_DT;

        let setup_mover_on_platform = || {
            let mut world = QueryWorld::default();
            let mut phys_in = PhysicsInputBuffer::default();
            phys_in.spawn_bodies.push(PhysicsBodySpawn {
                entity: platform_id,
                position: DVec3::new(0.0, -0.25, 0.0),
                rotation: Quat::IDENTITY,
                kind: BodyKind::Kinematic,
                shape: PhysicsShape::cuboid([1.5, 0.25, 2.0]),
                mass: 0.0,
                friction: 0.8,
                restitution: 0.0,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
            world.sync_inputs(&phys_in, 1);
            let mut mover =
                MoverComponent::new(EntityId::new(3, 1), DVec3::new(0.0, 0.0, 0.0), Quat::IDENTITY);
            mover.inherit_moving_base_velocity = true;
            mover.falling.air_control = 0.0;
            let mut clock = EngineClock::default();
            let mut plat_x = 0.0f64;
            // Ride platform for 6 ticks to establish support & relative_base velocity.
            for _ in 0..6 {
                plat_x += f64::from(speed_x * dt);
                let mut step_in = PhysicsInputBuffer::default();
                step_in
                    .pose_targets
                    .push((platform_id, DVec3::new(plat_x, -0.25, 0.0), Quat::IDENTITY));
                world.sync_inputs(&step_in, 1);
                let view = world.view();
                mover.simulate_frame(
                    &MoverInputCmd::default(),
                    Some(&view),
                    clock.advance(FrameInput::BENCHMARK).steps,
                );
            }
            assert_eq!(mover.state.support, Some(platform_id));
            (world, mover, clock, plat_x)
        };

        // Case 1: Jump straight up off the moving platform -> must inherit +6 m/s along X!
        let (mut world, mut mover, mut clock, mut plat_x) = setup_mover_on_platform();
        plat_x += f64::from(speed_x * dt);
        let mut step_in = PhysicsInputBuffer::default();
        step_in
            .pose_targets
            .push((platform_id, DVec3::new(plat_x, -0.25, 0.0), Quat::IDENTITY));
        world.sync_inputs(&step_in, 1);
        let view = world.view();
        mover.simulate_frame(
            &MoverInputCmd {
                jump_pressed: true,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(!mover.state.grounded);
        assert!(
            (mover.state.velocity.x - speed_x).abs() < 0.35,
            "jump off moving platform must inherit tangential +6 m/s, got vx={}",
            mover.state.velocity.x
        );

        // Case 2: Walk off the side edge (+Z) of the moving platform -> must inherit +6 m/s X!
        let (mut world, mut mover, mut clock, mut plat_x) = setup_mover_on_platform();
        mover.set_speeds(5.0, 5.0);
        mover.walking.accel = 200.0;
        let mut walked_off_vx = None;
        for _ in 0..60 {
            plat_x += f64::from(speed_x * dt);
            let mut step_in = PhysicsInputBuffer::default();
            step_in
                .pose_targets
                .push((platform_id, DVec3::new(plat_x, -0.25, 0.0), Quat::IDENTITY));
            world.sync_inputs(&step_in, 1);
            let view = world.view();
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::Z,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            if !mover.state.grounded {
                walked_off_vx = Some(mover.state.velocity.x);
                break;
            }
        }
        let vx = walked_off_vx.expect("walker should walk off the +Z edge of platform");
        assert!(
            (vx - speed_x).abs() < 0.5,
            "walk-off from moving platform must inherit tangential +6 m/s, got vx={vx}"
        );
    }

    #[test]
    fn ground_reaction_emits_clamped_impulses_on_dynamic_support_and_push() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let floor_id = EntityId::new(500, 1);
        let crate_id = EntityId::new(501, 1);
        let mut world = QueryWorld::default();
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: floor_id,
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Dynamic,
            shape: PhysicsShape::cuboid([8.0, 0.25, 8.0]),
            mass: 500.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: crate_id,
            position: DVec3::new(0.85, 0.6, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Dynamic,
            shape: PhysicsShape::cuboid([0.45, 0.6, 0.8]),
            mass: 40.0,
            friction: 0.5,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&phys_in, 1);
        let view = world.view();

        let mut mover = MoverComponent::new(EntityId::new(4, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.ground_reaction = GroundReactionConfig {
            enabled: true,
            character_mass_kg: 80.0,
            fractional_ground_reaction: 0.5,
            radial_force_limit: 500.0,
        };
        mover.set_speeds(5.0, 6.0);
        mover.walking.accel = 200.0;
        let mut clock = EngineClock::default();

        let mut saw_floor_weight = false;
        let mut saw_crate_push = false;
        let max_impulse =
            mover.ground_reaction.radial_force_limit * engine_core::time::FIXED_DT + 1e-4;
        for _ in 0..8 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::X,
                    ..Default::default()
                },
                Some(&view),
                clock.advance(FrameInput::BENCHMARK).steps,
            );
            for (ent, imp) in mover.drain_reactions() {
                assert!(
                    imp.length() <= max_impulse,
                    "reaction impulse {} exceeded clamp {max_impulse}",
                    imp.length()
                );
                if ent == floor_id && imp.y < -0.5 {
                    saw_floor_weight = true;
                }
                if ent == crate_id && imp.x > 0.1 {
                    saw_crate_push = true;
                }
            }
        }
        assert!(
            saw_floor_weight,
            "expected downward weight impulse on dynamic floor"
        );
        assert!(
            saw_crate_push,
            "expected horizontal push impulse on dynamic crate"
        );
    }

