use super::*;
use crate::{SearchOutcome, SelectionReason};
use std::fs;

fn short_bank(frames: usize, looped: bool) -> MotionBank {
    let dir = tempfile::tempdir().unwrap();
    let manifest = serde_json::json!({"version":1,"fps":30,"bones":["hips"],"clips":[
        {"name":"shot","frames":frames,"looped":looped}
    ]});
    fs::write(dir.path().join("bank.json"), manifest.to_string()).unwrap();
    let mut bytes = Vec::new();
    for i in 0..frames {
        let mut row = [0_f32; 32];
        row[1] = 0.2;
        row[25] = i as f32;
        row[31] = 1.;
        bytes.extend(row.into_iter().flat_map(f32::to_le_bytes));
    }
    fs::write(dir.path().join("poses.bin"), bytes).unwrap();
    MotionBank::load_from_dir(dir.path()).unwrap()
}

#[test]
fn four_frames_at_30hz_have_distinct_once_and_loop_semantics_at_60hz() {
    for (asset, mode, looping) in [
        (false, "auto", false),
        (true, "auto", true),
        (false, "force_loop", true),
        (true, "force_non_loop", false),
    ] {
        let mut bank = short_bank(4, asset);
        let graph = serde_json::json!({"root":"play","nodes":[
            {"id":"play","op":"sequence","clip":"shot","loop_mode":mode,
             "timeline":{"notifies":[{"name":"contact","phase":0.25}]}}
        ]});
        bank.set_evaluation_graph(graph.to_string().as_bytes())
            .unwrap();
        let mut a = actor(&bank, 1);
        let stack = TraitStack::default();
        let mut ticks = Vec::new();
        for i in 0..=12 {
            stack.tick(&context(&bank), &mut a);
            let current = bank.graph.evaluation().sequence(&a, "play").unwrap();
            assert_eq!(current.looping, looping);
            assert_eq!(current.just_finished, !looping && i == 6);
            assert_eq!(current.finished, !looping && i >= 6);
            assert_eq!(current.loops_this_update, u64::from(looping && i == 8));
            if !a.notifies().is_empty() {
                ticks.push(i);
                assert_eq!(a.notifies()[0].serial, ticks.len() as u64);
            }
            if !looping && i >= 6 {
                assert_eq!(current.frame, 3.);
                assert_eq!(a.current_pose.hip.x, 3.);
            }
            if looping && i == 7 {
                assert!((a.current_pose.hip.x - 1.5).abs() < 1e-5);
            }
        }
        assert_eq!(ticks, if looping { vec![2, 10] } else { vec![2] });
    }
}

#[test]
fn endpoint_pulses_close_windows_without_pose_evaluation_and_restart_after_pruning() {
    let mut bank = short_bank(4, false);
    let json=br#"{"root":"out","channels":{"value":{"default":0.0}},"nodes":[
        {"id":"out","op":"blend","a":"base","b":"attack","weight":"overlay"},
        {"id":"base","op":"reference"},
        {"id":"attack","op":"sequence","clip":"shot","tracks":{"value":[[0.0,0.0],[1.0,1.0]]},
         "timeline":{"notifies":[{"name":"start","phase":0.0},{"name":"window","phase":0.25,"end":0.1},{"name":"stop","phase":1.0}]}}
    ]}"#;
    bank.set_evaluation_graph(json).unwrap();
    let mut a = actor(&bank, 0);
    a.upper_body_overlay = true;
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies()[0].serial, 1);
    ctx.dt = 0.4;
    assert!(stack.update(&ctx, &mut a));
    assert_eq!(a.last_evaluation.revision, 0);
    let events = a.notifies();
    assert_eq!(
        events
            .iter()
            .map(|e| (e.kind, e.serial))
            .collect::<Vec<_>>(),
        [
            (NotifyKind::Begin, 2),
            (NotifyKind::End, 3),
            (NotifyKind::Instant, 4)
        ]
    );
    assert!((events[0].fraction - 0.0625).abs() < 1e-5);
    assert!((events[1].fraction - 0.25).abs() < 1e-5);
    assert!(a.sequence_state(0).unwrap().just_finished);
    stack.evaluate(&ctx, &mut a);
    assert_eq!(
        bank.graph
            .evaluation()
            .channel::<f32>("value")
            .unwrap()
            .get(&a.current_pose),
        Some(1.)
    );
    stack.tick(&ctx, &mut a);
    assert_eq!(a.notify_serial(), 4);
    assert!(a.notifies().is_empty());
    a.upper_body_overlay = false;
    stack.update(&ctx, &mut a);
    assert!(!a.sequence_state(0).unwrap().active);
    a.upper_body_overlay = true;
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies()[0].serial, 5);
    ctx.dt = 0.05;
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies()[0].kind, NotifyKind::Begin);
    bank.set_evaluation_graph(json).unwrap();
    stack.tick(&context(&bank), &mut a);
    assert_eq!(
        a.notifies()
            .iter()
            .map(|e| (e.kind, e.serial))
            .collect::<Vec<_>>(),
        [(NotifyKind::End, 7), (NotifyKind::Instant, 8)]
    );
}

#[test]
fn mixed_group_hands_leadership_to_a_loop_without_restarting_the_one_shot() {
    let mut bank = short_bank(4, false);
    bank.set_evaluation_graph(br#"{"root":"out","nodes":[
        {"id":"once","op":"sequence","clip":"shot","timeline":{"group":"g","priority":2,"notifies":[{"name":"strike","phase":0.5}]}},
        {"id":"cycle","op":"sequence","clip":"shot","loop_mode":"force_loop","timeline":{"group":"g","notifies":[{"name":"step","phase":0.5}]}},
        {"id":"out","op":"blend","a":"once","b":"cycle","weight":0.5}
    ]}"#).unwrap();
    let mut a = actor(&bank, 0);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    let mut seen = Vec::new();
    for tick in 0..=12 {
        stack.update(&ctx, &mut a);
        seen.extend(a.notifies().iter().map(|e| e.name.to_string()));
        if tick > 6 {
            assert!(a.sequence_state(0).unwrap().finished);
            assert!(a.sequence_state(1).unwrap().leader);
            assert_eq!(a.sequence_frame(0), Some(3.));
        }
    }
    assert_eq!(seen, ["strike", "step"]);
    ctx.dt = 1.;
    stack.update(&ctx, &mut a);
    assert!(a.notifies().iter().all(|e| e.name.as_ref() == "step"));
    assert!(a.sequence_state(0).unwrap().finished);
}

#[test]
fn single_sample_end_can_drive_a_machine_on_the_following_update() {
    let mut bank = short_bank(1, false);
    bank.set_evaluation_graph(br#"{"root":"out","nodes":[
        {"id":"once","op":"sequence","clip":"shot","timeline":{"notifies":[{"name":"done","phase":1.0}]}},
        {"id":"rest","op":"reference"},
        {"id":"out","op":"state_machine","entry":"active","states":[
            {"name":"active","input":"once"},{"name":"idle","input":"rest"}],
          "transitions":[{"from":"active","to":"idle","when":{"finished":"once"}}]}
    ]}"#).unwrap();
    let mut a = actor(&bank, 0);
    let stack = TraitStack::default();
    stack.update(&context(&bank), &mut a);
    assert!(a.sequence_state(0).unwrap().just_finished);
    assert_eq!(a.notifies()[0].fraction, 0.);
    stack.update(&context(&bank), &mut a);
    assert_eq!(a.active_states("out")[0].state.as_ref(), "idle");
    assert!(a.notifies().is_empty());
}

#[test]
fn no_index_holds_a_non_periodic_tail_without_generating_more_root_motion() {
    let bank = short_bank(4, false);
    let stack = TraitStack::default();
    let mut a = actor(&bank, 0);
    a.desired_clip_range = Some(0..4);
    let mut seen = false;
    for _ in 0..15 {
        stack.tick(&context(&bank), &mut a);
        seen |= a.decision.search == SearchOutcome::NoIndex;
    }
    assert!(bank.kd_tree.is_none() && seen);
    assert_eq!(a.decision.reason, SelectionReason::HoldLast);
    assert_eq!(
        (a.decision.current, a.current_sample, a.sample_fraction),
        (3, 3, 0.)
    );
    assert_eq!(a.last_root_motion.translation, glam::Vec3::ZERO);
}

#[test]
fn corrupt_index_is_not_silently_treated_as_optional_and_no_hit_is_not_a_sample() {
    let dir = crate::test_motion::directory();
    let path = dir.path().join("search.json");
    let original: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (key, value) in [
        ("/tree/order/0", serde_json::json!(usize::MAX)),
        ("/tree/nodes/0/first", serde_json::json!(0)),
        ("/tree/nodes/1/count", serde_json::json!(usize::MAX)),
        ("/tree/nodes/2/high/1", serde_json::json!(-20.0)),
        ("/tree/axes/0/0", serde_json::json!(9.0)),
    ] {
        let mut corrupt = original.clone();
        *corrupt.pointer_mut(key).unwrap() = value;
        fs::write(&path, corrupt.to_string()).unwrap();
        let error = MotionBank::load_from_dir(dir.path()).err().unwrap();
        assert!(
            error.to_string().contains("validate") && error.to_string().contains("search.json")
        );
    }
    fs::write(&path, b"{").unwrap();
    assert!(
        MotionBank::load_from_dir(dir.path())
            .err()
            .unwrap()
            .to_string()
            .contains("parse")
    );
    let mut bank = bank();
    let mut a = actor(&bank, 0);
    let stack = TraitStack::default();
    stack.tick(&context(&bank), &mut a);
    assert_eq!(a.decision.reason, SelectionReason::InitialStyle);
    a.time_since_last_jump_s = 1.;
    a.desired_clip_range = bank.sample_range_by_prefix("run");
    bank.valid_runway.fill(false);
    stack.tick(&context(&bank), &mut a);
    assert_eq!(a.decision.search, SearchOutcome::NoMatch);
    assert!(
        !a.desired_clip_range
            .as_ref()
            .unwrap()
            .contains(&a.current_sample)
    );
    bank.valid_runway.fill(true);
    stack.tick(&context(&bank), &mut a);
    let SearchOutcome::Candidate(hit) = a.decision.search else {
        panic!("expected a real search")
    };
    assert_eq!(a.decision.current, hit.sample_index);
    assert_eq!(a.decision.reason, SelectionReason::StyleChange);
    assert_eq!(hit.cost, (hit.feature_cost + hit.adjustment).max(0.));
    assert!(hit.evaluated > 0 && hit.cost.is_finite());
}
