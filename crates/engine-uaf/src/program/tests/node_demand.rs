use super::*;
use serde_json::json;

// Use the same worker across different masks, cache layouts and parent
// requirements. A skipped consumer must not inherit a previous job's scratch.
#[test]
fn node_demand_follows_shared_consumers_and_mesh_parents_before_sampling() {
    let mut vm = EvaluationVm::default();
    for (case, extra_samples, blends, skipped, hits) in [
        ("hidden", 0, 0, 6, 0),
        ("shared", 4, 4, 0, 2),
        ("mesh", 6, 4, 0, 0),
        ("matching", 0, 0, 3, 0),
    ] {
        let mut bank = bank();
        let skeleton = lod::hierarchy(&bank);
        bank.bone_parents = Some(skeleton.parents.clone());
        let mut nodes = vec![json!({"id":"base","op":"sequence","clip":"walk_41"})];
        if case == "matching" {
            nodes.push(json!({"id":"pair","op":"motion_match"}));
        } else {
            nodes.extend([
                json!({"id":"a","op":"sequence","clip":"run_41","rate":1.1}),
                json!({"id":"b","op":"sequence","clip":"run_42","rate":0.8,
                    "timeline":{"notifies":[{"name":"contact","phase":0.003}]}}),
                if case == "mesh" {
                    json!({"id":"pair","op":"blend","a":"a","b":"b","weight":0.75,
                        "mask":"thigh","rotation_space":"mesh_space"})
                } else {
                    json!({"id":"pair","op":"blend","a":"a","b":"b","weight":0.3})
                },
            ]);
        }
        nodes.push(if case == "shared" {
            // The first use is not visible but owns the unique cache write.
            json!({"id":"out","op":"blend_stack","base":"base","layers":[
                {"input":"pair","weight":0.8,"mask":"hand"},
                {"input":"pair","weight":0.6,"mask":"leg"},
                {"input":"pair","weight":0.45,"mask":"chest","additive":true}
            ]})
        } else {
            let mask = if case == "mesh" { "leg" } else { "hand" };
            json!({"id":"out","op":"blend","a":"base","b":"pair","weight":0.6,"mask":mask})
        });
        let graph = json!({"root":"out","nodes":nodes,"masks":{
            "hand":{"bones":{"wrist_r":1.0}},
            "leg":{"bones":{"knee_r":1.0}},
            "thigh":{"bones":{"thigh_r":0.75}},
            "chest":{"bones":{"chest":0.8}}
        }});
        bank.set_evaluation_graph(&serde_json::to_vec(&graph).unwrap())
            .unwrap();
        let binding = SkeletonBankBinding::build(&skeleton, &bank);
        let plan = binding.distant_lod.as_ref().unwrap();
        let ctx = context(&bank);
        let stack = TraitStack::default();
        let mut dense = actor(&bank, 0);
        dense.mirrored = true;
        let mut partial = dense.clone();
        for frame in 0..4 {
            stack.tick(&ctx, &mut dense);
            bank.graph.evaluation().update(&stack, &ctx, &mut partial);
            vm.evaluate_for_plan(&stack, &ctx, &mut partial, Some(plan));
            assert_eq!(partial.last_update, dense.last_update, "{case} clock");
            assert_eq!(partial.notifies(), dense.notifies(), "{case} events");
            assert_eq!(
                partial.last_root_motion.translation,
                dense.last_root_motion.translation
            );
            assert_eq!(
                partial.last_root_motion.yaw_delta,
                dense.last_root_motion.yaw_delta
            );
            assert_eq!(partial.current_pose().hip(), dense.current_pose().hip());
            for &i in &plan.channels {
                assert_eq!(
                    partial.current_pose().rotation(i),
                    dense.current_pose().rotation(i),
                    "{case} frame {frame} joint {i}"
                );
            }
            let stats = &partial.last_evaluation;
            assert_eq!(
                stats.sampled_rotations,
                plan.channels.len() + extra_samples,
                "{case} samples"
            );
            assert_eq!(stats.blended_rotations, blends, "{case} blends");
            assert_eq!(stats.skipped_tasks, skipped, "{case} skips");
            assert_eq!(stats.cache_hits, hits, "{case} restores");
            assert_eq!(
                stats.task_count + stats.skipped_tasks,
                dense.last_evaluation.task_count
            );
        }
        if case != "matching" {
            assert_eq!(partial.notify_serial(), 1, "{case} notification");
        }
        // Later edits to the actor's cursor must not affect rehydration.
        partial.mirrored = false;
        partial.current_sample = 0;
        partial.sample_fraction = 0.;
        assert_eq!(
            partial.request_pose(&bank, &[8]).unwrap().rotation(8),
            dense.current_pose().rotation(8),
            "{case} partial replay"
        );
        assert_eq!(
            partial.request_full_pose(&bank).unwrap().rotations,
            dense.current_pose.rotations,
            "{case} current replay"
        );
        assert_eq!(
            partial.prev_pose.rotations, dense.prev_pose.rotations,
            "{case} previous replay"
        );
    }
}

/// Exercise real worker batches. An exact consumer changes owners between
/// frames. No other actor may inherit that consumer's plan or sample cursor.
#[test]
fn crowd_demand_matches_full_poses_at_three_scales() {
    let mut bank = bank();
    bank.set_evaluation_graph(br#"{
      "root":"mix","masks":{"accent":{"bones":{"knee_r":0.8,"wrist_l":1.0}}},
      "nodes":[
        {"id":"walk","op":"sequence","clip":"walk_41"},
        {"id":"run","op":"sequence","clip":"run_41","timeline":{"notifies":[{"name":"step","phase":0.003}]}},
        {"id":"mix","op":"blend","a":"walk","b":"run","weight":0.6,"mask":"accent"}
      ]
    }"#).unwrap();
    let skeleton = lod::hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let kept = &binding.distant_lod.as_ref().unwrap().channels;
    let stack = TraitStack::default();
    let pool = WorkerPool::new("demand-crowd", 4);
    for count in [100usize, 1_000, 10_000] {
        let mut actors: Vec<_> = (0..count)
            .map(|i| {
                let mut a = actor(&bank, i as u32);
                a.mirrored = i % 2 != 0;
                a
            })
            .collect();
        let mut reference = actors.clone();
        for full_owner in [count / 2, count - 1] {
            for (all, group) in [(true, &mut reference), (false, &mut actors)] {
                let mut jobs = group
                    .iter_mut()
                    .enumerate()
                    .map(|(i, instance)| {
                        let mut ctx = context(&bank);
                        ctx.dt = 1. / [48., 60., 72., 90.][i % 4];
                        PoseJob {
                            ctx,
                            instance,
                            skeleton: &skeleton,
                            binding: &binding,
                            stack: &stack,
                            interval: 0.,
                            reset: false,
                            force_full_skeleton: all || i == full_owner,
                            bone_lod: 1,
                            mover_active: true,
                        }
                    })
                    .collect::<Vec<_>>();
                assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), count);
            }
            for (i, (a, b)) in actors.iter().zip(&reference).enumerate() {
                let exact = i == full_owner;
                assert_eq!(
                    a.evaluated_channels(),
                    (!exact).then_some(kept.as_ref()),
                    "crowd {count}, actor {i}"
                );
                assert_eq!(
                    a.last_evaluation.sampled_rotations,
                    if exact {
                        2 * bank.bone_names.len()
                    } else {
                        kept.len() + 1
                    },
                    "crowd {count}, actor {i}"
                );
                assert_eq!(a.notifies(), b.notifies());
                assert_eq!(a.notify_serial(), b.notify_serial());
                assert_eq!(a.last_update, b.last_update);
                assert_eq!(a.current_pose().hip(), b.current_pose().hip());
                for &j in kept {
                    assert_eq!(
                        a.current_pose().rotation(j),
                        b.current_pose().rotation(j),
                        "crowd {count}, actor {i}, joint {j}"
                    );
                    assert_eq!(a.previous_pose().rotation(j), b.previous_pose().rotation(j));
                }
                if exact {
                    assert_eq!(a.current_pose.rotations, b.current_pose.rotations);
                }
            }
            assert_eq!(
                actors[0].request_full_pose(&bank).unwrap().rotations,
                reference[0].current_pose.rotations
            );
            assert_eq!(
                actors[0].prev_pose.rotations,
                reference[0].prev_pose.rotations
            );
        }
    }
}
