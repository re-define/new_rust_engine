use super::*;
use engine_core::time::{EngineClock, FIXED_DT, FrameInput};
use glam::Vec3;
use serde_json::json;

struct TickCount;
impl AnimationTrait for TickCount {
    type State = u32;
    fn pre_update(&self, info: &TraitUpdate, ticks: &mut u32) {
        assert_eq!(info.ctx.dt, FIXED_DT);
        *ticks += 1;
    }
    fn evaluate(&self, _: &UafEvalContext, ticks: &u32, _: TraitView, pose: &mut CompactPose) {
        pose.hip.x = *ticks as f32 * 0.001;
    }
}

fn rigged_bank() -> MotionBank {
    let mut bank = bank();
    let mut registry = TraitRegistry::default();
    registry
        .register_node("count", |(): (), _| Ok(TickCount))
        .unwrap();
    let mut description = dynamic::interruption_graph();
    description["nodes"][1]["traits"] = json!([{"name":"count"}]);
    description["nodes"][1]["actions"]["brace"]["blend"] = json!({"method":"inertial"});
    bank.set_graph_with_registry(description.to_string().as_bytes(), &registry)
        .unwrap();
    bank
}

#[test]
fn fixed_step_curve_capture_keeps_the_previous_accepted_sample() {
    let mut bank = bank();
    let graph = json!({
        "root": "history",
        "channels": {"grip": {"default": 0.0}},
        "nodes": [
            {"id": "pose", "op": "sequence", "clip": "walk_41",
             "tracks": {"grip": [[0.0, 0.0], [1.0, 1.0]]}},
            {"id": "history", "op": "pose_history", "input": "pose",
             "pose_count": 2, "sampling_interval_s": 2.0 * FIXED_DT, "collected_curves": ["grip"]}
        ]
    });
    bank.set_evaluation_graph(graph.to_string().as_bytes())
        .unwrap();
    let grip = bank.graph.evaluation().channel::<f32>("grip").unwrap();
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let rig = Some(StepRig {
        skeleton: &skeleton,
        binding: &binding,
    });
    let mut a = actor(&bank, 7);
    a.enable_simulation(GraphDrive::FollowMover);
    let stack = TraitStack::default();
    let ctx = context(&bank);
    let mut accepted = Vec::new();
    for id in 1..=7 {
        let root = stack.update_step(id, &ctx, &mut a, rig).unwrap();
        assert!(stack.evaluate_step(id, &ctx, &mut a, rig, root));
        let current = grip.get(&a.current_pose).unwrap();
        if id % 2 == 1 {
            accepted.push(current);
        } else {
            assert_ne!(Some(&current), accepted.last());
        }
        assert_eq!(a.history.curve_value("grip", 0.), accepted.last().copied());
        if let Some((age, _)) = a.history.frame(1) {
            let previous = accepted[accepted.len() - 2];
            assert!((a.history.curve_value("grip", age).unwrap() - previous).abs() < 1e-6);
        }
    }
    assert_eq!(a.history.len(), 2);
}

#[test]
fn display_cadence_cannot_advance_nodes_duplicate_events_or_change_fixed_history() {
    let bank = rigged_bank();
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let rig = Some(StepRig {
        skeleton: &skeleton,
        binding: &binding,
    });
    let pool = WorkerPool::new("step", 2);
    let stack = TraitStack::default();
    let graph = bank.graph.evaluation();
    let run = |fps| {
        let mut clock = EngineClock::default();
        let mut a = actor(&bank, 12);
        a.enable_simulation(GraphDrive::FollowMover);
        let mut events = Vec::new();
        let mut rows = Vec::new();
        for _ in 0..fps {
            let time = clock.advance(FrameInput::offline(fps).unwrap());
            a.begin_simulation_frame(time.steps.alpha, false);
            let mut ctx = context(&bank);
            ctx.dt = 1. / fps as f32;
            for id in time.steps.ids() {
                match id {
                    3 | 4 => {
                        graph.push_layer(&mut a, "body", "lift").unwrap();
                    }
                    10 => {
                        graph.transition_to(&mut a, "body", "reach", 0.4).unwrap();
                    }
                    16 => {
                        graph.transition_to(&mut a, "body", "brace", 0.3).unwrap();
                    }
                    _ => {}
                }
                ctx.world_pos.z = id as f64 * 0.025;
                let root = stack.update_step(id, &ctx, &mut a, rig).unwrap();
                assert!(stack.update_step(id, &ctx, &mut a, rig).is_none());
                assert!(root.translation.z > 0.);
                let accepted = RootMotionDelta {
                    translation: Vec3::Z * 0.025,
                    yaw_delta: 0.,
                };
                assert!(!stack.evaluate_step(id + 1, &ctx, &mut a, rig, accepted));
                assert!(stack.evaluate_step(id, &ctx, &mut a, rig, accepted));
                assert!(!stack.evaluate_step(id, &ctx, &mut a, rig, accepted));
                assert_eq!(a.current_pose.hip.x, id as f32 * 0.001);
                assert_eq!(
                    a.simulation()
                        .unwrap()
                        .latest()
                        .unwrap()
                        .accepted
                        .translation,
                    accepted.translation
                );
                assert_eq!(a.last_evaluation.revision, id);
                assert!(stack.update_step(id, &ctx, &mut a, rig).is_none());
                rows.push((
                    a.current_pose.rotations.clone(),
                    a.history.foot_features(false),
                    a.decision,
                    a.last_update.revision,
                ));
            }
            let before = (
                a.notify_serial(),
                a.last_update.revision,
                a.history.foot_features(false),
            );
            let mut jobs = [PoseJob {
                instance: &mut a,
                skeleton: &skeleton,
                binding: &binding,
                stack: &stack,
                interval: 1. / 15.,
                reset: false,
                force_full_skeleton: false,
                bone_lod: 0,
                mover_active: true,
                ctx,
            }];
            assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 0);
            assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 0);
            assert_eq!(
                a.simulation().unwrap().steps_this_frame(),
                time.steps.count as usize
            );
            assert_eq!(
                before,
                (
                    a.notify_serial(),
                    a.last_update.revision,
                    a.history.foot_features(false)
                )
            );
            if time.steps.count == 0 {
                assert!(a.notifies().is_empty());
            }
            events.extend_from_slice(a.notifies());
            assert!(a.palette.iter().all(Mat4::is_finite));
        }
        assert_eq!(rows.len(), 60);
        assert!(rows.last().unwrap().1.is_some());
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].step_id, Some(3));
        assert_eq!(events[1].step_id, Some(4));
        assert_eq!(events[2].step_id, Some(18));
        assert!(events.windows(2).all(|e| e[0].serial + 1 == e[1].serial));
        (events, rows)
    };
    let reference = run(60);
    for fps in [10, 30, 120, 144] {
        let other = run(fps);
        assert_eq!(other.0, reference.0);
        for (i, (a, b)) in reference.1.iter().zip(other.1).enumerate() {
            assert_eq!(a, &b, "fps={fps} step={i}");
        }
    }
}

#[test]
fn animation_only_ring_presents_the_endpoint_without_touching_fixed_history() {
    let bank = rigged_bank();
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let rig = Some(StepRig {
        skeleton: &skeleton,
        binding: &binding,
    });
    let stack = TraitStack::default();
    let pool = WorkerPool::new("inactive-mover", 1);
    let mut a = actor(&bank, 19);
    a.history.request(crate::HistoryScope::Full);
    a.enable_simulation(GraphDrive::FollowMover);
    for id in 1..=2 {
        let ctx = context(&bank);
        let root = stack.update_step(id, &ctx, &mut a, rig).unwrap();
        assert!(stack.evaluate_step(id, &ctx, &mut a, rig, root));
    }
    a.begin_simulation_frame(0.25, false);
    let mut endpoint = a.clone();
    endpoint.begin_simulation_frame(1., false);
    let before = a.history.frame(0).unwrap().1.to_vec();
    let len = a.history.len();
    let locks = a.foot_lock_world;
    let mut jobs =
        [(&mut a, false), (&mut endpoint, true)].map(|(instance, mover_active)| PoseJob {
            instance,
            mover_active,
            ctx: context(&bank),
            skeleton: &skeleton,
            binding: &binding,
            stack: &stack,
            interval: 0.,
            reset: false,
            force_full_skeleton: false,
            bone_lod: 0,
        });
    for _ in 0..2 {
        assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 0);
    }
    assert_eq!(a.palette, endpoint.palette);
    assert_eq!(a.history.len(), len);
    assert_eq!(a.history.frame(0).unwrap().1, before);
    assert_eq!(a.foot_lock_world, locks);
    assert_eq!(a.last_update.revision, 2);
    assert_eq!(a.last_evaluation.revision, 2);
    assert!(a.notifies().is_empty());
}

#[test]
fn restore_requires_committed_steps_matching_authority_and_staged_graph_inputs() {
    use engine_core::motion::MotionMix;
    let mut bank = bank();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 18);
    a.enable_simulation(GraphDrive::RootMotion {
        mix: MotionMix::Blend(0.5),
        drive_facing: true,
    });
    let ctx = context(&bank);
    let root = stack.update_step(1, &ctx, &mut a, None).unwrap();
    let pending = a.clone();
    assert!(stack.evaluate_step(1, &ctx, &mut a, None, root));
    assert!(!a.can_restore(&pending));
    assert!(!pending.can_restore(&a));
    let committed = a.clone();
    let mut alternate = a.clone();
    for drive in [
        GraphDrive::FollowMover,
        GraphDrive::RootMotion {
            mix: MotionMix::Blend(0.25),
            drive_facing: true,
        },
        GraphDrive::RootMotion {
            mix: MotionMix::Blend(0.5),
            drive_facing: false,
        },
    ] {
        alternate.enable_simulation(drive);
        assert!(!a.can_restore(&alternate));
    }
    assert!(a.can_restore(&committed));
    bank.set_evaluation_graph(
        br#"{
        "parameters":{"speed":0.0},"root":"base","nodes":[{"id":"base","op":"reference"}]
    }"#,
    )
    .unwrap();
    let next = bank.graph.evaluation();
    let speed = next.parameter("speed").unwrap();
    next.set_parameter(&mut a, speed, Parameter::Float(0.75))
        .unwrap();
    assert!(!a.can_restore(&committed));
    let ctx = context(&bank);
    let root = stack.update_step(2, &ctx, &mut a, None).unwrap();
    assert!(stack.evaluate_step(2, &ctx, &mut a, None, root));
    assert_eq!(a.program.inputs.get(speed), Some(Parameter::Float(0.75)));
    assert_eq!(a.simulation().unwrap().display_alpha(), 1.);
    assert!(!a.can_restore(&committed));
}

#[test]
fn cloned_nodes_and_an_interrupted_stack_replay_without_rebuilding_the_graph() {
    let bank = rigged_bank();
    let stack = TraitStack::default();
    let graph = bank.graph.evaluation();
    let mut ctx = context(&bank);
    ctx.dt = 0.5;
    let step = |id: u64, a: &mut UafInstance| {
        a.begin_simulation_frame(0.25, false);
        let root = stack.update_step(id, &ctx, a, None).unwrap();
        assert!(stack.evaluate_step(id, &ctx, a, None, root));
    };
    let mut a = actor(&bank, 7);
    a.enable_simulation(GraphDrive::RootMotion {
        mix: engine_core::motion::MotionMix::Override,
        drive_facing: false,
    });
    graph.push_layer(&mut a, "body", "lift").unwrap();
    step(1, &mut a);
    graph.transition_to(&mut a, "body", "brace", 0.2).unwrap();
    step(2, &mut a);
    let mut restored = a.clone();
    assert!(a.can_restore(&restored));
    for id in 3..20 {
        step(id, &mut a);
        step(id, &mut restored);
        assert_eq!(a.notifies(), restored.notifies());
        assert_eq!(a.current_pose.hip, restored.current_pose.hip);
        assert_eq!(a.current_pose.rotations, restored.current_pose.rotations);
    }
    assert_eq!(a.simulation().unwrap().display_alpha(), 0.25);
    step(52, &mut a);
    assert_eq!(a.simulation().unwrap().display_alpha(), 1.);
    assert_eq!(a.current_pose.rotations, a.prev_pose.rotations);
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_update.revision, 20);
    a.disable_simulation();
    assert!(!a.can_restore(&restored));
    ctx.dt = FIXED_DT;
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_update.revision, 21);
}
