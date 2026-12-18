use super::*;

struct Counter;
struct Count(u32);
#[derive(Clone, Default)]
struct History(Vec<bool>);
impl AnimationTrait for Counter {
    type State = History;
    fn pre_update(&self, info: &TraitUpdate, state: &mut History) {
        assert!(info.lower.query::<Count>().is_none());
        state.0.push(info.ctx.physics.grounded);
    }
    fn provide(&self, state: &History, _: TraitView, request: &mut InterfaceQuery) {
        request.provide(|| Count(state.0.len() as u32));
        request.provide(|| state.0.last().copied().unwrap_or_default());
    }
}

struct Double;
impl AnimationTrait for Double {
    type State = ();
    fn provide(&self, _: &(), lower: TraitView, request: &mut InterfaceQuery) {
        request.provide(|| Count(2 * lower.query::<Count>().unwrap().0));
    }
}

struct Choose;
impl AnimationTrait for Choose {
    type State = ();
    fn validate_inputs(&self, n: usize) -> anyhow::Result<()> {
        anyhow::ensure!(n == 2, "expected two inputs");
        Ok(())
    }
    fn queue_children(&self, info: &TraitUpdate, _: &(), weights: &mut [f32]) {
        let grounded = info.lower.query::<bool>().unwrap();
        let ticks = info.lower.query::<Count>().unwrap().0;
        weights.copy_from_slice(match (grounded, ticks) {
            (false, _) => &[f32::NAN, -1.],
            (true, 2) => &[0., 1.],
            (true, 4) => &[f32::MAX, f32::MAX],
            _ => &[1., 0.],
        });
    }
    fn evaluate(&self, _: &UafEvalContext, _: &(), lower: TraitView, pose: &mut CompactPose) {
        pose.hip.x += lower.query::<Count>().unwrap().0 as f32;
    }
}

#[test]
fn typed_state_super_and_child_selection_are_isolated_and_update_only() {
    let mut bank = bank();
    let mut registry = TraitRegistry::default();
    registry
        .register_node("counter", |(): (), _| Ok(Counter))
        .unwrap();
    registry
        .register_node("double", |(): (), _| Ok(Double))
        .unwrap();
    registry
        .register_node("choose", |(): (), _| Ok(Choose))
        .unwrap();
    assert!(
        registry
            .register_node("choose", |(): (), _| Ok(Double))
            .is_err()
    );
    let mut json = serde_json::json!({"root":"out","nodes":[
        {"id":"out","op":"blend","a":"idle","b":"control","weight":"overlay"},
        {"id":"idle","op":"reference"},
        {"id":"control","op":"trait_node","inputs":["idle","step"],
         "traits":[{"name":"counter"},{"name":"double"},{"name":"choose"}]},
        {"id":"step","op":"sequence","clip":bank.clips()[0].1,
            "timeline":{"notifies":[{"name":"started","phase":0.0}]}}
    ]});
    bank.set_graph_with_registry(json.to_string().as_bytes(), &registry)
        .unwrap();
    json["nodes"][2]["inputs"] = serde_json::json!(["step"]);
    assert!(
        bank.set_graph_with_registry(json.to_string().as_bytes(), &registry)
            .is_err()
    );
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    let mut a = actor(&bank, 0);
    a.upper_body_overlay = true;
    stack.update(&ctx, &mut a);
    assert_eq!(a.notifies().len(), 1);
    assert_eq!(a.last_update.active.word(0), 0b1101);
    let mut checkpoint = a.clone();
    stack.tick(&ctx, &mut a);
    let revision = a.last_evaluation.revision;
    assert_eq!(a.last_update.active.word(0), 0b1111);
    assert_eq!(a.last_evaluation.samples, 1);
    assert!(a.current_pose.hip.is_finite());
    stack.evaluate(&ctx, &mut a);
    assert_eq!(a.last_evaluation.revision, revision);
    stack.tick(&ctx, &mut a);
    assert_eq!(a.current_pose.hip.x, 6.);
    assert_eq!(a.last_update.deactivated.word(0), 0b1000);
    stack.tick(&ctx, &mut checkpoint);
    assert_eq!(checkpoint.last_update.active.word(0), 0b1111);
    ctx.physics.grounded = false;
    stack.tick(&ctx, &mut checkpoint);
    assert_eq!(checkpoint.last_update.active.word(0), 0b0101);
    assert_eq!(checkpoint.current_pose.hip, glam::Vec3::X * 6.);
    ctx.physics.grounded = true;
    a.upper_body_overlay = false;
    stack.tick(&ctx, &mut a);
    a.upper_body_overlay = true;
    stack.tick(&ctx, &mut a);
    assert_eq!(a.last_update.active.word(0), 0b1101);
    assert_eq!(a.notifies()[0].name.as_ref(), "started");
}
