use super::*;
use serde_json::json;
use walk::Path;

#[test]
fn folding_preserves_source_validation_and_omits_dead_clocks_and_caches() {
    let mut bank = bank();
    let graph = json!({"root":"mix","nodes":[
        {"id":"a","op":"sequence","clip":"walk_41","timeline":{"notifies":[{"name":"muted","phase":0.003}]}},
        {"id":"b","op":"sequence","clip":"run_41"},
        {"id":"mix","op":"blend_stack","base":"cut","layers":[
            {"input":"a","weight":0.3,"additive":true},
            {"input":"b","weight":1.0},
            {"input":"b","weight":0.0}
        ]},
        {"id":"cut","op":"inertialize","input":"a"}
    ]});
    let source = serde_json::to_vec(&graph).unwrap();
    reject_graph_edits(
        &source,
        &[
            ("/nodes/2/layers/2/input", json!("mix")),
            ("/nodes/2/layers/2/input", json!("missing")),
            ("/nodes/2/layers/0/weight", json!(-0.1)),
        ],
    );
    bank.set_evaluation_graph(&source).unwrap();
    let g = bank.graph.evaluation();
    assert!(g.layers.is_empty());
    assert!(!g.has_inertialization);
    assert_eq!(g.order, [2, 1]);
    assert_eq!(g.nodes[1].cache, None);
    let mut a = actor(&bank, 0);
    TraitStack::default().tick(&context(&bank), &mut a);
    assert_eq!(a.program.walk.path, Path::Shared);
    assert_eq!(
        g.active_sequences(&a)
            .map(|(n, _, _)| n)
            .collect::<Vec<_>>(),
        ["b"]
    );
    assert_eq!(a.notify_serial(), 0);
    assert_eq!(a.last_evaluation.task_count, 1);
    assert!(a.program.walk.weights.is_empty() && a.program.walk.edges.is_empty());
}

#[test]
fn weight_patches_match_live_routing_and_freeze_inputs_until_next_update() {
    // Swapping the two masks can leave the active node set and edge count
    // identical. The guard must distinguish the actual authored layers.
    const SOURCE: &[u8] = br#"{
        "root":"mix","parameters":{"full":0.2,"knee":0.4,"chest":0.0},
        "masks":{"leg":{"bones":{"knee_r":0.9}},"torso":{"bones":{"chest":0.8}}},
        "nodes":[
            {"id":"base","op":"sequence","clip":"walk_41","timeline":{"notifies":[{"name":"step","phase":0.003}]}},
            {"id":"fast","op":"sequence","clip":"run_41"},
            {"id":"mix","op":"blend_stack","base":"base","layers":[
                {"input":"fast","weight":{"parameter":"full"}},
                {"input":"fast","weight":{"parameter":"knee"},"mask":"leg"},
                {"input":"fast","weight":{"parameter":"chest"},"mask":"torso","additive":true}
            ]}
        ]}"#;
    let mut compiled = bank();
    let mut live = bank();
    for b in [&mut compiled, &mut live] {
        b.set_evaluation_graph(SOURCE).unwrap();
    }
    live.graph.evaluation.template = None;
    let mut a = actor(&compiled, 0);
    let mut b = actor(&live, 0);
    let stack = TraitStack::default();
    let mut vm = EvaluationVm::default();
    for (weights, expected) in [
        ([0.2, 0.4, 0.0], Path::Shared),
        ([0.9, 0.7, 0.0], Path::Reweighted),
        ([0.9, 0.7, 0.0], Path::Reweighted),
        ([0.2, 1.0, 0.0], Path::Reweighted),
        ([0.2, 0.0, 0.4], Path::Live),
        ([1.0, 0.4, 0.0], Path::Live),
        ([0.0, 0.0, 0.0], Path::Live),
        ([0.6, 0.4, 0.0], Path::Reweighted),
        ([0.2, 0.4, 0.0], Path::Shared),
    ] {
        for (bank, inst) in [(&compiled, &mut a), (&live, &mut b)] {
            let ctx = context(bank);
            let g = bank.graph.evaluation();
            for (name, value) in ["full", "knee", "chest"].into_iter().zip(weights) {
                g.set_parameter(inst, g.parameter(name).unwrap(), Parameter::Float(value))
                    .unwrap();
            }
            g.update(&stack, &ctx, inst);
            g.set_parameter(inst, g.parameter("full").unwrap(), Parameter::Float(0.83))
                .unwrap();
            vm.evaluate(&stack, &ctx, inst);
        }
        assert_eq!(a.program.walk.path, expected, "{weights:?}");
        assert_eq!(a.last_update, b.last_update);
        assert!(
            compiled
                .graph
                .evaluation()
                .contributions(&a)
                .eq(live.graph.evaluation().contributions(&b))
        );
        assert_eq!(a.current_pose.hip, b.current_pose.hip);
        assert_eq!(
            a.current_pose.rotations, b.current_pose.rotations,
            "{weights:?}"
        );
        assert_eq!(a.prev_pose.rotations, b.prev_pose.rotations);
        assert_eq!(a.notifies(), b.notifies());
        assert_eq!(a.notify_serial(), b.notify_serial());
    }
}

#[test]
fn cache_lifetimes_reuse_only_disjoint_slots_and_keep_demands_separate() {
    let mut vm = EvaluationVm::default();
    for (order, slots) in [(["a", "a", "b", "b"], 1), (["a", "b", "a", "b"], 2)] {
        let mut bank = bank();
        let skeleton = lod::hierarchy(&bank);
        let layers = order
            .iter()
            .enumerate()
            .map(|(i, &name)| {
                let first = !order[..i].contains(&name);
                let mask = if first {
                    "hidden"
                } else if name == "a" {
                    "leg"
                } else {
                    "torso"
                };
                json!({"input":name,"weight":0.6,"mask":mask})
            })
            .collect::<Vec<_>>();
        let source = json!({"root":"out","masks":{
            "hidden":{"bones":{"wrist_r":1.0}},
            "leg":{"bones":{"knee_r":1.0}},
            "torso":{"bones":{"chest":0.8}}
        },"nodes":[
            {"id":"base","op":"sequence","clip":"walk_41"},
            {"id":"a","op":"sequence","clip":"run_41","timeline":{"notifies":[{"name":"contact","phase":0.003}]}},
            {"id":"b","op":"sequence","clip":"run_42","rate":0.8},
            {"id":"out","op":"blend_stack","base":"base","layers":layers}
        ]});
        bank.set_evaluation_graph(&serde_json::to_vec(&source).unwrap())
            .unwrap();
        let binding = SkeletonBankBinding::build(&skeleton, &bank);
        let plan = binding.distant_lod.as_ref().unwrap();
        let ctx = context(&bank);
        let stack = TraitStack::default();
        let mut a = actor(&bank, 0);
        let mut dense = a.clone();
        for _ in 0..3 {
            stack.tick(&ctx, &mut dense);
            bank.graph.evaluation().update(&stack, &ctx, &mut a);
            vm.evaluate_for_plan(&stack, &ctx, &mut a, Some(plan));
            let stored = vm
                .tasks
                .iter()
                .filter_map(|t| match t {
                    vm::Task::Cache(id) => Some(id),
                    _ => None,
                })
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(stored.len(), slots, "{order:?}");
            assert_eq!(a.last_evaluation.cache_hits, 2);
            assert_eq!(
                a.last_evaluation.sampled_rotations,
                plan.channels.len() + 2,
                "{order:?}"
            );
            assert_eq!(a.notifies(), dense.notifies());
            for &i in &plan.channels {
                assert_eq!(
                    a.current_pose().rotation(i),
                    dense.current_pose().rotation(i)
                );
            }
        }
        assert_eq!(a.notify_serial(), 1);
        assert_eq!(
            a.request_full_pose(&bank).unwrap().rotations,
            dense.current_pose.rotations
        );
        assert_eq!(a.prev_pose.rotations, dense.prev_pose.rotations);
        assert_eq!(a.notify_serial(), 1);
    }
}
