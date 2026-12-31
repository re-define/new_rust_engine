use super::*;
use std::sync::Mutex;

// An extension can use any current input bone, even when it needs no pose history.
struct CopyRotation {
    from: usize,
    to: usize,
    observed: Arc<Mutex<Vec<CompactPose>>>,
}

impl AnimOp for CopyRotation {
    fn history_scope(&self) -> crate::HistoryScope {
        crate::HistoryScope::Disabled
    }

    fn signature(&self) -> OpSignature {
        OpSignature {
            inputs: 1,
            ..Default::default()
        }
    }

    fn evaluate_values(&self, _: &UafEvalContext, inputs: &[CompactPose], out: &mut CompactPose) {
        out.rotations[self.to] = inputs[0].rotations[self.from];
        self.observed.lock().unwrap().push(inputs[0].clone());
    }
}

#[test]
fn opaque_input_is_complete_without_widening_its_masked_sibling_or_replaying_effects() {
    let mut bank = bank();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let log = observed.clone();
    let mut registry = TraitRegistry::default();
    registry
        .register_operation("copy_rotation", move |[from, to]: [String; 2], bindings| {
            let index = |name: &str| {
                bindings
                    .bones
                    .iter()
                    .position(|bone| bone == name)
                    .ok_or_else(|| anyhow::anyhow!("missing bone {name}"))
            };
            Ok(CopyRotation {
                from: index(&from)?,
                to: index(&to)?,
                observed: log.clone(),
            })
        })
        .unwrap();
    bank.set_graph_with_registry(
        br#"{
        "root":"out","masks":{"accent":{"bones":{"knee_r":1.0,"wrist_l":0.8}}},
        "nodes":[
            {"id":"walk","op":"sequence","clip":"walk_41"},
            {"id":"drive","op":"operation","name":"copy_rotation",
             "params":["wrist_r","chest"],"inputs":["walk"]},
            {"id":"run","op":"sequence","clip":"run_42"},
            {"id":"out","op":"blend","a":"drive","b":"run","weight":0.6,"mask":"accent"}
        ]
    }"#,
        &registry,
    )
    .unwrap();
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let plan = binding.distant_lod.as_ref().unwrap();
    let [wrist, chest, knee, left] =
        ["wrist_r", "chest", "knee_r", "wrist_l"].map(|name| bank.bank_bone_index(name).unwrap());
    assert!(plan.channels.contains(&chest) && plan.channels.contains(&knee));
    assert!(!plan.channels.contains(&wrist) && !plan.channels.contains(&left));

    let ctx = context(&bank);
    let stack = TraitStack::default();
    let mut dense = actor(&bank, 0);
    let mut sparse = dense.clone();
    let mut vm = EvaluationVm::default();
    for _ in 0..3 {
        stack.tick(&ctx, &mut dense);
        assert_eq!(observed.lock().unwrap().len(), 1);
        bank.graph.evaluation().update(&stack, &ctx, &mut sparse);
        vm.evaluate_for_plan(&stack, &ctx, &mut sparse, Some(plan));
        vm.evaluate_for_plan(&stack, &ctx, &mut sparse, Some(plan));
        let calls = std::mem::take(&mut *observed.lock().unwrap());
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].rotations, calls[1].rotations);
        assert_eq!(calls[0].hip, calls[1].hip);
        let input = &calls[0].rotations;
        assert_ne!(input[wrist], Quat::IDENTITY);
        assert_eq!(sparse.current_pose().rotation(chest), Some(input[wrist]));
        for j in [knee, left] {
            assert_ne!(dense.current_pose().rotation(j), Some(input[j]));
        }
        for &j in &plan.channels {
            assert_eq!(
                sparse.current_pose().rotation(j),
                dense.current_pose().rotation(j)
            );
        }
        let bones = bank.bone_names.len();
        let work = sparse.last_evaluation.sampled_rotations;
        assert_eq!(
            work,
            bones + 1,
            "only the knee is requested on the pure path"
        );
        assert_eq!(sparse.current_pose().rotation(left), None);
        let mut probe = sparse.clone();
        let view = probe.request_pose(&bank, &[left]).unwrap();
        assert_eq!(view.rotation(left), dense.current_pose().rotation(left));
        assert_eq!(view.rotation(wrist), None);
        assert_eq!(
            probe.previous_pose().rotation(left),
            dense.previous_pose().rotation(left)
        );
        assert!(observed.lock().unwrap().is_empty());
    }
    assert!(sparse.ensure_full_pose(&bank));
    assert!(observed.lock().unwrap().is_empty());
    for (actual, expected) in [
        (sparse.current_pose(), dense.current_pose()),
        (sparse.previous_pose(), dense.previous_pose()),
    ] {
        assert_eq!(
            actual.full_rotations().unwrap(),
            expected.full_rotations().unwrap()
        );
        assert_eq!(actual.hip(), expected.hip());
    }
}
