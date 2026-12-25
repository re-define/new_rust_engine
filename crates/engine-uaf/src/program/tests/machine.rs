use super::*;
use StateChangeKind::{Enter, Exit};

fn machine() -> serde_json::Value {
    serde_json::json!({
        "root":"out","parameters":{"armed":false,"energy":1.0},"nodes":[
            {"id":"out","op":"blend","a":"mode","b":"idle","weight":"overlay"},
            {"id":"idle","op":"reference"},
            {"id":"step","op":"reference"},
            {"id":"hit","op":"reference"},
            {"id":"mode","op":"state_machine","entry":"normal","states":[
                {"name":"normal","initial":"wait"},
                {"name":"wait","parent":"normal","input":"idle"},
                {"name":"run","parent":"normal","input":"step"},
                {"name":"stagger","input":"hit"}
            ],"transitions":[
                {"from":"wait","to":"run","when":{"all":[
                    {"parameter":{"name":"armed","value":true}},
                    {"parameter":{"name":"energy","op":"gt","value":0.5}},
                    {"any":[{"signal":"dashing"},{"test":{"source":"speed","op":"gt","value":0.3}}]}
                ]},"blend_s":1.0},
                {"from":"run","to":"wait","when":{"not":{"signal":"grounded"}}},
                {"from":"normal","to":"stagger","when":{"event":"interrupt"},"blend_s":1.0},
                {"from":"stagger","to":"normal","when":{"after":0.5}},
                {"from":"*","to":"stagger","priority":5,"when":{"motion":"jump"}}
            ]}
        ]
    })
}

fn changes(a: &UafInstance) -> Vec<(&str, StateChangeKind)> {
    a.state_changes()
        .iter()
        .map(|event| (event.state.as_ref(), event.kind))
        .collect()
}

#[test]
fn hierarchy_interrupts_a_live_crossfade_and_prunes_outgoing_children() {
    let mut bank = bank();
    bank.set_evaluation_graph(machine().to_string().as_bytes())
        .unwrap();
    let g = bank.graph.evaluation();
    let mut a = actor(&bank, 1);
    let mut b = actor(&bank, 2);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 0.5;
    ctx.physics.velocity.x = 1.;
    let armed = g.parameter("armed").unwrap();
    assert!(
        g.set_parameter(&mut a, armed, Parameter::Float(0.))
            .is_err()
    );
    assert!(
        g.set_parameter(
            &mut a,
            g.parameter("energy").unwrap(),
            Parameter::Float(f32::NAN)
        )
        .is_err()
    );
    stack.update(&ctx, &mut a);
    assert_eq!(changes(&a), [("normal", Enter), ("wait", Enter)]);
    g.set_parameter(&mut a, armed, Parameter::Bool(true))
        .unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(changes(&a), [("wait", Exit), ("run", Enter)]);
    assert_eq!(a.active_states("mode")[0].elapsed_s, 0.5);
    assert_eq!(a.program.routes[0].weights, [0.5, 0.5, 0.]);
    g.trigger(&mut a, g.event("interrupt").unwrap()).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(
        changes(&a),
        [("run", Exit), ("normal", Exit), ("stagger", Enter)]
    );
    assert_eq!(a.program.routes[0].weights, [0.25, 0.25, 0.5]);
    assert_eq!(a.last_evaluation.active.word(0), 0b11111);
    assert_eq!(a.last_evaluation.blend_depth, 1);
    stack.update(&ctx, &mut a);
    assert_eq!(
        changes(&a),
        [("stagger", Exit), ("normal", Enter), ("wait", Enter)]
    );
    assert_eq!(a.program.routes[0].weights, [1., 0., 0.]);
    assert_eq!(a.last_update.deactivated.word(0), 0b01100);
    stack.update(&ctx, &mut a);
    assert_eq!(a.active_states("mode")[1].state.as_ref(), "run");
    stack.tick(&ctx, &mut b);
    assert_eq!(b.active_states("mode")[1].state.as_ref(), "wait");
    a.upper_body_overlay = true;
    stack.update(&ctx, &mut a);
    assert_eq!(changes(&a), [("run", Exit), ("normal", Exit)]);
    assert!(a.active_states("mode").is_empty());
    a.upper_body_overlay = false;
    stack.update(&ctx, &mut a);
    assert_eq!(a.program.routes[0].weights, [0.5, 0.5, 0.]);
}

#[test]
fn priority_events_rebind_and_disabled_machines_are_deterministic() {
    let mut bank = bank();
    let json = machine().to_string();
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let g = bank.graph.evaluation();
    let mut a = actor(&bank, 1);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    let event = g.event("interrupt").unwrap();
    let armed = g.parameter("armed").unwrap();
    g.trigger(&mut a, event).unwrap();
    a.upper_body_overlay = true;
    stack.update(&ctx, &mut a);
    a.upper_body_overlay = false;
    ctx.physics.dashing = true;
    g.set_parameter(&mut a, armed, Parameter::Bool(true))
        .unwrap();
    stack.update(&ctx, &mut a);
    assert_eq!(a.active_states("mode")[1].state.as_ref(), "run");
    ctx.physics.dashing = false;
    ctx.physics.grounded = false;
    ctx.physics.jumps = 1;
    stack.update(&ctx, &mut a);
    assert_eq!(a.active_states("mode")[0].state.as_ref(), "stagger");
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let g = bank.graph.evaluation();
    assert!(g.trigger(&mut a, event).is_err());
    assert!(
        g.set_parameter(&mut a, armed, Parameter::Bool(true))
            .is_err()
    );
    stack.tick(&context(&bank), &mut a);
    assert_eq!(
        changes(&a),
        [("stagger", Exit), ("normal", Enter), ("wait", Enter)]
    );
}

#[test]
fn malformed_machines_fail_during_compilation() {
    for (path, replacement) in [
        ("/entry", "\"invalid\""),
        ("/states/0/initial", "\"normal\""),
        ("/states/1/parent", "\"run\""),
        ("/states/1/name", "\"run\""),
        (
            "/transitions/0/when",
            r#"{"parameter":{"name":"absent","value":true}}"#,
        ),
        (
            "/transitions/0/when",
            r#"{"parameter":{"name":"armed","value":1.0}}"#,
        ),
        ("/transitions/0/when", r#"{"all":[]}"#),
        ("/transitions/0/blend_s", "-1"),
        ("/transitions/0/to", "\"absent\""),
    ] {
        let mut spec = machine();
        *spec["nodes"][4].pointer_mut(path).unwrap() = serde_json::from_str(replacement).unwrap();
        assert!(
            EvaluationGraph::compile(
                spec.to_string().as_bytes(),
                &[],
                &[],
                &[],
                &TraitRegistry::default()
            )
            .is_err(),
            "{path}"
        );
    }
}

#[test]
fn documented_state_graph_selects_sequence_and_returns_to_locomotion() {
    let mut bank = bank();
    let json = include_str!("../../../../../docs/modules/engine-uaf.md")
        .split("### 场景自定义状态机")
        .nth(1)
        .unwrap()
        .split("```json")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let mut a = actor(&bank, 1);
    let graph = bank.graph.evaluation();
    let armed = graph.parameter("armed").unwrap();
    let noise = graph.event("noise").unwrap();
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    graph.trigger(&mut a, noise).unwrap();
    stack.update(&ctx, &mut a);
    assert_eq!(a.active_states("behaviour")[1].state.as_ref(), "patrol");
    graph
        .set_parameter(&mut a, armed, Parameter::Bool(true))
        .unwrap();
    graph.trigger(&mut a, noise).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 2);
    ctx.dt = 0.15;
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 1);
    assert!(a.last_update.locomotion_background);
    ctx.dt = 0.7;
    stack.tick(&ctx, &mut a);
    assert_eq!(a.active_states("behaviour")[1].state.as_ref(), "patrol");
    assert!(!a.last_update.locomotion_background);
}

#[test]
fn transition_curves_share_endpoints_and_control_the_vm_inputs() {
    use BlendCurve::*;
    for curve in [Linear, Smooth, Smoother, EaseIn, EaseOut, Sine] {
        assert_eq!(curve.sample(-0.1), 0.);
        assert_eq!(curve.sample(1.1), 1.);
        let mut previous = 0.;
        for i in 0..101 {
            let weight = curve.sample(i as f32 / 100.);
            assert!(weight >= previous);
            previous = weight;
        }
    }
    let mut description = machine();
    description["nodes"][4]["transitions"][0]["curve"] = serde_json::json!("ease_out");
    let mut bank = bank();
    bank.set_evaluation_graph(description.to_string().as_bytes())
        .unwrap();
    let graph = bank.graph.evaluation();
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 0.5;
    ctx.physics.velocity.x = 1.;
    let mut a = actor(&bank, 3);
    graph
        .set_parameter(
            &mut a,
            graph.parameter("armed").unwrap(),
            Parameter::Bool(true),
        )
        .unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(a.program.routes[0].weights, [0.25, 0.75, 0.]);
}
