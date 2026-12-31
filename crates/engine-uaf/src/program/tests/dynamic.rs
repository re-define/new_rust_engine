use super::*;

const LAYERS: &[u8]=br#"{
    "root":"body","channels":{"grip":{"default":0.0}},
    "masks":{"arms":{"bones":{"elbow_r":1.0,"wrist_r":1.0}}},
    "nodes":[{"id":"walk","op":"motion_match"},
    {"id":"body","op":"blend_stack","base":"walk","actions":{
        "lift":{"mask":"arms","graph":{"root":"play","parameters":{"stride":1.0},"nodes":[
            {"id":"play","op":"sequence","clip":"walk_42","timeline":{"notifies":[{"name":"hold","phase":0.0,"end":0.9}]},
             "tracks":{"grip":[[0.0,0.8]]}}
        ]}},
        "tap":{"mask":"arms","blend_in_s":0.1,"blend_out_s":0.2,"until":"play",
        "graph":{"root":"play","nodes":[{"id":"play","op":"sequence","clip":"walk_43","loop_mode":"force_non_loop","rate":10.0,
             "tracks":{"grip":[[0.0,1.0]]}}]}}
    }}]
}"#;

#[test]
fn repeated_actions_have_private_clocks_parameters_and_balanced_windows() {
    let mut bank = bank();
    bank.set_evaluation_graph(LAYERS).unwrap();
    let graph = bank.graph.evaluation();
    let grip = graph.channel::<f32>("grip").unwrap();
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 0.1;
    let mut a = actor(&bank, 17);
    let mut base = a.clone();
    let mut other = actor(&bank, 18);
    let first = graph.push_layer(&mut a, "body", "lift").unwrap();
    assert!(graph.push_layer(&mut a, "walk", "lift").is_err());
    assert!(graph.push_layer(&mut a, "body", "absent").is_err());
    assert!(!graph.stop_layer(&mut other, first));
    let (child, instance) = graph.layer_mut(&mut a, first).unwrap();
    let stride = child.parameter("stride").unwrap();
    child
        .set_parameter(instance, stride, Parameter::Float(0.3))
        .unwrap();
    for i in 0..4 {
        stack.tick(&ctx, &mut base);
        stack.tick(&ctx, &mut a);
        assert_eq!(
            a.current_pose.rotations[14],
            base.current_pose.rotations[14]
        );
        assert_eq!(a.current_pose.hip, base.current_pose.hip);
        assert_eq!(
            a.last_root_motion.translation,
            base.last_root_motion.translation
        );
        assert_eq!(a.notifies().len(), usize::from(i == 0));
        if i == 0 {
            assert_eq!(a.notifies()[0].layer, Some(first));
        }
    }
    assert_eq!(grip.get(&a.current_pose), Some(0.8));
    assert_eq!(a.last_evaluation.samples, 2);
    let second = graph.push_layer(&mut a, "body", "lift").unwrap();
    assert_ne!(first, second);
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies()[0].layer, Some(second));
    assert_eq!(a.notifies()[0].kind, NotifyKind::Begin);
    assert!(graph.stop_layer(&mut a, first));
    stack.evaluate(&ctx, &mut a);
    stack.evaluate(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 3);
    let mut playbacks = graph.layers(&a);
    let x = playbacks.next().unwrap();
    let y = playbacks.next().unwrap();
    assert!(x.instance.sequence_frame(0).unwrap() > 10.);
    assert_eq!(y.instance.sequence_frame(0), Some(0.));
    assert_eq!(
        x.instance.program.inputs.get(stride),
        Some(Parameter::Float(0.3))
    );
    assert_eq!(
        y.instance.program.inputs.get(stride),
        Some(Parameter::Float(1.))
    );
    drop(playbacks);
    stack.tick(&ctx, &mut a);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(
        (a.notifies()[0].layer, a.notifies()[0].kind),
        (Some(first), NotifyKind::End)
    );
    assert!(!graph.stop_layer(&mut a, first));
    assert_eq!(graph.layers(&a).next().unwrap().id, second);
    let serial = a.notify_serial();
    bank.set_evaluation_graph(LAYERS).unwrap();
    stack.tick(&context(&bank), &mut a);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(
        (a.notifies()[0].layer, a.notifies()[0].kind),
        (Some(second), NotifyKind::End)
    );
    assert_eq!(a.notify_serial(), serial + 1);
    assert!(!bank.graph.evaluation().stop_layer(&mut a, second));
}

#[test]
fn release_at_sequence_end_works_even_when_presentation_is_skipped() {
    let mut bank = bank();
    bank.set_evaluation_graph(LAYERS).unwrap();
    let graph = bank.graph.evaluation();
    let mut a = actor(&bank, 4);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 0.05;
    let id = graph.push_layer(&mut a, "body", "tap").unwrap();
    stack.update(&ctx, &mut a);
    assert_eq!(graph.layers(&a).next().unwrap().weight, 0.);
    stack.update(&ctx, &mut a);
    assert_eq!(graph.layers(&a).next().unwrap().weight, 0.5);
    let mut snapshot = a.clone();
    for _ in 0..15 {
        stack.update(&ctx, &mut a);
        stack.tick(&ctx, &mut snapshot);
        assert_eq!(
            graph.layers(&a).next().map(|l| (l.id, l.weight)),
            graph.layers(&snapshot).next().map(|l| (l.id, l.weight))
        );
    }
    assert!(graph.layer_mut(&mut a, id).is_none());
    assert_eq!(a.last_evaluation.revision, 0);
    stack.evaluate(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 1);
}

#[test]
fn invalid_owned_players_and_channels_fail_during_linking() {
    reject_graph_edits(
        LAYERS,
        &[
            ("/nodes/1/actions/tap/blend_in_s", serde_json::json!(-1.0)),
            ("/nodes/1/actions/tap/until", serde_json::json!("bad")),
            (
                "/nodes/1/actions/tap/graph/nodes/0/loop_mode",
                serde_json::json!("force_loop"),
            ),
            (
                "/nodes/1/actions/lift/graph/nodes/0/clip",
                serde_json::json!("unknown"),
            ),
            ("/nodes/1/actions/lift/mask", serde_json::json!("missing")),
        ],
    );
}

pub(super) fn interruption_graph() -> serde_json::Value {
    use serde_json::json;
    let mut value: serde_json::Value = serde_json::from_slice(LAYERS).unwrap();
    value["masks"]["left"] = json!({"bones":{"wrist_l":1.}});
    value["nodes"][1]["actions"]["reach"] = json!({
        "mask":"left","blend_out_s":0.2,
        "graph":{"root":"reach","nodes":[{"id":"reach","op":"sequence","clip":"run_43",
                   "tracks":{"grip":[[0.0,0.2]]}}]}
    });
    value["nodes"][1]["actions"]["brace"] = json!({
        "mask":"arms","blend_out_s":0.2,
        "graph":{"root":"brace","nodes":[{"id":"brace","op":"sequence","clip":"walk_41",
                    "tracks":{"grip":[[0.0,1.0]]}}]}
    });
    value
}

#[test]
fn replacing_a_partial_fade_preserves_the_live_composite_then_reclaims_all_sources() {
    let mut bank = bank();
    bank.set_evaluation_graph(interruption_graph().to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let grip = graph.channel::<f32>("grip").unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 4);
    let mut base = a.clone();
    let mut ctx = context(&bank);
    ctx.dt = 0.;
    let lift = graph.push_layer(&mut a, "body", "lift").unwrap();
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut base);
    assert!(
        graph
            .transition_to(&mut a, "body", "reach", f32::NAN)
            .is_err()
    );
    let reach = graph.transition_to(&mut a, "body", "reach", 0.4).unwrap();
    stack.tick(&ctx, &mut a);
    ctx.dt = 0.2;
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut base);
    assert_eq!(grip.get(&a.current_pose), Some(0.5));
    let last = a.current_pose.clone();
    let age = graph
        .layers(&a)
        .next()
        .unwrap()
        .instance
        .sequence_frame(0)
        .unwrap();
    let brace = graph.transition_to(&mut a, "body", "brace", 0.4).unwrap();
    ctx.dt = 0.;
    stack.tick(&ctx, &mut a);
    assert_eq!(grip.get(&a.current_pose), Some(0.5));
    assert!(
        last.rotations
            .iter()
            .zip(&a.current_pose.rotations)
            .all(|(a, b)| a.abs_diff_eq(*b, 1e-6))
    );
    ctx.dt = 0.2;
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut base);
    assert_eq!(grip.get(&a.current_pose), Some(0.75));
    let id_weights = graph
        .layers(&a)
        .map(|p| (p.id, p.weight, p.suspended))
        .collect::<Vec<_>>();
    assert_eq!(
        id_weights,
        [(lift, 1., true), (reach, 0.5, true), (brace, 0.5, false)]
    );
    assert!(
        graph
            .layers(&a)
            .next()
            .unwrap()
            .instance
            .sequence_frame(0)
            .unwrap()
            > age
    );
    let mut replay = a.clone();
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut base);
    stack.tick(&ctx, &mut replay);
    assert_eq!(a.current_pose.rotations, replay.current_pose.rotations);
    assert_eq!(
        a.current_pose.rotations[12],
        base.current_pose.rotations[12]
    );
    assert_eq!(grip.get(&a.current_pose), Some(1.));
    assert_eq!(graph.layers(&a).map(|p| p.id).collect::<Vec<_>>(), [brace]);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(
        (a.notifies()[0].layer, a.notifies()[0].kind),
        (Some(lift), NotifyKind::End)
    );
    assert_eq!(a.last_evaluation.samples, 2);
    assert!(!graph.stop_layer(&mut a, reach));
}

#[test]
fn cancel_and_snap_do_not_start_discarded_requests_or_leave_paused_sources() {
    let mut bank = bank();
    bank.set_evaluation_graph(interruption_graph().to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 6);
    let mut ctx = context(&bank);
    ctx.dt = 0.1;
    let first = graph.push_layer(&mut a, "body", "brace").unwrap();
    stack.tick(&ctx, &mut a);
    let never = graph.transition_to(&mut a, "body", "lift", 0.1).unwrap();
    let second = graph.transition_to(&mut a, "body", "reach", 0.2).unwrap();
    stack.tick(&ctx, &mut a);
    assert!(a.notifies().is_empty());
    assert!(!graph.stop_layer(&mut a, never));
    stack.tick(&ctx, &mut a);
    assert!(graph.stop_layer(&mut a, second));
    stack.tick(&ctx, &mut a);
    assert_eq!(graph.layers(&a).last().unwrap().weight, 0.25);
    stack.tick(&ctx, &mut a);
    assert_eq!(
        graph
            .layers(&a)
            .map(|p| (p.id, p.suspended))
            .collect::<Vec<_>>(),
        [(first, false)]
    );
    let id = graph.transition_to(&mut a, "body", "lift", 0.).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(graph.layers(&a).map(|p| p.id).collect::<Vec<_>>(), [id]);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(a.notifies()[0].layer, Some(id));
}

#[test]
fn per_bone_durations_apply_to_bound_channels_and_survive_an_early_stop() {
    use glam::Vec3;
    use serde_json::json;
    let mut data = interruption_graph();
    data["channels"]["wrist"] = json!({"bone":"wrist_r","role":"translation","default":[0,0,0]});
    let action = &mut data["nodes"][1]["actions"]["brace"];
    action["graph"]["nodes"][0]["tracks"]["wrist"] = json!([[0.0, [1, 0, 0]]]);
    action["blend"] = json!({"curve":"ease_in","bones":{"wrist_r":2.0,"elbow_r":0.5}});
    action["blend_in_s"] = json!(0.2);
    let mut bank = bank();
    bank.set_evaluation_graph(data.to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let wrist = graph.channel::<Vec3>("wrist").unwrap();
    let grip = graph.channel::<f32>("grip").unwrap();
    let mut a = actor(&bank, 1);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 0.1;
    let id = graph.push_layer(&mut a, "body", "brace").unwrap();
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut a);
    assert_eq!(grip.get(&a.current_pose), Some(0.25));
    assert_eq!(wrist.get(&a.current_pose), Some(Vec3::X * 0.0625));
    let layer = graph.layers(&a).next().unwrap();
    assert!(
        layer.instance.current_pose.rotations[7].abs_diff_eq(a.current_pose.rotations[7], 1e-6)
    );
    stack.tick(&ctx, &mut a);
    assert_eq!(graph.layers(&a).next().unwrap().phase, LayerPhase::Entering);
    assert_eq!(wrist.get(&a.current_pose), Some(Vec3::X * 0.25));
    assert!(graph.stop_layer(&mut a, id));
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut a);
    assert_eq!(grip.get(&a.current_pose), Some(0.));
    assert_eq!(wrist.get(&a.current_pose), Some(Vec3::X * 0.1875));
    for _ in 0..2 {
        stack.tick(&ctx, &mut a);
    }
    assert_eq!(wrist.get(&a.current_pose), Some(Vec3::ZERO));
    assert_eq!(graph.layers(&a).count(), 0);
    for bad in [
        json!({"bones":{"missing":0.5}}),
        json!({"curve":"unknown"}),
        json!({"hip":0.}),
    ] {
        data["nodes"][1]["actions"]["brace"]["blend"] = bad;
        assert!(
            bank.set_evaluation_graph(data.to_string().as_bytes())
                .is_err()
        );
    }
}

#[test]
fn captured_transitions_follow_evaluations_release_old_windows_and_replay() {
    use serde_json::json;
    for (method, frames) in [("freeze", 1), ("inertial", 2), ("dead_blend", 2)] {
        let mut data = interruption_graph();
        data["nodes"][1]["actions"]["brace"]["blend"] = json!({
            "method":method,"curve":"smooth","bones":{"wrist_r":1.5}
        });
        let mut bank = bank();
        bank.set_evaluation_graph(data.to_string().as_bytes())
            .unwrap();
        let graph = bank.graph.evaluation();
        let stack = TraitStack::default();
        let mut ctx = context(&bank);
        ctx.dt = 0.025;
        let mut a = actor(&bank, 1);
        let lift = graph.push_layer(&mut a, "body", "lift").unwrap();
        stack.tick(&ctx, &mut a);
        let next = graph.transition_to(&mut a, "body", "brace", 0.4).unwrap();
        for _ in 0..3 {
            stack.update(&ctx, &mut a);
        }
        assert!(!graph.layers(&a).last().unwrap().captured);
        assert_eq!(graph.layers(&a).count(), 2);
        for i in 0..frames {
            stack.tick(&ctx, &mut a);
            assert_eq!(graph.layers(&a).last().unwrap().captured, i + 1 == frames);
        }
        let mut replay = a.clone();
        stack.tick(&ctx, &mut a);
        stack.tick(&ctx, &mut replay);
        assert_eq!(a.notifies().len(), 1);
        assert_eq!(
            (a.notifies()[0].layer, a.notifies()[0].kind),
            (Some(lift), NotifyKind::End)
        );
        assert_eq!(a.last_evaluation.samples, 2);
        assert_eq!(graph.layers(&a).map(|l| l.id).collect::<Vec<_>>(), [next]);
        let mut cancelled = a.clone();
        assert!(graph.stop_layer(&mut cancelled, next));
        for _ in 0..25 {
            stack.tick(&ctx, &mut a);
            stack.tick(&ctx, &mut replay);
            stack.tick(&ctx, &mut cancelled);
            assert_eq!(a.current_pose.rotations, replay.current_pose.rotations);
            assert!(a.current_pose.rotations.iter().all(|q| q.is_normalized()));
            assert!(a.notifies().is_empty() && cancelled.notifies().is_empty());
        }
        assert_eq!(graph.layers(&cancelled).count(), 0);
        let layer = graph.layers(&a).next().unwrap();
        assert_eq!(layer.phase, LayerPhase::Playing);
        assert!(!layer.captured);
        assert!(
            a.current_pose.rotations[8].abs_diff_eq(layer.instance.current_pose.rotations[8], 1e-6)
        );
    }
}

/// Seed the overflow through two *evaluated* actions. A batch of unevaluated
/// queued layers would have no pose to capture and would miss the hot-swap bug.
fn actor_with_live_overflow() -> (MotionBank, UafInstance, LayerId) {
    let mut bank = bank();
    let mut graph: serde_json::Value = serde_json::from_slice(LAYERS).unwrap();
    graph["nodes"][1]["max_active_layers"] = serde_json::json!(1);
    bank.set_evaluation_graph(graph.to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 19);
    graph.push_layer(&mut a, "body", "lift").unwrap();
    stack.tick(&context(&bank), &mut a);
    let live = graph.push_layer(&mut a, "body", "lift").unwrap();
    stack.tick(&context(&bank), &mut a);
    assert!(a.program.layers.as_ref().unwrap().overflow_blends[0].is_some());
    assert_eq!(graph.layers(&a).next().unwrap().id, live);
    (bank, a, live)
}

#[test]
fn rebind_after_overflow_retires_removed_stacks_and_closes_the_old_window_once() {
    let (mut bank, mut a, live) = actor_with_live_overflow();
    bank.set_evaluation_graph(
        br#"{"root":"rest","nodes":[{"id":"rest","op":"sequence","clip":"idle_41"}]}"#,
    )
    .unwrap();
    let stack = TraitStack::default();
    stack.tick(&context(&bank), &mut a);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(
        (a.notifies()[0].layer, a.notifies()[0].kind),
        (Some(live), NotifyKind::End)
    );
    assert!(
        a.program
            .layers
            .as_ref()
            .is_none_or(|s| s.entries.is_empty() && s.overflow_blends.is_empty())
    );
    stack.tick(&context(&bank), &mut a);
    assert!(a.notifies().is_empty());
}

#[test]
fn rebind_after_overflow_preserves_new_requests_without_reusing_same_named_stack_state() {
    let (mut bank, mut a, old) = actor_with_live_overflow();
    bank.set_evaluation_graph(LAYERS).unwrap();
    let graph = bank.graph.evaluation();
    let new = graph.push_layer(&mut a, "body", "lift").unwrap();
    assert!(!graph.stop_layer(&mut a, old));
    assert!(graph.layer_mut(&mut a, old).is_none());
    let stack = TraitStack::default();
    stack.tick(&context(&bank), &mut a);
    assert!(a.program.layers.as_ref().unwrap().overflow_blends[0].is_none());
    assert_eq!(graph.layers(&a).map(|l| l.id).collect::<Vec<_>>(), [new]);
    assert_eq!(
        a.notifies()
            .iter()
            .map(|n| (n.layer, n.kind))
            .collect::<Vec<_>>(),
        [(Some(old), NotifyKind::End), (Some(new), NotifyKind::Begin)]
    );
    assert!(!graph.stop_layer(&mut a, old));
    assert!(graph.stop_layer(&mut a, new));
}

#[test]
fn every_dynamic_stack_honors_its_limit_beyond_the_first_sixteen_slots() {
    use serde_json::json;
    let mut bank = bank();
    let mut nodes = vec![json!({"id":"base","op":"sequence","clip":"idle_41"})];
    let mut base = String::from("base");
    for i in 0..17 {
        let id = format!("layer_{i}");
        nodes.push(json!({
            "id":id,"op":"blend_stack","base":base,"max_active_layers":1,
            "actions":{"step":{"graph":{
                "root":"play","nodes":[{"id":"play","op":"sequence","clip":"walk_41"}]
            }}}
        }));
        base = id;
    }
    bank.set_evaluation_graph(json!({"root":base,"nodes":nodes}).to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 20);
    let old = graph.push_layer(&mut a, &base, "step").unwrap();
    stack.tick(&context(&bank), &mut a);
    let new = graph.push_layer(&mut a, &base, "step").unwrap();
    stack.tick(&context(&bank), &mut a);
    assert_eq!(graph.layers(&a).map(|l| l.id).collect::<Vec<_>>(), [new]);
    assert!(!graph.stop_layer(&mut a, old));
}

#[test]
fn queued_transition_waits_for_its_own_update_when_the_previous_graph_still_needs_evaluation() {
    let mut old = bank();
    old.set_evaluation_graph(LAYERS).unwrap();
    let mut next = bank();
    let mut data = interruption_graph();
    // The new action index lies outside the old stack's action table. A
    // non-live method allocates a capture as soon as the request is queued.
    data["nodes"][1]["actions"]["tap"]["blend"] = serde_json::json!({"method":"dead_blend"});
    next.set_evaluation_graph(data.to_string().as_bytes())
        .unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&old, 21);
    stack.update(&context(&old), &mut a);
    let mut baseline = a.clone();
    stack.evaluate(&context(&old), &mut baseline);
    let graph = next.graph.evaluation();
    let layer = graph.transition_to(&mut a, "body", "tap", 0.25).unwrap();
    stack.evaluate(&context(&old), &mut a);
    assert_eq!(a.current_pose.rotations, baseline.current_pose.rotations);
    assert_eq!(a.last_evaluation.samples, baseline.last_evaluation.samples);
    assert_eq!(graph.layers(&a).next().unwrap().phase, LayerPhase::Queued);
    stack.tick(&context(&next), &mut a);
    let entered = graph.layers(&a).next().unwrap();
    assert_eq!((entered.id, entered.phase), (layer, LayerPhase::Entering));
}

#[test]
fn repeated_live_interruptions_bound_suspended_sources_and_retire_their_windows() {
    let mut bank = bank();
    let mut data = interruption_graph();
    data["nodes"][1]["max_active_layers"] = serde_json::json!(2);
    bank.set_evaluation_graph(data.to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let mut a = actor(&bank, 26);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 0.05;
    let lift = graph.push_layer(&mut a, "body", "lift").unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(
        (a.notifies()[0].layer, a.notifies()[0].kind),
        (Some(lift), NotifyKind::Begin)
    );
    let mut closed = 0;
    for i in 0..12 {
        let next = graph.transition_to(&mut a, "body", "brace", 0.4).unwrap();
        for _ in 0..2 {
            stack.tick(&ctx, &mut a);
            let mut layers = graph.layers(&a);
            let source = layers.next().unwrap();
            assert!(source.suspended);
            assert_eq!(layers.next().unwrap().id, next);
            assert!(
                layers.next().is_none(),
                "unbounded source at interruption {i}"
            );
            assert!(
                a.last_evaluation.samples <= 3,
                "expected base and at most two actions"
            );
            closed += a
                .notifies()
                .iter()
                .filter(|n| n.layer == Some(lift) && n.kind == NotifyKind::End)
                .count();
        }
        if i == 1 {
            assert!(a.program.layers.as_ref().unwrap().overflow_blends[0].is_some());
            assert!(!graph.stop_layer(&mut a, lift));
        }
    }
    assert_eq!(closed, 1);
    for _ in 0..12 {
        stack.tick(&ctx, &mut a);
    }
    assert_eq!(graph.layers(&a).count(), 1);
    assert!(a.program.layers.as_ref().unwrap().overflow_blends[0].is_none());
}
