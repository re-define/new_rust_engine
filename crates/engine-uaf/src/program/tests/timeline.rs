//! Timeline sync groups, marker handoff, wrapping notify windows, and footstep notifies.

use super::*;

#[test]
fn one_shot_endpoint_refresh_and_default_footsteps_survive_a_throttled_display() {
    let mut bank = bank();
    let (range, name) = bank.clips()[0].clone();
    bank.poses[range.start + 8].planted = [false; 2];
    bank.poses[range.start + 9].planted = [true, false];
    with_warm_pose(&bank, |pool, job| {
        job.instance.desired_clip_range = Some(range.clone());
        job.instance.current_sample = range.start + 8;
        job.instance.sample_fraction = 0.75;
        assert_eq!(evaluate_pose_jobs(pool, std::slice::from_mut(job)), 0);
        let events = job.instance.notifies();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name.as_ref(), "foot_r");
        assert!((events[0].fraction - 0.5).abs() < 1e-5);
    });

    // A sequence advances 60% per frame after becoming relevant, reaching
    // its endpoint during the first normally skipped pose.
    let description = serde_json::json!({"root":"out","nodes":[
        {"id":"walk","op":"motion_match"},
        {"id":"once","op":"sequence","clip":name,"loop_mode":"force_non_loop",
         "rate":1.2*(range.len()-1) as f32,"timeline":{"notifies":[{"name":"end","phase":1.0}]}},
        {"id":"out","op":"blend","a":"walk","b":"once","weight":0.5}
    ]});
    bank.set_evaluation_graph(description.to_string().as_bytes())
        .unwrap();
    with_warm_pose(&bank, |pool, job| {
        assert_eq!(evaluate_pose_jobs(pool, std::slice::from_mut(job)), 1);
        assert!(job.instance.sequence_state(0).unwrap().just_finished);
        assert!(job.instance.program.inputs.finished[0]);
        assert_eq!(job.instance.last_update.notifies, 1);
        assert_eq!(job.instance.notifies()[0].name.as_ref(), "end");
        evaluate_pose_jobs(pool, std::slice::from_mut(job));
        assert!(job.instance.notifies().is_empty());
    });
}

#[test]
fn documented_stride_graph_follows_the_same_fraction_of_the_marker_interval() {
    let mut bank = bank();
    bank.set_evaluation_graph(graph_example(
        UAF_MANUAL,
        "标记相位同步组、`blend_stack` 与 `post_ik` 历史采样",
    ))
    .unwrap();
    let frames = |name: &str| {
        bank.clips()
            .iter()
            .find(|(_, n)| n == name)
            .unwrap()
            .0
            .len() as f64
    };
    let (walk, run) = (frames("walk_41"), frames("run_41"));
    let mut a = actor(&bank, 0);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = walk as f32 / (4. * bank.fps);
    stack.tick(&ctx, &mut a);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(&*a.notifies()[0].name, "left");
    assert_eq!(a.notifies()[0].kind, NotifyKind::Instant);
    assert_eq!(a.last_evaluation.samples, 2);
    stack.update(&ctx, &mut a);
    assert!((a.sequence_frame(0).unwrap() / walk - 0.25).abs() < 1e-6);
    assert!((a.sequence_frame(1).unwrap() / run - 0.20).abs() < 1e-6);
    assert!(a.notifies().is_empty());
    ctx.dt *= 1.2;
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(&*a.notifies()[0].name, "support");
    assert_eq!(a.notifies()[0].kind, NotifyKind::Begin);
}

#[test]
fn marker_sync_switches_leader_without_seeking_or_double_delivery() {
    let mut bank = bank();
    let (range, name) = bank.clips()[0].clone();
    let group = |id: &str, marker: f64, rate: f32| {
        serde_json::json!({
            "id":id,"op":"sequence","clip":name,"rate":rate,
            "timeline":{"group":"stride","markers":[
              {"name":"left","phase":0.0},{"name":"right","phase":marker}
            ],"notifies":[{"name":"foot","phase":marker}]}
        })
    };
    let json = serde_json::json!({"root":"blend","nodes":[
        group("walk",0.5,1.), group("run",0.25,2.),
        {"id":"blend","op":"blend","a":"walk","b":"run","weight":"overlay","mask":"upper_body"}
    ]});
    bank.set_evaluation_graph(json.to_string().as_bytes())
        .unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 0);
    let mut ctx = context(&bank);
    ctx.dt = range.len() as f32 / bank.fps * 0.25;
    stack.update(&ctx, &mut a);
    a.upper_body_overlay = true;
    stack.update(&ctx, &mut a);
    let phase = |inst: &UafInstance, i: usize| inst.sequence_frame(i).unwrap() / range.len() as f64;
    assert_eq!(phase(&a, 0), 0.25);
    assert_eq!(phase(&a, 1), 0.125);
    stack.update(&ctx, &mut a);
    assert_eq!(phase(&a, 1), 0.25);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(&*a.notifies()[0].node, "walk");
    assert_eq!(a.last_evaluation.revision, 0);
    stack.evaluate(&ctx, &mut a);
    stack.evaluate(&ctx, &mut a);
    assert_eq!(a.last_evaluation.revision, 1);
    assert_eq!(phase(&a, 1), 0.25);
    // A full layer at 1.0 hides the first clock; the second inherits its phase.
    let mut switched = json;
    switched["nodes"][2].as_object_mut().unwrap().remove("mask");
    bank.set_evaluation_graph(switched.to_string().as_bytes())
        .unwrap();
    let mut b = actor(&bank, 1);
    let mut ctx = context(&bank);
    ctx.dt = range.len() as f32 / bank.fps * 0.25;
    stack.update(&ctx, &mut b);
    stack.update(&ctx, &mut b);
    b.upper_body_overlay = true;
    ctx.dt *= 0.25;
    stack.update(&ctx, &mut b);
    assert_eq!(phase(&b, 1), 0.25);
    assert_eq!(&*b.notifies()[0].node, "run");
    // Switching exactly on the same foot marker must not replay its instant.
    b.upper_body_overlay = false;
    ctx.dt = 0.;
    stack.update(&ctx, &mut b);
    assert!(b.notifies().is_empty());
    assert_eq!(phase(&b, 0), 0.5);
}

#[test]
fn update_delivers_wrapping_windows_and_closes_them_on_rebind() {
    let mut bank = bank();
    let (range, name) = bank.clips()[0].clone();
    let json = serde_json::json!({"root":"loop","nodes":[
        {"id":"loop","op":"sequence","clip":name,"timeline":{"notifies":[
          {"name":"contact","phase":0.8,"end":0.15},
          {"name":"tick","phase":0.25},{"name":"seam","phase":0.0}
        ]}}
    ]});
    bank.set_evaluation_graph(json.to_string().as_bytes())
        .unwrap();
    let mut a = actor(&bank, 0);
    assert_eq!(a.graph_generation(), None);
    let generation = bank.graph.evaluation().generation();
    let mut ctx = context(&bank);
    let stack = TraitStack::default();
    let events = |a: &UafInstance| {
        a.notifies()
            .iter()
            .map(|e| (e.name.to_string(), e.kind))
            .collect::<Vec<_>>()
    };
    stack.update(&ctx, &mut a);
    assert_eq!(
        events(&a),
        vec![
            ("contact".into(), NotifyKind::Begin),
            ("seam".into(), NotifyKind::Instant)
        ]
    );
    ctx.dt = 2. * range.len() as f32 / bank.fps;
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies().len(), 8);
    let (node, start, clock) = bank.graph.evaluation().active_sequences(&a).next().unwrap();
    assert_eq!(
        (node, start, clock.loops_this_update),
        ("loop", range.start, 2)
    );
    assert!(
        a.notifies()
            .windows(2)
            .all(|w| w[0].fraction < w[1].fraction)
    );
    assert_eq!(a.notifies()[0].kind, NotifyKind::End);
    assert_eq!(a.notifies()[2].kind, NotifyKind::Begin);
    assert_eq!(a.last_evaluation.revision, 0);
    ctx.dt = 0.;
    stack.update(&ctx, &mut a);
    assert!(a.notifies().is_empty());
    bank.set_evaluation_graph(br#"{"root":"pose","nodes":[{"id":"pose","op":"reference"}]}"#)
        .unwrap();
    assert_eq!(a.graph_generation(), Some(generation));
    assert!(
        bank.graph
            .evaluation()
            .active_sequences(&a)
            .next()
            .is_none()
    );
    assert_ne!(bank.graph.evaluation().generation(), generation);
    stack.tick(&context(&bank), &mut a);
    assert_eq!(
        a.graph_generation(),
        Some(bank.graph.evaluation().generation())
    );
    assert_eq!(events(&a), vec![("contact".into(), NotifyKind::End)]);
    assert_eq!(a.dropped_notifies(), 0);
}

#[test]
fn authored_cycles_wrap_footsteps_and_skew_travel_without_a_pose_cut() {
    let dir = crate::test_motion::directory();
    let path = dir.path().join("bank.json");
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    doc["clips"][0]["looped"] = true.into();
    std::fs::write(path, doc.to_string()).unwrap();
    let mut bank = MotionBank::load_from_dir(dir.path()).unwrap();
    let stack = TraitStack::default();
    let clip = bank.clips()[0].0.clone();
    let last = clip.end - 1;
    bank.set_evaluation_graph(
        br#"{"root":"walk","nodes":[
            {"id":"walk","op":"motion_match","footsteps":["right","left"]}
        ]}"#,
    )
    .unwrap();
    bank.poses[last].planted = [false, false];
    bank.poses[clip.start].planted = [true, false];
    bank.poses[clip.start + 1].planted = [false, true];
    bank.poses[clip.start + 2].planted = [false, false];
    let mut ctx = context(&bank);
    ctx.dt = 2.5 / bank.fps;
    let mut a = actor(&bank, 1);
    a.desired_clip_range = Some(clip.clone());
    stack.update(&ctx, &mut a);
    a.current_sample = last;
    a.sample_fraction = 0.25;
    stack.update(&ctx, &mut a);
    assert_eq!(a.current_sample, clip.start + 1);
    assert!((a.sample_fraction - 0.75).abs() < 1e-5);
    assert_eq!(a.notifies().len(), 2);
    for (e, (name, t)) in a.notifies().iter().zip([("right", 0.3), ("left", 0.7)]) {
        assert_eq!(e.name.as_ref(), name);
        assert!((e.fraction - t).abs() < 1e-5);
    }
    let steps = clip.len() * 2 + 5;
    let expected = bank.poses[clip]
        .iter()
        .cycle()
        .skip(last)
        .take(steps)
        .map(|p| p.ground_velocity / bank.fps)
        .sum::<glam::Vec2>();
    let travel = bank.remaining_authored_travel(last, steps as f32 / bank.fps, Quat::IDENTITY);
    assert!(glam::Vec2::new(travel.x, travel.z).abs_diff_eq(expected, 0.0001));
}

#[test]
fn contacts_crossed_during_a_skipped_pose_keep_subframe_order_and_mirror() {
    let mut bank = bank();
    let stack = TraitStack::default();
    let (clip, name) = bank.clips()[0].clone();
    let json = serde_json::json!({"root":"layers","nodes":[
        {"id":"walk","op":"motion_match","footsteps":["right","left"]},
        {"id":"tick","op":"sequence","clip":name,"timeline":{"notifies":[{"name":"middle","phase":1.5/clip.len() as f64}]}},
        {"id":"layers","op":"blend","a":"walk","b":"tick","weight":0.5}
    ]});
    bank.set_evaluation_graph(json.to_string().as_bytes())
        .unwrap();
    bank.poses[clip.start].planted = [false, false];
    bank.poses[clip.start + 1].planted = [true, false];
    bank.poses[clip.start + 2].planted = [false, true];
    bank.poses[clip.start + 3].planted = [false, false];
    let mut ctx = context(&bank);
    ctx.dt = 3. / bank.fps;
    for mirrored in [false, true] {
        let mut a = actor(&bank, 1);
        a.mirrored = mirrored;
        a.desired_clip_range = Some(clip.clone());
        stack.update(&ctx, &mut a);
        a.current_sample = clip.start;
        a.sample_fraction = 0.;
        stack.update(&ctx, &mut a);
        assert_eq!(a.last_evaluation.revision, 0);
        let names: Vec<_> = a.notifies().iter().map(|e| e.name.as_ref()).collect();
        assert_eq!(
            names,
            if mirrored {
                ["left", "middle", "right"]
            } else {
                ["right", "middle", "left"]
            }
        );
        for (event, expected) in a.notifies().iter().zip([1. / 3., 0.5, 2. / 3.]) {
            assert!((event.fraction - expected).abs() < 1e-5);
        }
        stack.evaluate(&ctx, &mut a);
        stack.evaluate(&ctx, &mut a);
        assert_eq!(a.last_evaluation.revision, 1);
        assert_eq!(a.notifies().len(), 3);
        stack.update(&UafEvalContext { dt: 0., ..ctx }, &mut a);
        assert!(a.notifies().is_empty());
    }
}
