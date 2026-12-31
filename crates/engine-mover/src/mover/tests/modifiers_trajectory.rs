use super::*;
use crate::{MoveContext, TransitionEvalResult};

#[test]
fn pluggable_transition_and_remaining_ms_refund_advance_new_mode_same_tick() {
    // 1. Mid-tick landing refund: airborne falling character touches floor at ~40% of FIXED_DT
    //    and spends the remaining ~60% of the same fixed tick advancing in WALKING mode.
    let world = world_with_bodies([static_cuboid(
        300,
        DVec3::new(0.0, -0.25, 0.0),
        [20.0, 0.25, 20.0],
    )]);
    let view = world.view();

    let mut mover = MoverComponent::new(
        EntityId::new(1, 1),
        DVec3::new(0.0, 0.04, 0.0),
        Quat::IDENTITY,
    );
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
    assert_eq!(
        mover.steps().len(),
        1,
        "one fixed step yields one StepReport"
    );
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
    let mut clock = EngineClock::default();

    // Mount crouch stance modifier at default accel=16.0: verify capsule height,
    // speed convergence to exact 3.0 m/s, trajectory agreement, and active tag.
    let handle = mover.add_modifier(Box::new(StanceModifier::crouch(0.28, 0.5, crouch_tag)));
    mover.blackboard.set_scalar("stamina", 42.0);
    let cmd = MoverInputCmd {
        move_intent: Vec3::X,
        ..Default::default()
    };
    for _ in 0..45 {
        mover.simulate_frame(&cmd, None, clock.advance(FrameInput::BENCHMARK).steps);
    }
    assert!((mover.current_half_height() - 0.28).abs() < 1e-5);
    assert!((mover.blackboard.speed_scale - 0.5).abs() < 1e-5);
    assert!(mover.blackboard.active_tags.has_exact(crouch_tag));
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
fn simultaneous_expiry_and_tag_cancellation_preserve_other_stances() {
    use crate::StanceModifier;

    let mut tags = GameplayTagRegistry::new();
    let timed = tags.register("Movement.Timed");
    let crouch = tags.register("Movement.Crouch");
    let mut mover = MoverComponent::new(EntityId::new(22, 1), DVec3::ZERO, Quat::IDENTITY);
    for _ in 0..2 {
        mover.add_modifier(Box::new(StanceModifier::timed(0.2, 0.5, 0.01, timed)));
        mover.add_modifier(Box::new(StanceModifier::crouch(0.3, 0.5, crouch)));
    }

    let mut clock = EngineClock::default();
    mover.simulate_frame(
        &MoverInputCmd::default(),
        None,
        clock.advance(FrameInput::BENCHMARK).steps,
    );
    assert!(!mover.blackboard.active_tags.has_exact(timed));
    assert_eq!(mover.blackboard.speed_scale, 0.25);
    assert_eq!(mover.current_half_height(), 0.3);
    assert_eq!(mover.cancel_modifiers_by_exact_tag(crouch), 2);
    assert_eq!(mover.blackboard.speed_scale, 1.0);
    assert_eq!(mover.current_half_height(), mover.capsule_half_height);
}

#[test]
fn trajectory_interpolates_across_the_ring_seam_and_clamps_to_retained_samples() {
    use crate::TRAJECTORY_HISTORY_CAPACITY;

    let mut history = TrajectoryHistory::default();
    let dt = 1.0 / 64.0;
    let push = |history: &mut TrajectoryHistory, i: usize| {
        history.push(
            DVec3::X * i as f64,
            Quat::from_rotation_y(i as f32 * 0.01),
            Vec3::Z * i as f32,
            dt,
        );
    };
    let n = TRAJECTORY_HISTORY_CAPACITY;
    for i in 0..n {
        push(&mut history, i);
    }
    assert_eq!(history.sample_ago(0.).unwrap().position.x, (n - 1) as f64);
    push(&mut history, n);
    let mid = history.sample_ago(dt * 0.5).unwrap();
    let expected = n as f32 - 0.5;
    assert_eq!(mid.position.x, f64::from(expected));
    assert_eq!(mid.velocity.z, expected);
    assert!(
        mid.orientation
            .abs_diff_eq(Quat::from_rotation_y(expected * 0.01), 1e-5)
    );
    assert_eq!(history.sample_ago(10.).unwrap().position.x, 1.);
    history.clear();
    assert_eq!(history.sample_ago(0.), None);
    push(&mut history, 42);
    assert_eq!(history.sample_ago(10.).unwrap().position.x, 42.);
}

#[test]
fn trajectory_history_mode_prediction_wall_deflection_and_stop_pivot_analysis() {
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
    assert!((last_pred.desired_speed - 4.0).abs() < 1e-4);
    assert!(last_pred.past_points[0].local_offset.z < last_pred.past_points[1].local_offset.z);
    assert!(last_pred.past_points[1].local_offset.z < last_pred.past_points[2].local_offset.z);
    assert!(last_pred.past_points[2].local_offset.z < -0.5);
    assert!(!last_pred.analysis.is_stopping);
    assert!(!last_pred.analysis.is_pivoting);

    // Checkpoint & rollback verifies TrajectoryHistory restores cleanly, and sprint raises desired speed to 6.0.
    let cp = mover.checkpoint();
    let mut sprint_pred = TrajectoryPrediction::default();
    for _ in 0..5 {
        sprint_pred = mover.simulate_frame(
            &MoverInputCmd {
                move_intent: Vec3::Z,
                sprint_down: true,
                ..Default::default()
            },
            None,
            clock.advance(FrameInput::BENCHMARK).steps,
        );
    }
    assert!((sprint_pred.desired_speed - 6.0).abs() < 1e-4);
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
    let world = world_with_bodies([static_cuboid(
        600,
        mover.state.position + DVec3::new(0.0, 1.0, 0.9),
        [4.0, 2.0, 0.1],
    )]);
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
