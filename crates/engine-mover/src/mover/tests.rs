use super::*;

    use engine_core::time::{EngineClock, FrameInput};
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
    fn grounded_walker_steps_up_curb_and_stops_at_tall_wall() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Flat road at y = 0.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(10, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([20.0, 0.25, 20.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Raised 0.161 m sidewalk curb starting at x = 1.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(11, 1),
            position: DVec3::new(3.0, 0.0805, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([2.0, 0.0805, 5.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Tall 1.2 m wall starting at x = 4.0 (must NOT be climbed)
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(12, 1),
            position: DVec3::new(4.5, 0.6, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([0.5, 0.6, 5.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);
        let view = world.view();
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.capsule_radius = 0.34;
        mover.capsule_half_height = 0.45;
        mover.set_speeds(1.8, 2.6);
        let mut clock = EngineClock::default();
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
            mover.state.position.x > 2.5,
            "walker must climb the 0.161 m curb instead of snagging (x = {})",
            mover.state.position.x
        );
        assert!(
            (mover.state.position.y - 0.161).abs() < 0.02,
            "walker should stand cleanly on the 0.161 m sidewalk (y = {})",
            mover.state.position.y
        );
        assert!(
            mover.state.position.x < 3.9,
            "walker must stop at the 1.2 m wall (x = {})",
            mover.state.position.x
        );
    }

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
    fn slow_and_diagonal_walkers_climb_and_descend_narrow_tread_staircase_without_sticking() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Ground floor at y = 0.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(100, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([25.0, 0.25, 25.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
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
            input.spawn_bodies.push(PhysicsBodySpawn {
                entity: EntityId::new(101 + s as u32, 1),
                position: DVec3::new(x0 + width * 0.5, top_y * 0.5, 0.0),
                rotation: Quat::IDENTITY,
                kind: BodyKind::Static,
                shape: PhysicsShape::cuboid([(width * 0.5) as f32, (top_y * 0.5) as f32, 8.0]),
                mass: 0.0,
                friction: 0.8,
                restitution: 0.0,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
        }
        // Unclimbable 0.38 m barrier (> max_step_height 0.28 m) at the far end of the top landing
        let top_y = step_count as f64 * riser;
        let barrier_x = start_x + (step_count - 1) as f64 * tread + 2.6;
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(130, 1),
            position: DVec3::new(barrier_x + 0.25, top_y + 0.19, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([0.25, 0.19, 8.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);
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
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut world = QueryWorld::default();
        let mut input = PhysicsInputBuffer::default();
        // Elevated 2.5 m cliff platform ending at x = 2.0 m (spanning x in [-4.0, 2.0])
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(200, 1),
            position: DVec3::new(-1.0, 1.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([3.0, 1.25, 4.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Steep 65-degree unwalkable ramp leaning against x = -2.2 m on top of the platform
        let slope_angle = 65.0f32.to_radians();
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(201, 1),
            position: DVec3::new(-2.8, 2.5 + 0.6, 0.0),
            rotation: Quat::from_rotation_z(-slope_angle),
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([2.0, 0.12, 3.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        // Lower abyss floor at y = 0.0
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(202, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([20.0, 0.25, 20.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&input, 1);
        let view = world.view();

        let mut mover =
            MoverComponent::new(EntityId::new(1, 1), DVec3::new(-0.5, 2.5, 0.0), Quat::IDENTITY);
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
    fn pluggable_transition_and_remaining_ms_refund_advance_new_mode_same_tick() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        // 1. Mid-tick landing refund: airborne falling character touches floor at ~40% of FIXED_DT
        //    and spends the remaining ~60% of the same fixed tick advancing in WALKING mode.
        let mut world = QueryWorld::default();
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(300, 1),
            position: DVec3::new(0.0, -0.25, 0.0),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([20.0, 0.25, 20.0]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&phys_in, 1);
        let view = world.view();

        let mut mover =
            MoverComponent::new(EntityId::new(1, 1), DVec3::new(0.0, 0.04, 0.0), Quat::IDENTITY);
        mover.state.grounded = false;
        mover.state.active_mode = ModeId::FALLING;
        mover.state.velocity = Vec3::new(0.0, -6.0, 0.0);
        mover.set_speeds(6.0, 8.0);
        mover.walking.accel = 200.0;
        let mut clock = EngineClock::default();

        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::X,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(mover.state.grounded, "should land on the floor");
        assert_eq!(mover.state.active_mode, ModeId::WALKING);
        assert!(mover.events.landed);
        assert_eq!(mover.steps().len(), 1, "one fixed step yields one StepReport");
        assert!(
            mover.state.position.x > 0.015,
            "refunded slice should advance horizontally in WALKING same tick, got x={}",
            mover.state.position.x
        );

        // 2. Pluggable MovementTransition into a custom mode with blackboard trigger & on_trigger.
        const FLYING: ModeId = ModeId::from_name("flying");
        struct SimpleFlyMode;
        impl MovementMode for SimpleFlyMode {
            fn generate_move(
                &self,
                input: &MoverInputCmd,
                _state: &MoverSyncState,
                _ctx: MoveContext,
            ) -> ProposedMove {
                ProposedMove {
                    linear_velocity: input.move_intent * 6.0,
                    delta_yaw: 0.0,
                }
            }
            fn evaluate_transition(
                &self,
                _input: &MoverInputCmd,
                _state: &MoverSyncState,
            ) -> Option<ModeId> {
                None
            }
        }
        struct BoostFlyTransition;
        impl MovementTransition for BoostFlyTransition {
            fn evaluate(
                &self,
                _input: &MoverInputCmd,
                _state: &MoverSyncState,
                blackboard: &SimBlackboard,
                _dt: f32,
            ) -> TransitionEvalResult {
                if blackboard.get_scalar("boost").unwrap_or(0.0) > 0.5 {
                    TransitionEvalResult::to(FLYING, true)
                } else {
                    TransitionEvalResult::NONE
                }
            }

            fn on_trigger(&self, state: &mut MoverSyncState, blackboard: &mut SimBlackboard) {
                state.grounded = false;
                blackboard.set_scalar("boost_triggered", 1.0);
            }
        }

        mover.register_mode(FLYING, Arc::new(SimpleFlyMode));
        mover.add_mode_transition(ModeId::WALKING, Arc::new(BoostFlyTransition));
        mover.blackboard.set_scalar("boost", 1.0);
        mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::Y,
                ..Default::default()
            },
            Some(&view),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert_eq!(mover.state.active_mode, FLYING);
        assert_eq!(mover.blackboard.get_scalar("boost_triggered"), Some(1.0));
    }

    #[test]
    fn instant_effects_modifiers_stance_and_hierarchical_gameplay_tag_cancellation() {
        use crate::{JumpImpulseEffect, KnockbackImpulseEffect, StanceModifier};

        let mut reg = engine_core::GameplayTagRegistry::new();
        let stance_parent = reg.register("Movement.Stance");
        let crouch_tag = reg.register("Movement.Stance.Crouch");
        let hit_tag = reg.register("Combat.HitReact");

        let mut mover = MoverComponent::new(EntityId::new(2, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.set_speeds(6.0, 8.0);
        mover.walking.accel = 200.0;
        let mut clock = EngineClock::default();

        // Mount crouch stance modifier + verify capsule height, speed scaling, and active tag.
        let handle = mover.add_modifier(Box::new(StanceModifier::crouch(0.28, 0.5, crouch_tag)));
        mover.blackboard.set_scalar("stamina", 42.0);
        for _ in 0..10 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::X,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert!((mover.current_half_height() - 0.28).abs() < 1e-5);
        assert!((mover.blackboard.speed_scale - 0.5).abs() < 1e-5);
        assert!(mover.blackboard.active_tags.has_exact(crouch_tag));
        assert!(
            (mover.state.velocity.x - 3.0).abs() < 0.2,
            "crouch speed_scale=0.5 should cap speed near 3.0 m/s, got {}",
            mover.state.velocity.x
        );

        let cp = mover.checkpoint();
        // Hierarchical cancellation by parent tag "Movement.Stance" cancels "Movement.Stance.Crouch".
        assert_eq!(mover.cancel_modifiers_by_tag(hit_tag, &reg), 0);
        assert_eq!(mover.cancel_modifiers_by_tag(stance_parent, &reg), 1);
        assert!(!mover.cancel_modifier(handle));
        assert!((mover.current_half_height() - mover.capsule_half_height).abs() < 1e-5);

        // Queue instant effects (knockback + jump) and apply on next step.
        mover.queue_instant_effect(Box::new(KnockbackImpulseEffect {
            impulse_velocity: Vec3::new(-4.0, 0.0, 0.0),
            override_existing: true,
        }));
        mover.queue_instant_effect(Box::new(JumpImpulseEffect { upward_speed: 7.5 }));
        mover.simulate_frame(
            &MoverInputCmd::default(),
            None,
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert_eq!(mover.state.active_mode, ModeId::FALLING);
        assert!(mover.state.position.y > 0.05);

        // Atomic rollback restores modifier, capsule height, blackboard tags, and scalars.
        mover.restore(&cp);
        assert!((mover.current_half_height() - 0.28).abs() < 1e-5);
        assert!(mover.blackboard.active_tags.has_exact(crouch_tag));
        assert_eq!(mover.blackboard.get_scalar("stamina"), Some(42.0));
    }

    #[test]
    fn stance_modifier_converges_to_exact_scaled_speed_at_default_accel() {
        let mut reg = engine_core::GameplayTagRegistry::new();
        let crouch_tag = reg.register("Movement.Stance.Crouch");
        let mut mover = MoverComponent::new(EntityId::new(22, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.set_speeds(6.0, 8.0);
        // Keep default `walking.accel = 16.0` (must converge to 3.0 m/s, NOT ~1.28 m/s fixed point!).
        mover.add_modifier(Box::new(crate::StanceModifier::crouch(0.28, 0.5, crouch_tag)));
        let cmd = MoverInputCmd {
            move_intent: Vec3::X,
            ..Default::default()
        };
        let mut clock = EngineClock::default();
        for _ in 0..45 {
            mover.simulate_frame(&cmd, None, clock.advance(FrameInput::BENCHMARK).steps);
        }
        assert!(
            (mover.state.velocity.x - 3.0).abs() < 0.05,
            "crouch speed_scale=0.5 at default accel=16.0 must converge to 3.0 m/s, got {}",
            mover.state.velocity.x
        );
        // Trajectory prediction must agree with simulation (no double speed_scale multiplication!).
        let pred = mover.predict_with_query(&cmd, None);
        assert!(
            (pred.points[2].local_offset.length() - 1.8).abs() < 0.12,
            "0.6s predicted distance at 3.0 m/s should be ~1.8m, got {:?}",
            pred.points[2].local_offset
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

    #[test]
    fn trajectory_history_mode_prediction_wall_deflection_and_stop_pivot_analysis() {
        use engine_physics::{
            BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld,
        };

        let mut mover = MoverComponent::new(EntityId::new(5, 1), DVec3::ZERO, Quat::IDENTITY);
        mover.set_speeds(4.0, 6.0);
        mover.walking.accel = 12.0;
        let mut clock = EngineClock::default();

        // 1. Walk steadily +Z for 45 ticks (0.75 s) to populate past_points [-0.6, -0.4, -0.2].
        let mut last_pred = TrajectoryPrediction::default();
        for _ in 0..45 {
            last_pred = mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::Z,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert_eq!(mover.trajectory_history.len(), 45);
        assert!(last_pred.past_points[0].local_offset.z < last_pred.past_points[1].local_offset.z);
        assert!(last_pred.past_points[1].local_offset.z < last_pred.past_points[2].local_offset.z);
        assert!(last_pred.past_points[2].local_offset.z < -0.5);
        assert!(!last_pred.analysis.is_stopping);
        assert!(!last_pred.analysis.is_pivoting);

        // Checkpoint & rollback verifies TrajectoryHistory restores cleanly.
        let cp = mover.checkpoint();
        for _ in 0..5 {
            mover.simulate_frame(
                &MoverInputCmd {
                    move_intent: Vec3::Z,
                    ..Default::default()
                },
                None,
                clock.advance(FrameInput::BENCHMARK).steps,
            );
        }
        assert_eq!(mover.trajectory_history.len(), 50);
        mover.restore(&cp);
        assert_eq!(mover.trajectory_history.len(), 45);

        // 2. Stopping analysis when move_intent drops to zero.
        let stop_pred = mover.predict_with_query(&MoverInputCmd::default(), None);
        assert!(stop_pred.analysis.is_stopping);
        assert!(stop_pred.analysis.time_to_stop_s > 0.0);
        assert!(stop_pred.analysis.projected_stop_offset.z > 0.1);

        // 3. Pivot analysis (> 110 deg reversal).
        let pivot_pred = mover.predict_with_query(
            &MoverInputCmd {
                move_intent: -Vec3::Z,
                ..Default::default()
            },
            None,
        );
        assert!(pivot_pred.analysis.is_pivoting);
        assert!(pivot_pred.analysis.pivot_angle_rad.abs() > 110.0f32.to_radians());

        // 4. Optional wall-deflection look-ahead against an angled wall ahead.
        let mut world = QueryWorld::default();
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(600, 1),
            position: mover.state.position + DVec3::new(0.0, 1.0, 0.9),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: PhysicsShape::cuboid([4.0, 2.0, 0.1]),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        world.sync_inputs(&phys_in, 1);
        let view = world.view();
        mover.predict_wall_deflection = true;
        let wall_pred = mover.predict_with_query(
            &MoverInputCmd {
                move_intent: Vec3::new(0.6, 0.0, 0.8).normalize(),
                ..Default::default()
            },
            Some(&view),
        );
        assert!(
            wall_pred.analysis.wall_deflected,
            "expected future trajectory look-ahead to detect and deflect along the wall"
        );
        assert!(
            wall_pred.points[2].local_offset.z < 1.1,
            "deflected future point should not penetrate deep past the wall: {:?}",
            wall_pred.points[2].local_offset
        );
    }
