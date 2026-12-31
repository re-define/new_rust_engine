use super::*;
use crate::PoseQuery;
use glam::Vec3;
use serde_json::json;

#[test]
fn hidden_local_layer_skips_work_but_keeps_its_clock_notify_and_recovery_sample() {
    for (hip, curve) in [(0., false), (0.4, false), (0., true)] {
        let mut bank = bank();
        let mut graph = json!({"root":"layer",
        "masks":{"wrist":{"bones":{"wrist_r":1.0},"hip":hip}},
        "nodes":[
            {"id":"rest","op":"reference"},
            {"id":"wave","op":"sequence","clip":"walk_41",
                "timeline":{"notifies":[{"name":"contact","phase":0.003}]}},
            {"id":"layer","op":"blend","a":"rest","b":"wave","weight":0.5,"mask":"wrist"}
        ]});
        if curve {
            graph["channels"] = json!({"grip":{"default":0.0,"role":"right_hand"}});
            graph["nodes"][1]["tracks"] = json!({"grip":[[0.,1.]]});
        }
        bank.set_evaluation_graph(&serde_json::to_vec(&graph).unwrap())
            .unwrap();
        let skeleton = lod::hierarchy(&bank);
        let binding = SkeletonBankBinding::build(&skeleton, &bank);
        let plan = binding.distant_lod.as_ref().unwrap();
        assert!(!plan.channels.contains(&8));
        let stack = TraitStack::default();
        let ctx = context(&bank);
        let mut dense = actor(&bank, 0);
        let mut sparse = dense.clone();
        let mut vm = EvaluationVm::default();
        let g = bank.graph.evaluation();
        for _ in 0..3 {
            stack.tick(&ctx, &mut dense);
            g.update(&stack, &ctx, &mut sparse);
            vm.evaluate_for_plan(&stack, &ctx, &mut sparse, Some(plan));
            assert_eq!(dense.notifies(), sparse.notifies());
            assert_eq!(dense.sequence_state(0), sparse.sequence_state(0));
            assert_eq!(dense.current_pose.hip, sparse.current_pose().hip());
            assert_eq!(dense.prev_pose.hip, sparse.previous_pose().hip());
            for pose in [sparse.current_pose(), sparse.previous_pose()] {
                assert!(pose.full_rotations().is_none());
                assert_eq!(pose.rotation(0), Some(Quat::IDENTITY));
                assert_eq!(pose.rotation(8), None);
            }
            if curve {
                let grip = g.channel::<f32>("grip").unwrap();
                assert_eq!(sparse.current_pose().channel(grip), Some(0.5));
                assert_eq!(
                    sparse.previous_pose().channel(grip),
                    grip.get(&dense.prev_pose)
                );
            }
            let skipped = hip == 0. && !curve;
            let work = if skipped { 0 } else { plan.channels.len() };
            let stats = &sparse.last_evaluation;
            assert_eq!(stats.skipped_tasks, if skipped { 3 } else { 0 });
            assert_eq!(stats.sampled_rotations, work);
            assert_eq!(stats.blended_rotations, work);
            assert_eq!(
                stats.task_count + stats.skipped_tasks,
                dense.last_evaluation.task_count
            );
            assert_eq!(sparse.current_pose.rotations[8], Quat::IDENTITY);
        }
        assert_ne!(dense.current_pose.rotations[8], Quat::IDENTITY);
        let serial = sparse.notify_serial();
        assert_eq!(serial, 1);
        let evaluation = sparse.last_evaluation.clone();
        // Duplicate Evaluate with a larger request fills both poses, with
        // no second Update or new movement proposal.
        vm.evaluate(&stack, &ctx, &mut sparse);
        assert_eq!(sparse.notify_serial(), serial);
        assert_eq!(sparse.last_evaluation, evaluation);
        for (view, expected) in [
            (sparse.current_pose(), &dense.current_pose),
            (sparse.previous_pose(), &dense.prev_pose),
        ] {
            assert_eq!(view.full_rotations().unwrap(), expected.rotations);
            assert_eq!(view.rotation(8), Some(expected.rotations[8]));
            assert_eq!(view.rotation(usize::MAX), None);
        }
    }
}

#[test]
fn live_search_tracks_mirror_sources_and_rejects_a_changed_schema_until_update() {
    let mut bank = bank();
    let set_query = |bank: &mut MotionBank, bone: &str| {
        bank.set_pose_search(
            &serde_json::to_vec(&json!({"channels":[
                {"feature":{"kind":"bone_rotation","bone":bone},"weight":1.0}
            ]}))
            .unwrap(),
        )
        .unwrap();
    };
    set_query(&mut bank, "elbow_r");
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let plan = binding.distant_lod.as_ref().unwrap();
    for j in [7, 11] {
        assert!(plan.channels.contains(&j));
    }
    assert!(!plan.channels.contains(&8));
    let stack = TraitStack::default();
    let mut sparse = actor(&bank, 0);
    sparse.mirrored = true;
    let mut dense = sparse.clone();
    let mut vm = EvaluationVm::default();
    let trajectory = prediction(Vec3::Z * 1.6);
    let solve = |vm: &mut EvaluationVm,
                 bank: &MotionBank,
                 dense: &mut UafInstance,
                 sparse: &mut UafInstance| {
        let ctx = context(bank);
        stack.tick(&ctx, dense);
        bank.graph.evaluation().update(&stack, &ctx, sparse);
        vm.evaluate_for_plan(&stack, &ctx, sparse, Some(plan));
        let cost = |actor: &UafInstance| {
            bank.channel_costs(&PoseQuery::new(actor, &trajectory), 0)
                .unwrap()
        };
        assert_eq!(cost(dense), cost(sparse));
    };
    solve(&mut vm, &bank, &mut dense, &mut sparse);
    assert!(sparse.evaluated_channels().is_some());
    set_query(&mut bank, "wrist_r");
    assert!(
        bank.match_pose(&PoseQuery::new(&sparse, &trajectory))
            .is_none()
    );
    solve(&mut vm, &bank, &mut dense, &mut sparse);
    assert!(sparse.evaluated_channels().is_none());
    assert_eq!(sparse.current_pose.rotations, dense.current_pose.rotations);
}

#[test]
fn corrected_shared_pose_restores_each_endpoint_with_its_own_modifier_inputs() {
    let mut bank = bank();
    bank.set_evaluation_graph(
        br#"{"root":"out","nodes":[
        {"id":"base","op":"sequence","clip":"walk_41"},
        {"id":"arms","op":"upper_body","input":"base"},
        {"id":"mix","op":"blend","a":"base","b":"arms","weight":0.4},
        {"id":"out","op":"foot_ik","input":"mix"}
    ]}"#,
    )
    .unwrap();
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let plan = binding.distant_lod.as_ref().unwrap();
    let stack = TraitStack::default();
    let mut dense = actor(&bank, 0);
    dense.upper_body_overlay = true;
    let mut sparse = dense.clone();
    let mut vm = EvaluationVm::default();
    let g = bank.graph.evaluation();
    for offset in [0.07, -0.13, 0.16] {
        let mut ctx = context(&bank);
        ctx.physics.ground_height_offset = offset;
        ctx.leg_bone_lengths[0][0] += offset;
        for a in [&mut dense, &mut sparse] {
            a.phase_offset = offset * 4.;
        }
        stack.tick(&ctx, &mut dense);
        g.update(&stack, &ctx, &mut sparse);
        vm.evaluate_for_plan(&stack, &ctx, &mut sparse, Some(plan));
        let stats = &sparse.last_evaluation;
        assert_eq!(stats.cache_hits, 1);
        assert_eq!(stats.sampled_rotations, plan.channels.len());
        assert_eq!(stats.blended_rotations, plan.channels.len());
        assert_eq!(sparse.current_pose.hip, dense.current_pose.hip);
        for &j in &plan.channels {
            assert_eq!(
                sparse.current_pose.rotations[j],
                dense.current_pose.rotations[j]
            );
        }
    }
    sparse.phase_offset = 11.;
    sparse.upper_body_overlay = false;
    assert!(sparse.ensure_full_pose(&bank));
    assert_eq!(sparse.current_pose.rotations, dense.current_pose.rotations);
    assert_eq!(sparse.prev_pose.rotations, dense.prev_pose.rotations);
    assert_ne!(
        sparse.current_pose.rotations[6],
        sparse.prev_pose.rotations[6]
    );
}
