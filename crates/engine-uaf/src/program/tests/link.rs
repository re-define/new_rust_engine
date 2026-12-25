use super::*;

fn example() -> &'static str {
    include_str!("../../../../../docs/modules/engine-uaf.md")
        .split("### 可复用子图、动作槽与 Chooser")
        .nth(1)
        .unwrap()
        .split("```json")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap()
}
#[test]
fn slots_share_an_input_but_own_their_player_and_freeze_edges_for_evaluation() {
    let mut bank = bank();
    bank.set_evaluation_graph(example().as_bytes()).unwrap();
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    let mut a = actor(&bank, 0);
    let mut b = actor(&bank, 1);
    ctx.dt = 1. / bank.fps;
    let g = bank.graph.evaluation();
    let left = g.slot("hands", Some("L")).unwrap();
    let right = g.slot("hands", Some("R")).unwrap();
    let off = g.slot("hands", None).unwrap();
    let pin = g.parameter("strength").unwrap();
    assert!(g.select_slot(&mut a, left, -1.).is_err());
    g.select_slot(&mut a, left, 0.).unwrap();
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut b);
    assert_eq!(a.last_evaluation.samples, 2);
    assert_eq!(b.last_evaluation.samples, 1);
    assert_eq!(a.notifies()[0].node.as_ref(), "left::arms");
    assert_eq!(a.notifies()[0].kind, NotifyKind::Begin);
    g.select_slot(&mut a, right, ctx.dt * 2.).unwrap();
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies()[0].node.as_ref(), "right::arms");
    assert_eq!(a.notifies()[0].kind, NotifyKind::Begin);
    let w = |node: &str| g.contributions(&a).find(|(n, _)| *n == node).unwrap().1;
    assert_eq!(
        (w("move"), w("left::arms"), w("right::arms")),
        (1., 0.5, 0.5)
    );
    g.set_parameter(&mut a, pin, Parameter::Float(0.)).unwrap();
    stack.evaluate(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 3);
    assert_eq!(a.last_evaluation.cache_hits, 1);
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 1);
    assert_eq!(
        a.notifies()
            .iter()
            .filter(|n| n.kind == NotifyKind::End)
            .count(),
        2
    );
    g.set_parameter(&mut a, pin, Parameter::Float(1.)).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(a.notifies()[0].node.as_ref(), "right::arms");
    g.select_slot(&mut a, right, 0.5).unwrap();
    stack.tick(&ctx, &mut a);
    assert!(a.notifies().iter().all(|e| e.kind != NotifyKind::Begin));
    g.select_slot(&mut a, off, 0.).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 1);
    assert_eq!(a.notifies()[0].kind, NotifyKind::End);
    bank.set_evaluation_graph(example().as_bytes()).unwrap();
    assert!(
        bank.graph
            .evaluation()
            .select_slot(&mut a, left, 0.)
            .is_err()
    );
}

#[test]
fn chooser_uses_ordered_conditions_and_keeps_only_relevant_players() {
    let mut bank = bank();
    bank.set_evaluation_graph(br#"{"root":"select","nodes":[
        {"id":"select","op":"chooser","fallback":"ground","rows":[
            {"input":"dash","when":{"signal":"dashing"}},
            {"input":"fall","when":{"signal":"airborne"}}]},
        {"id":"ground","op":"reference"},{"id":"fall","op":"reference"},{"id":"dash","op":"reference"}
    ]}"#).unwrap();
    let mut ctx = context(&bank);
    let mut a = actor(&bank, 1);
    let stack = TraitStack::default();
    for (grounded, dashing, expected) in [
        (true, false, "ground"),
        (false, true, "dash"),
        (false, false, "fall"),
    ] {
        ctx.physics.grounded = grounded;
        ctx.physics.dashing = dashing;
        stack.tick(&ctx, &mut a);
        assert_eq!(
            bank.graph
                .evaluation()
                .active_nodes(&a.last_evaluation.active)
                .collect::<Vec<_>>(),
            ["select", expected]
        );
    }
}

#[test]
fn deep_shared_graphs_grow_bitsets_and_do_not_recurse_on_the_worker_stack() {
    let n = 4096;
    let mut nodes =
        vec![serde_json::json!({"id":"root","op":"blend","a":"1","b":"leaf","weight":"overlay"})];
    for i in 1..n {
        nodes.push(serde_json::json!({"id":i.to_string(),"op":"upper_body","input":if i+1==n {"leaf".to_owned()} else {(i+1).to_string()}}));
    }
    nodes.push(serde_json::json!({"id":"leaf","op":"motion_match"}));
    let mut bank = bank();
    let mut desc = serde_json::json!({"root":"root","nodes":nodes});
    bank.set_evaluation_graph(desc.to_string().as_bytes())
        .unwrap();
    let ctx = context(&bank);
    let stack = TraitStack::default();
    let mut a = actor(&bank, 1);
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_update.active.len(), n + 1);
    assert_eq!(a.last_evaluation.newly_relevant.len(), n + 1);
    assert!(a.last_evaluation.active.contains(n));
    assert_eq!(a.last_evaluation.samples, 1);
    a.upper_body_overlay = true;
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_update.deactivated.len(), n - 1);
    assert_eq!(a.last_evaluation.active.len(), 2);
    assert_eq!(a.last_evaluation.samples, 1);
    desc["nodes"][n - 1]["input"] = serde_json::json!("1");
    assert!(
        bank.set_evaluation_graph(desc.to_string().as_bytes())
            .is_err()
    );
}

#[test]
fn linker_rejects_recursion_bad_ports_and_wrong_pin_types() {
    for (path, bad) in [
        ("/nodes/1/inputs", serde_json::json!({})),
        (
            "/nodes/1/inputs",
            serde_json::json!({"base":"move","extra":"move"}),
        ),
        (
            "/subgraphs/hold/nodes/0",
            serde_json::json!({"id":"body","op":"subgraph","graph":"hold"}),
        ),
        ("/parameters/strength", serde_json::json!(false)),
        ("/nodes/2/graph", serde_json::json!("absent")),
    ] {
        let mut bank = bank();
        let mut desc: serde_json::Value = serde_json::from_str(example()).unwrap();
        *desc.pointer_mut(path).unwrap() = bad;
        assert!(
            bank.set_evaluation_graph(desc.to_string().as_bytes())
                .is_err(),
            "{path}"
        );
    }
}
