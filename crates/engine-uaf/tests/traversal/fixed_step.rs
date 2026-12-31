use super::*;
use engine_mover::{MotionCommand, Playback};
use engine_uaf::{PhysicsAnimFeedback, TraitStack, UafEvalContext, UafInstance};

fn bank_with_actions() -> MotionBank {
    let mut bank = motion::bank();
    bank.set_evaluation_graph(
        br#"{
        "root":"mover",
        "mover_actions":{
            "step":{"clip":"walk_41","drive_facing":true},
            "side":{"clip":"strafe-left_41","mix":"additive"},
            "half":{"clip":"walk_41","mix":{"blend":0.5}},
            "fast":{"clip":"run_41","rate":90.0}
        },
        "nodes":[
            {"id":"move","op":"motion_match"},
            {"id":"mover","op":"mover","input":"move"}
        ]
    }"#,
    )
    .unwrap();
    bank
}
fn request(bank: &MotionBank, name: &str, serial: u64) -> MoverInputCmd {
    MoverInputCmd {
        animation: Some(MotionCommand::Play(Playback {
            action: bank.graph.evaluation().motion_action(name).unwrap(),
            serial,
            mirrored: false,
        })),
        ..Default::default()
    }
}

#[test]
fn fixed_action_conserves_root_across_frame_rates_and_duplicate_steps() {
    let bank = bank_with_actions();
    for hz in [10, 30, 60, 120, 144] {
        let mut mover = walker();
        let mut clock = EngineClock::default();
        let input = request(&bank, "step", 42);
        let mut total = Vec3::ZERO;
        let mut ids = Vec::new();
        for frame in 0..hz {
            let cmd = if frame == 0 {
                input
            } else {
                MoverInputCmd::default()
            };
            let plan = clock.advance(FrameInput::offline(hz).unwrap()).steps;
            mover.simulate_with_graph(&cmd, None, plan, None, Some(&bank));
            ids.extend(mover.steps().iter().map(|s| s.step_id));
            total += mover.events.motion_root.unwrap_or_default().translation;
            let at = mover.state.position;
            if plan.count > 0 {
                mover.simulate_with_graph(&cmd, None, plan, None, Some(&bank));
                assert_eq!(mover.state.position, at);
            } else {
                assert!(mover.steps().is_empty() && mover.events.motion_root.is_none());
            }
        }
        assert_eq!(ids, (1..=60).collect::<Vec<_>>());
        assert!((mover.motion_sample().unwrap().frame - 30.).abs() < 1e-4);
        assert!(
            mover.state.position.abs_diff_eq(DVec3::Z * 1.6, 1e-5),
            "{hz}"
        );
        assert!(total.abs_diff_eq(Vec3::Z * 1.6, 1e-5));
    }
}

#[test]
fn collision_receipt_drives_the_pose_without_reapplying_requested_root() {
    let bank = bank_with_actions();
    let world = arena(&[GROUND, ([0., 0.8, 1.], [4., 1.6, 0.2])]);
    let mut mover = walker();
    let mut clock = EngineClock::default();
    let input = request(&bank, "step", 3);
    let mut actor = UafInstance::new(mover.entity, bank.bone_names.len(), 0., false);
    let stack = TraitStack::default();
    for _ in 0..60 {
        let plan = clock.advance(FrameInput::BENCHMARK).steps;
        mover.simulate_with_graph(
            &input,
            Some(&world.view()),
            plan,
            Some(&bank.graph),
            Some(&bank),
        );
        let feedback = PhysicsAnimFeedback {
            grounded: mover.state.grounded,
            motion: mover.display_motion(0.5),
            motion_root: mover.events.motion_root,
            ..Default::default()
        };
        let ctx = UafEvalContext {
            dt: 1. / 60.,
            world_pos: mover.state.position,
            world_rot: mover.state.orientation,
            mesh_to_world: mover.state.orientation,
            trajectory: Default::default(),
            warp_targets: &[],
            physics: feedback,
            bank: &bank,
            leg_bone_lengths: [[0.42; 2]; 2],
        };
        let accepted = stack.tick(&ctx, &mut actor);
        let step = &mover.steps()[0];
        assert_eq!(step.step_id, plan.last_step);
        assert_eq!(step.accepted.translation, accepted.translation);
        assert_eq!(actor.last_evaluation.samples, 1);
        assert!(actor.last_update.locomotion_background);
    }
    let step = mover.steps()[0];
    assert!(mover.state.position.z < 0.61);
    assert!(step.proposed.translation.z > 0.02 && step.accepted.translation.length() < 1e-4);
    let frame = mover.display_motion(0.5).unwrap().frame;
    assert!((frame - 29.75).abs() < 1e-4);
    let start = bank
        .clips()
        .iter()
        .find(|(_, n)| n == "walk_41")
        .unwrap()
        .0
        .start;
    let expected = bank.poses[start + 29]
        .hip
        .lerp(bank.poses[start + 30].hip, 0.75);
    assert!(actor.current_pose().hip().abs_diff_eq(expected, 1e-5));
}

#[test]
fn rollback_restores_layers_pending_commands_and_the_animation_cursor() {
    let bank = bank_with_actions();
    let mut mover = walker();
    mover.queue_layered_move(Box::new(engine_mover::DashMove {
        direction: Vec3::X,
        speed: 3.,
        remaining_s: 0.11,
    }));
    let mut clock = EngineClock::default();
    let half = request(&bank, "half", 5);
    mover.simulate_with_graph(
        &half,
        None,
        clock.advance(FrameInput::offline(120).unwrap()).steps,
        None,
        Some(&bank),
    );
    let start = mover.checkpoint();
    let plans = (0..6)
        .map(|_| clock.advance(FrameInput::offline(30).unwrap()).steps)
        .collect::<Vec<_>>();
    let run = |mover: &mut MoverComponent| {
        let mut trace = Vec::new();
        for &plan in &plans {
            mover.simulate_with_graph(&MoverInputCmd::default(), None, plan, None, Some(&bank));
            for step in mover.steps() {
                trace.push((
                    step.step_id,
                    step.sample.unwrap().frame,
                    step.accepted.translation,
                ));
            }
        }
        trace
    };
    let expected = run(&mut mover);
    assert!(
        expected[0]
            .2
            .abs_diff_eq(Vec3::new(1.5, 0., 0.8) / 60., 1e-5)
    );
    assert!(mover.layered_moves.is_empty());
    assert!(mover.restore(&start));
    assert_eq!(run(&mut mover), expected);
    let mut stranger = MoverComponent::new(EntityId::new(0, 2), DVec3::ZERO, Quat::IDENTITY);
    assert!(!stranger.restore(&start));
}

#[test]
fn animation_requests_stop_finish_and_rearm_by_serial_without_killing_gravity() {
    let bank = bank_with_actions();
    let mut mover = walker();
    let mut clock = EngineClock::default();
    let mut step = |m: &mut MoverComponent, input: MoverInputCmd| {
        m.simulate_with_graph(
            &input,
            None,
            clock.advance(FrameInput::BENCHMARK).steps,
            None,
            Some(&bank),
        );
        m.motion_sample()
    };
    let play = request(&bank, "fast", 1);
    assert!(!step(&mut mover, play).unwrap().finished);
    let final_sample = step(&mut mover, play).unwrap();
    assert_eq!(final_sample.frame, 89.);
    assert!(final_sample.finished);
    assert!(step(&mut mover, play).is_none());
    let mut replay = request(&bank, "fast", 2);
    replay.jump_pressed = true;
    assert!(step(&mut mover, replay).is_some());
    assert!(mover.state.velocity.y > 0.);
    assert!(
        step(
            &mut mover,
            MoverInputCmd {
                animation: Some(MotionCommand::Stop),
                ..Default::default()
            }
        )
        .is_none()
    );
    let mut side = request(&bank, "side", 3);
    if let Some(MotionCommand::Play(p)) = &mut side.animation {
        p.mirrored = true;
    }
    assert!(step(&mut mover, side).unwrap().playback.mirrored);
    assert!(mover.steps()[0].animation.unwrap().translation.x > 0.);
    let other_bank = bank_with_actions();
    assert!(step(&mut mover, request(&other_bank, "step", 4)).is_none());
}

#[test]
fn overlapping_plans_only_consume_new_steps_and_a_teleport_breaks_continuity() {
    use engine_core::time::StepPlan;
    let bank = bank_with_actions();
    let mut mover = walker();
    let start = request(&bank, "step", 0);
    let plan = |last_step, count| StepPlan {
        last_step,
        count,
        alpha: 1.,
    };
    mover.simulate_with_graph(&start, None, plan(3, 3), None, Some(&bank));
    mover.simulate_with_graph(&start, None, plan(5, 4), None, Some(&bank));
    assert_eq!(
        mover.steps().iter().map(|s| s.step_id).collect::<Vec<_>>(),
        [4, 5]
    );
    assert!((mover.motion_sample().unwrap().frame - 2.5).abs() < 1e-5);
    mover.teleport(DVec3::X);
    assert!(mover.motion_sample().is_none() && mover.steps().is_empty());
    mover.simulate_with_graph(&start, None, plan(300, 1), None, Some(&bank));
    assert!((mover.motion_sample().unwrap().frame - 0.5).abs() < 1e-5);
}
