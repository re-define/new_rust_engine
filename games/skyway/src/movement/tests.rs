use super::*;
use crate::runner::movement_controller;
use engine_sim::authoring::{EngineClock, EntityId, FrameInput, MoverComponent};
use glam::DVec3;

fn actor() -> MoverComponent {
    movement_controller(EntityId::new(3, 1), DVec3::ZERO)
}

fn input(dir: Vec3, presses: &[u32]) -> MoverInputCmd {
    let mut cmd = MoverInputCmd {
        move_intent: dir,
        look_dir: Vec3::NEG_Z,
        ..Default::default()
    };
    for &slot in presses {
        cmd.actions.set(slot, false, true);
    }
    cmd
}

fn advance(m: &mut MoverComponent, clock: &mut EngineClock, hz: u32, cmd: MoverInputCmd) {
    let plan = clock.advance(FrameInput::offline(hz).unwrap()).steps;
    m.simulate_frame(&cmd, None, plan);
}

fn status(m: &MoverComponent) -> &Traversal {
    m.policy::<Traversal>().unwrap()
}

#[test]
fn fixed_step_edges_restore_and_match_between_high_and_low_display_rates() {
    let mut reference = None;
    for hz in [30, 60, 144, 240] {
        let mut m = actor();
        let mut clock = EngineClock::default();
        for frame in 0..hz {
            let events: &[u32] = if frame == 0 {
                &[DASH]
            } else if frame == hz / 3 {
                &[JUMP]
            } else {
                &[]
            };
            let intent = if frame >= hz / 2 {
                Vec3::X
            } else {
                Vec3::NEG_Z
            };
            advance(&mut m, &mut clock, hz, input(intent, events));
        }
        assert_eq!(m.last_step_id(), Some(60));
        assert_eq!(status(&m).action(&m.state), "DASH JUMP");
        assert!(m.state.velocity.x > 3. && m.state.velocity.z < -19.);
        assert!((1.1..1.3).contains(&status(&m).bars()));
        let result = (m.state.position, m.state.velocity, status(&m).bars());
        assert_eq!(result, *reference.get_or_insert(result), "{hz} Hz");
    }

    let mut m = actor();
    let mut clock = EngineClock::default();
    advance(&mut m, &mut clock, 144, input(Vec3::X, &[DASH]));
    let mark = m.checkpoint();
    // Focus reset between presentation and the first admitted tick.
    m.clear_input();
    advance(&mut m, &mut clock, 60, input(Vec3::ZERO, &[]));
    assert_eq!(m.state.position, DVec3::ZERO);
    assert_eq!(status(&m).bars(), 3.);
    assert!(m.restore(&mark));
    advance(&mut m, &mut clock, 60, input(Vec3::X, &[]));
    assert_eq!(status(&m).bars(), 2.);
    assert!(m.state.velocity.x > 15.);
    let launched = m.checkpoint();
    let mut sequence = |m: &mut MoverComponent| {
        for i in 1..=24 {
            advance(
                m,
                &mut clock,
                60,
                input(Vec3::X, if i == 20 { &[JUMP] } else { &[] }),
            );
        }
        (m.state.position, m.state.velocity, status(m).bars())
    };
    let future = sequence(&mut m);
    m.teleport(DVec3::ZERO);
    assert!(!m.state.dashing && status(&m).bars() == 3.);
    assert!(m.restore(&launched));
    assert_eq!(sequence(&mut m), future);
}

#[test]
fn dash_jump_has_a_single_window_and_a_failed_press_locks_the_attempt() {
    for (attempts, success) in [
        (&[17, 20][..], false),
        (&[18], true),
        (&[29], true),
        (&[30], false),
    ] {
        let mut m = actor();
        let mut clock = EngineClock::default();
        for tick in 0..=34 {
            let input = input(
                Vec3::NEG_Z,
                if tick == 0 {
                    &[DASH]
                } else if attempts.contains(&tick) {
                    &[JUMP]
                } else {
                    &[]
                },
            );
            advance(&mut m, &mut clock, 60, input);
        }
        assert_eq!(!m.state.grounded, success, "{attempts:?}");
        assert_eq!(status(&m).bars() < 2., success);
        assert_eq!(m.state.velocity.z < -19., success);
    }
}

#[test]
fn independent_air_actions_obey_limits_reset_on_landing_and_suppress_stale_double_taps() {
    let mut m = actor();
    let mut clock = EngineClock::default();
    let press = |m: &mut MoverComponent, clock: &mut EngineClock, keys: &[u32]| {
        advance(m, clock, 60, input(Vec3::NEG_Z, keys));
    };
    press(&mut m, &mut clock, &[JUMP]);
    press(&mut m, &mut clock, &[JUMP]);
    let first_vy = m.state.velocity.y;
    press(&mut m, &mut clock, &[JUMP]);
    assert_eq!(m.events.jump, 0);
    assert!(m.state.velocity.y < first_vy && status(&m).bars() >= 2.);
    press(&mut m, &mut clock, &[DASH]);
    let height = m.state.position.y;
    for _ in 0..25 {
        press(&mut m, &mut clock, &[]);
        assert_eq!(m.state.position.y, height);
    }
    press(&mut m, &mut clock, &[DASH]);
    assert!(!m.state.dashing && m.state.velocity.y < 0.);
    press(&mut m, &mut clock, &[DUCK]);
    m.clear_input();
    press(&mut m, &mut clock, &[DUCK]);
    assert!(!status(&m).air.down && status(&m).bars() >= 1.);
    press(&mut m, &mut clock, &[DUCK]);
    assert!(status(&m).air.down && status(&m).bars() < 1.);
    for _ in 0..50 {
        press(&mut m, &mut clock, &[]);
    }
    assert!(m.state.grounded);
    press(&mut m, &mut clock, &[JUMP]);
    assert!(!m.state.grounded && !status(&m).air.down && !status(&m).air.dash);
    press(&mut m, &mut clock, &[DASH]);
    assert!(!m.state.dashing, "grounding cannot refill spent stamina");
    for _ in 0..60 * 12 {
        press(&mut m, &mut clock, &[]);
    }
    assert_eq!(status(&m).bars(), 3.);
}

#[test]
fn low_ceiling_blocks_standing_not_slide_friction_and_charges_no_jump() {
    let mut m = actor();
    let mut moves = Traversal::default();
    m.state.velocity = Vec3::X * 14.;
    let ctx = MoveContext {
        dt: 1. / FIXED_HZ as f32,
        gravity: -18.,
        speed_scale: 1.,
    };
    let step = |m: &MoverComponent, moves: &mut Traversal, cmd: &mut MoverInputCmd, clear| {
        moves.plan(
            ControlStep {
                entity: m.entity,
                state: &m.state,
                query: None,
                dt: ctx.dt,
                radius: m.capsule_radius,
                jump_speed: m.jump_speed,
                can_stand: clear,
            },
            cmd,
        )
    };
    let mut duck = input(Vec3::X, &[DUCK]);
    duck.actions.set(DUCK, true, true);
    assert_eq!(step(&m, &mut moves, &mut duck, true).low, Some(true));
    m.state.active_mode = ModeId::SLIDING;
    for i in 0..100 {
        let mut cmd = input(Vec3::ZERO, if i == 10 { &[JUMP] } else { &[] });
        let plan = step(&m, &mut moves, &mut cmd, false);
        assert_eq!(plan.low, Some(true));
        assert!(!cmd.jump_pressed && plan.launch.is_none());
        m.state.velocity = moves
            .velocity(&m.state, &cmd, ctx, Vec3::ZERO)
            .unwrap()
            .linear;
    }
    assert!(
        m.state.velocity.length() < 0.1 && moves.slide.is_none(),
        "slide never ended: {:?}",
        m.state.velocity
    );
    // Leaving an edge before the beam ends must not spend a midair jump
    // that cannot expand the capsule.
    m.state.grounded = false;
    let mut jump = input(Vec3::ZERO, &[JUMP]);
    assert!(step(&m, &mut moves, &mut jump, false).launch.is_none());
    assert!(!moves.air.jump && moves.bars() == 3.);
    assert!(step(&m, &mut moves, &mut jump, true).launch.is_some());
}

#[test]
fn down_dash_double_tap_expires_across_uninterrupted_flight() {
    for (delta, accepted) in [(26, true), (27, false)] {
        let mut m = actor();
        let mut clock = EngineClock::default();
        advance(&mut m, &mut clock, 60, input(Vec3::X, &[JUMP]));
        for i in 0..=delta {
            let keys: &[u32] = if i == 0 || i == delta { &[DUCK] } else { &[] };
            advance(&mut m, &mut clock, 60, input(Vec3::X, keys));
        }
        assert_eq!(m.state.velocity.y < -20., accepted);
        assert_eq!(status(&m).bars() < 3., accepted);
    }
}
