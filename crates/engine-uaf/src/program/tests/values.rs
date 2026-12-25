use super::*;
use crate::bake_skin_matrices_bound;
use glam::Vec3;
use std::sync::atomic::{AtomicUsize, Ordering};

const GRAPH: &[u8] = br#"{
  "root":"out","channels":{
    "grip":{"default":0.0,"role":"right_hand"},
    "closed":{"default":false},
    "wrist":{"default":[0,0,0],"bone":"wrist_r","role":"translation"},
    "size":{"default":[1,1,1],"bone":"wrist_r","role":"scale"}
  },
  "masks":{"hand":{"bones":{"wrist_r":0.5}}},
  "nodes":[
    {"id":"out","op":"blend","a":"rest","b":"pose","mask":"hand","weight":1.0},
    {"id":"rest","op":"reference"},
    {"id":"pose","op":"sequence","clip":"walk_41","tracks":{
      "grip":[[0.0,0.0],[0.5,1.0],[1.0,0.0]],
      "closed":[[0.0,false],[0.2,true]],
      "wrist":[[0.0,[0,0,0]],[0.5,[2,0,0]]],
      "size":[[0.0,[2,2,2]]]
    }}
  ]
}"#;

#[test]
fn typed_curves_mask_transform_fk_history_and_contact_channels() {
    let mut bank = bank();
    bank.set_evaluation_graph(GRAPH).unwrap();
    let g = bank.graph.evaluation();
    let grip = g.channel::<f32>("grip").unwrap();
    let closed = g.channel::<bool>("closed").unwrap();
    let offset = g.channel::<Vec3>("wrist").unwrap();
    let scale = g.channel::<Vec3>("size").unwrap();
    assert!(g.channel::<bool>("grip").is_none());
    let mut a = actor(&bank, 1);
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.dt = 1.;
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut a);
    assert_eq!(closed.get(&a.prev_pose), Some(false));
    assert_eq!(closed.get(&a.current_pose), Some(true));
    assert_eq!(grip.get(&a.current_pose), Some(0.5));
    assert_eq!(a.current_pose.values.contact_weights(), [0.5, 1., 1., 1.]);
    assert_eq!(offset.get(&a.current_pose), Some(Vec3::X * 0.5));
    assert_eq!(scale.get(&a.current_pose), Some(Vec3::splat(1.5)));
    assert!(!scale.set(&mut a.current_pose, Vec3::ZERO));
    assert!(!grip.set(&mut a.current_pose, f32::NAN));
    let skeleton = SkeletonAsset {
        name: "wrist".into(),
        joint_names: vec!["wrist_r".into()],
        parents: vec![None],
        inverse_bind_matrices: vec![Mat4::IDENTITY],
        bind_local_transforms: vec![Mat4::IDENTITY],
    };
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let mut out = [Mat4::IDENTITY];
    bake_skin_matrices_bound(
        &skeleton,
        &binding,
        &a.current_pose,
        &mut [Mat4::IDENTITY],
        &mut out,
    );
    let (s, _, t) = out[0].to_scale_rotation_translation();
    assert!(t.abs_diff_eq(0.5 * Vec3::X, 1e-5));
    assert!(s.abs_diff_eq(Vec3::splat(1.5), 1e-5));
    let mut snapshot = a.current_pose.clone();
    assert!(offset.set(&mut snapshot, Vec3::Y));
    assert_ne!(offset.get(&a.current_pose), offset.get(&snapshot));
    bank.set_evaluation_graph(GRAPH).unwrap();
    stack.tick(&context(&bank), &mut a);
    assert_eq!(grip.get(&a.current_pose), None);
    assert!(!closed.set(&mut a.current_pose, true));
}

struct Combine {
    channel: Channel<f32>,
    phases: Arc<[AtomicUsize; 3]>,
    name: Arc<str>,
}
impl AnimOp for Combine {
    fn signature(&self) -> OpSignature {
        OpSignature {
            inputs: 2,
            synchronization: true,
            notifies: true,
        }
    }
    fn evaluate_sync(&self, _: &TraitUpdate, sync: &mut SyncInputs) {
        self.phases[0].fetch_add(1, Ordering::Relaxed);
        assert!(sync.set(1, 42, 2.));
        assert!(!sync.set(2, 0, 1.));
    }
    fn evaluate_notifies(&self, info: &TraitUpdate, out: &mut NotifyOutput) {
        self.phases[1].fetch_add(1, Ordering::Relaxed);
        if info.newly_relevant {
            assert!(out.events().iter().any(|e| e.name.as_ref() == "leader"));
            assert!(out.instant(&self.name, 0.5));
        }
    }
    fn evaluate_values(&self, _: &UafEvalContext, inputs: &[CompactPose], out: &mut CompactPose) {
        self.phases[2].fetch_add(1, Ordering::Relaxed);
        let a = self.channel.get(&inputs[0]).unwrap();
        let b = self.channel.get(&inputs[1]).unwrap();
        assert_eq!((a, b), (2., 3.));
        assert!(self.channel.set(out, a + b));
        assert_eq!(self.channel.get(&inputs[0]), Some(2.));
    }
}

#[test]
fn signatures_separate_sync_notifies_and_values_and_preserve_cow_cache() {
    let mut bank = bank();
    let counter: Arc<[AtomicUsize; 3]> = Arc::new(Default::default());
    let c = counter.clone();
    let mut registry = TraitRegistry::default();
    registry
        .register_operation("combine", move |name: String, bindings| {
            Ok(Combine {
                channel: bindings.channel(&name)?,
                phases: c.clone(),
                name: "combined".into(),
            })
        })
        .unwrap();
    let mut graph = serde_json::json!({"root":"out","channels":{"index":{"default":0.0}},"nodes":[
        {"id":"a","op":"sequence","clip":"walk_41","tracks":{"index":[[0.0,2.0]]},
            "timeline":{"group":"stride","notifies":[{"name":"wrong","phase":0.0}]}},
        {"id":"b","op":"sequence","clip":"walk_42","tracks":{"index":[[0.0,3.0]]},
            "timeline":{"group":"stride","notifies":[{"name":"leader","phase":0.0}]}},
        {"id":"sum","op":"operation","name":"combine","params":"index","inputs":["a","b"]},
        {"id":"out","op":"blend","a":"sum","b":"a","weight":0.5}
    ]});
    let bind = |bank: &mut MotionBank, g: &serde_json::Value| {
        bank.set_graph_with_registry(g.to_string().as_bytes(), &registry)
    };
    bind(&mut bank, &graph).unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 0);
    let mut ctx = context(&bank);
    ctx.dt = 1. / bank.fps;
    stack.update(&ctx, &mut a);
    assert_eq!(
        a.notifies()
            .iter()
            .map(|e| e.name.as_ref())
            .collect::<Vec<_>>(),
        ["leader", "combined"]
    );
    assert_eq!(a.last_update.notifies, 2);
    stack.update(&ctx, &mut a);
    assert_eq!(counter[2].load(Ordering::Relaxed), 0);
    assert!((a.sequence_frame(0).unwrap() - 2.).abs() < 1e-5);
    stack.evaluate(&ctx, &mut a);
    stack.evaluate(&ctx, &mut a);
    assert_eq!(
        std::array::from_fn(|i| counter[i].load(Ordering::Relaxed)),
        [2, 2, 1]
    );
    assert_eq!(
        (a.last_evaluation.samples, a.last_evaluation.cache_hits),
        (2, 1)
    );
    assert_eq!(
        bank.graph
            .evaluation()
            .channel::<f32>("index")
            .unwrap()
            .get(&a.current_pose),
        Some(3.5)
    );
    graph["nodes"][2]["inputs"] = serde_json::json!(["a"]);
    assert!(bind(&mut bank, &graph).is_err());
    graph["nodes"][2]["inputs"] = serde_json::json!(["a", "b"]);
    graph["channels"]["index"]["default"] = serde_json::json!(false);
    assert!(bind(&mut bank, &graph).is_err());
}

#[test]
fn malformed_channels_are_rejected_at_load_time() {
    let mut bank = bank();
    for (path, value) in [
        ("/channels/wrist/bone", serde_json::json!("missing")),
        ("/nodes/2/tracks/closed/1/1", serde_json::json!(0.0)),
        ("/nodes/2/tracks/grip/1/0", serde_json::json!(0.0)),
        ("/nodes/2/tracks/size/0/1", serde_json::json!([-1, 0, 1])),
        ("/channels/size/role", serde_json::json!("translation")),
    ] {
        let mut graph: serde_json::Value = serde_json::from_slice(GRAPH).unwrap();
        *graph.pointer_mut(path).unwrap() = value;
        assert!(
            bank.set_evaluation_graph(graph.to_string().as_bytes())
                .is_err(),
            "{path}"
        );
    }
}

#[test]
fn additive_delta_keeps_the_base_and_does_not_modify_the_cached_input() {
    let mut bank = bank();
    bank.set_evaluation_graph(
        br#"{
        "root":"out","channels":{"strength":{"default":1.0}},
        "nodes":[{"id":"pose","op":"sequence","clip":"walk_42","tracks":{"strength":[[0.0,1.5]]}},
            {"id":"out","op":"blend","a":"pose","b":"pose","weight":1.0,"additive":true}]
    }"#,
    )
    .unwrap();
    let mut a = actor(&bank, 0);
    let ctx = context(&bank);
    TraitStack::default().tick(&ctx, &mut a);
    assert_eq!(a.last_evaluation.samples, 1);
    assert_eq!(a.last_evaluation.cache_hits, 1);
    let q = bank.pose_rotations(
        bank.clips()
            .iter()
            .find(|(_, n)| n == "walk_42")
            .unwrap()
            .0
            .start,
    )[13];
    assert!(a.current_pose.rotations[13].abs_diff_eq(q * q, 1e-5));
    assert_eq!(
        bank.graph
            .evaluation()
            .channel::<f32>("strength")
            .unwrap()
            .get(&a.current_pose),
        Some(2.)
    );
}

#[test]
fn documented_mover_and_vm_examples_play_through_the_public_api() {
    let mut bank = bank();
    for doc in [
        include_str!("../../../../../docs/modules/engine-uaf.md")
            .split("### 动画 VM 的姿态包与算子")
            .nth(1)
            .unwrap(),
        include_str!("../../../../../docs/modules/engine-mover.md"),
    ] {
        let json = doc
            .split("```json")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap();
        bank.set_evaluation_graph(json.as_bytes()).unwrap();
        let mut a = actor(&bank, 1);
        TraitStack::default().tick(&context(&bank), &mut a);
        assert_eq!(a.last_evaluation.samples, 1);
    }
}
