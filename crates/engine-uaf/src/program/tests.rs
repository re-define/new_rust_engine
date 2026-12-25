mod dynamic;
mod interfaces;
mod link;
mod lod;
mod machine;
mod playback;
mod search;
mod simulation;
mod uaf_ue6;
mod values;
use super::*;
use crate::test_motion::bank;
use crate::{MotionBank, PhysicsAnimFeedback, PoseJob, SkeletonBankBinding, evaluate_pose_jobs};
use engine_assets::SkeletonAsset;
use engine_core::EntityId;
use engine_jobs::WorkerPool;
use glam::{DVec3, Mat4, Quat};

fn actor(bank: &MotionBank, id: u32) -> UafInstance {
    let mut inst = UafInstance::new(EntityId::new(id, 1), bank.bone_names.len(), 0., false);
    inst.desired_clip_range = bank.sample_range_by_prefix("walk");
    inst
}

fn context(bank: &MotionBank) -> UafEvalContext<'_> {
    UafEvalContext {
        dt: 1. / 60.,
        world_pos: DVec3::ZERO,
        world_rot: Quat::IDENTITY,
        mesh_to_world: Quat::IDENTITY,
        trajectory: Default::default(),
        warp_targets: &[],
        physics: PhysicsAnimFeedback {
            grounded: true,
            ..Default::default()
        },
        bank,
        leg_bone_lengths: [[0.42, 0.42]; 2],
    }
}

#[test]
fn rejects_bad_links_cycles_unknown_fields_and_unreachable_nodes() {
    for nodes in [
        r#"{"id":"a","op":"motion_match"},{"id":"a","op":"hit","input":"a"}"#,
        r#"{"id":"a","op":"hit","input":"missing"}"#,
        r#"{"id":"a","op":"hit","input":"b"},{"id":"b","op":"hit","input":"a"}"#,
        r#"{"id":"a","op":"motion_match"},{"id":"b","op":"previous"}"#,
        r#"{"id":"a","op":"hit","input":"b","typo":3},{"id":"b","op":"motion_match"}"#,
        r#"{"id":"a","op":"blend","a":"b","b":"b","weight":1.1},{"id":"b","op":"previous"}"#,
        r#"{"id":"a","op":"sequence","clip":"missing"}"#,
        r#"{"id":"a","op":"foot_ik","input":"b"},{"id":"b","op":"foot_ik","input":"c"},{"id":"c","op":"previous"}"#,
    ] {
        let json = format!(r#"{{"root":"a","nodes":[{nodes}]}}"#);
        assert!(
            EvaluationGraph::compile(json.as_bytes(), &[], &[], &[], &TraitRegistry::default())
                .is_err(),
            "{json}"
        );
    }
}

#[test]
fn traversal_skips_locomotion_but_keeps_root_clock_and_transition_endpoints() {
    let bank = bank();
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    let mut inst = actor(&bank, 2);
    stack.tick(&ctx, &mut inst);
    assert_eq!(inst.last_evaluation.samples, 1);
    let old = inst.current_pose.clone();
    ctx.physics = PhysicsAnimFeedback {
        traversal: Some(crate::TraversalPose::test_vault(0.5)),
        ..Default::default()
    };
    inst.foot_lock_world = [Some(DVec3::ONE); 2];
    stack.tick(&ctx, &mut inst);
    assert_eq!(inst.current_pose.rotations, old.rotations);
    assert_eq!(inst.last_evaluation.samples, 0);
    assert_eq!(inst.foot_lock_world, [None; 2]);
    ctx.dt = 0.04;
    stack.tick(&ctx, &mut inst);
    assert_eq!(inst.last_evaluation.blend_depth, 1);
    let time = inst.clip_time_s;
    ctx.dt = 0.1;
    stack.tick(&ctx, &mut inst);
    assert!(inst.clip_time_s > time);
    let stats = inst.last_evaluation;
    let nodes: Vec<_> = bank
        .graph
        .evaluation()
        .active_nodes(&stats.active)
        .collect();
    assert!(nodes.contains(&"action") && !nodes.contains(&"stride") && !nodes.contains(&"ground"));
    assert_eq!((stats.samples, stats.blend_depth), (1, 0));
    let mut expected = CompactPose::identity(bank.bone_names.len());
    bank.graph.sample_action(
        inst.graph.traversal_sample(&bank, &ctx.physics).unwrap(),
        &mut expected,
    );
    assert_eq!(inst.current_pose.rotations, expected.rotations);
    assert_eq!(inst.current_pose.hip, expected.hip);
}

#[test]
fn identical_blend_inputs_compile_to_a_single_sample_without_a_cache_write() {
    let mut bank = bank();
    bank.set_evaluation_graph(
        br#"{"root":"out","nodes":[
        {"id":"out","op":"blend","a":"pose","b":"pose","weight":0.5},
        {"id":"pose","op":"motion_match"}
    ]}"#,
    )
    .unwrap();
    let mut inst = actor(&bank, 1);
    TraitStack::default().tick(&context(&bank), &mut inst);
    assert_eq!(inst.last_evaluation.task_count, 1);
    assert_eq!(inst.last_evaluation.samples, 1);
}

#[test]
fn shared_subgraph_is_sampled_once_and_blended_on_the_pose_stack() {
    let mut bank = bank();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 1);
    let mut b = a.clone();
    a.upper_body_overlay = true;
    b.upper_body_overlay = true;
    bank.set_evaluation_graph(
        br#"{"root":"out","nodes":[
        {"id":"out","op":"blend","a":"pose","b":"wave","weight":0.4},
        {"id":"wave","op":"upper_body","input":"pose"},
        {"id":"pose","op":"motion_match"}]}"#,
    )
    .unwrap();
    let ctx = context(&bank);
    stack.tick(&ctx, &mut a);
    let stats = a.last_evaluation;
    assert_eq!(
        (stats.cache_hits, stats.samples, stats.blend_depth),
        (1, 1, 1)
    );
    stack.update(&ctx, &mut b);
    b.sample_current(&bank);
    let base = b.current_pose.clone();
    UpperBodyOverlayTrait::apply(&ctx, &mut b);
    assert!(base.rotations != b.current_pose.rotations);
    for ((x, y), out) in base
        .rotations
        .iter()
        .zip(b.current_pose.rotations)
        .zip(a.current_pose.rotations)
    {
        assert!(x.slerp(y, 0.4).abs_diff_eq(out, 1e-5));
    }
}

#[test]
fn sequence_clocks_are_per_actor_and_restart_on_reactivation_or_rebind() {
    let mut bank = bank();
    let stack = TraitStack::default();
    let (range, clip) = bank.clips().iter().find(|(r, _)| r.len() > 10).unwrap();
    let start = range.start;
    let json = serde_json::json!({"root":"choose","nodes":[
        {"id":"choose","op":"blend","a":"base","b":"cycle","weight":"overlay"},
        {"id":"base","op":"motion_match"},
        {"id":"cycle","op":"sequence","clip":clip,"rate":1.0}
    ]})
    .to_string();
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    let mut a = actor(&bank, 1);
    let mut b = actor(&bank, 2);
    a.upper_body_overlay = true;
    b.upper_body_overlay = true;
    let mut ctx = context(&bank);
    ctx.dt = 1. / bank.fps;
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut b);
    assert_eq!(a.last_evaluation.newly_relevant.word(0), 0);
    assert!(a.sequence_frame(0).unwrap() > 0.99);
    assert_eq!(b.sequence_frame(0).unwrap(), 0.);
    assert_eq!(b.current_pose.hip, bank.poses[start].hip);
    a.upper_body_overlay = false;
    stack.tick(&ctx, &mut a);
    a.upper_body_overlay = true;
    stack.tick(&ctx, &mut a);
    assert_eq!(a.sequence_frame(0).unwrap(), 0.);
    assert_eq!(
        bank.graph
            .evaluation()
            .active_nodes(&a.last_evaluation.newly_relevant)
            .collect::<Vec<_>>(),
        ["cycle"]
    );
    assert!(bank.set_evaluation_graph(b"{}").is_err());
    stack.tick(&context(&bank), &mut a);
    assert!(a.sequence_frame(0).unwrap() > 0.);
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    assert!(stack.update(&context(&bank), &mut a));
    stack.evaluate(&context(&bank), &mut a);
    assert_eq!(a.sequence_frame(0).unwrap(), 0.);
}

#[test]
fn hit_compression_follows_world_up_and_recovers_across_empty_solver_frames() {
    use glam::Vec3;
    let bank = bank();
    for mount in [
        Quat::IDENTITY,
        Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
    ] {
        let mut ctx = context(&bank);
        ctx.world_rot = Quat::from_rotation_y(1.2);
        ctx.mesh_to_world = ctx.world_rot * mount;
        ctx.dt = 1. / 120.;
        let mut inst = actor(&bank, 0);
        let mut previous = 0.;
        let mut peak = 0_f32;
        for i in 0..50 {
            ctx.physics.impact_impulse = if i == 0 { 8. } else { 0. };
            ctx.physics.impact_end = (i % 2 == 0).then_some(ctx.physics.impact_impulse);
            inst.graph
                .advance(&bank, &ctx.physics, ctx.dt, &inst.current_pose);
            inst.current_pose.hip = Vec3::ZERO;
            FootIkTrait::apply(&ctx, &mut inst);
            let delta = ctx.mesh_to_world * inst.current_pose.hip;
            assert!(delta.x.abs() + delta.z.abs() < 1e-6);
            assert!((delta.y - previous).abs() < 0.045);
            previous = delta.y;
            peak = peak.max(-delta.y);
        }
        assert!(peak > 0.17 && previous == 0.);
        ctx.physics.ground_height_offset = 0.12;
        FootIkTrait::apply(&ctx, &mut inst);
        assert!((ctx.mesh_to_world * inst.current_pose.hip).abs_diff_eq(0.12 * Vec3::Y, 1e-6));
    }
}

#[test]
fn workers_update_every_actor_before_throttling_pose_and_wake_on_impact() {
    let bank = bank();
    let stack = TraitStack::default();
    let pool = WorkerPool::new("pose-test", 3);
    let skeleton = SkeletonAsset {
        name: "test".into(),
        joint_names: bank.bone_names[..2].to_vec(),
        parents: vec![None, Some(0)],
        inverse_bind_matrices: vec![Mat4::IDENTITY; 2],
        bind_local_transforms: vec![Mat4::IDENTITY; 2],
    };
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let mut actors: Vec<_> = (0..64).map(|i| actor(&bank, i)).collect();
    let mut jobs: Vec<_> = actors
        .iter_mut()
        .map(|instance| PoseJob {
            ctx: context(&bank),
            instance,
            skeleton: &skeleton,
            binding: &binding,
            stack: &stack,
            interval: 0.25,
            reset: false,
            force_full_skeleton: false,
            bone_lod: 0,
            mover_active: true,
        })
        .collect();
    assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 64);
    let due = evaluate_pose_jobs(&pool, &mut jobs);
    assert!((3..=6).contains(&due));
    let before: Vec<_> = jobs
        .iter()
        .map(|j| j.instance.last_evaluation.revision)
        .collect();
    for job in &mut jobs[..32] {
        job.ctx.physics.impact_impulse = 5.;
    }
    for job in &mut jobs[32..48] {
        job.ctx.physics.landed = true;
    }
    let refreshed = evaluate_pose_jobs(&pool, &mut jobs);
    assert!((48..=51).contains(&refreshed));
    for (i, job) in jobs.iter().enumerate() {
        let a = &job.instance;
        assert_eq!(a.graph.hit_weight > 0., i < 32);
        assert_eq!(a.graph.state == AnimState::LAND, (32..48).contains(&i));
        if i < 48 {
            assert_eq!(a.last_evaluation.revision, before[i] + 1);
            assert_eq!(a.display_age_s(), 0.);
        } else {
            assert!((1..=2).contains(&a.last_evaluation.revision));
        }
        assert!(a.palette.iter().all(|m| m.is_finite()));
        assert_eq!(job.ctx.dt, 1. / 60.);
    }
    assert!((jobs[63].instance.graph.time - 3. / 60.).abs() < 1e-6);
}

#[test]
fn full_weight_mask_keeps_lower_body_and_blends_upper_bones() {
    let mut bank = bank();
    let stack = TraitStack::default();
    let (range, clip) = bank.clips().iter().find(|(r, _)| r.len() > 10).unwrap();
    let other_sample = range.start;
    let json = serde_json::json!({"root":"layer","nodes":[
        {"id":"layer","op":"blend","a":"base","b":"action","weight":1.0,"mask":"upper_body"},
        {"id":"base","op":"motion_match"},
        {"id":"action","op":"sequence","clip":clip}
    ]});
    bank.set_evaluation_graph(json.to_string().as_bytes())
        .unwrap();
    let mut inst = actor(&bank, 5);
    let mut base = inst.clone();
    let ctx = context(&bank);
    stack.tick(&ctx, &mut inst);
    stack.update(&ctx, &mut base);
    base.sample_current(&bank);
    assert_eq!(inst.last_evaluation.samples, 2);
    assert_eq!(inst.current_pose.hip, base.current_pose.hip);
    let other_rotations = bank.pose_rotations(other_sample);
    let mut changed = false;
    for (i, &weight) in bank.upper_body_mask.weights.iter().enumerate() {
        let original = base.current_pose.rotations[i];
        let result = inst.current_pose.rotations[i];
        if weight == 0. {
            assert_eq!(result, original);
        } else {
            assert!(result.abs_diff_eq(original.slerp(other_rotations[i], weight), 1e-5));
            changed |= !result.abs_diff_eq(original, 1e-4);
        }
    }
    assert!(changed);
}

#[test]
fn documented_layer_graph_loads_and_prunes_the_overlay() {
    let mut bank = bank();
    let example = include_str!("../../../../docs/modules/engine-uaf.md")
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    bank.set_evaluation_graph(example.as_bytes()).unwrap();
    let mut inst = actor(&bank, 1);
    let stack = TraitStack::default();
    let ctx = context(&bank);
    stack.tick(&ctx, &mut inst);
    assert_eq!(inst.last_evaluation.samples, 1);
    inst.upper_body_overlay = true;
    stack.tick(&ctx, &mut inst);
    assert_eq!(inst.last_evaluation.samples, 2);
    assert_eq!(inst.last_evaluation.blend_depth, 1);
    assert!(
        inst.current_pose
            .rotations
            .iter()
            .all(|q| q.is_normalized())
    );
}

#[test]
fn documented_stride_graph_follows_the_same_fraction_of_the_marker_interval() {
    let mut bank = bank();
    let example = include_str!("../../../../docs/modules/engine-uaf.md")
        .split("```json")
        .nth(2)
        .unwrap()
        .split_once("```")
        .unwrap()
        .0;
    bank.set_evaluation_graph(example.as_bytes()).unwrap();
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
    stack.tick(&context(&bank), &mut a);
    assert_eq!(events(&a), vec![("contact".into(), NotifyKind::End)]);
    assert_eq!(a.dropped_notifies(), 0);
}

#[test]
fn external_traits_share_compilation_but_own_state_and_follow_relevance() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Offset(f32, Arc<AtomicUsize>);
    impl PoseTrait for Offset {
        fn state_size(&self) -> usize {
            1
        }
        fn on_enter(&self, info: &TraitUpdate<'_, '_>, s: &mut [f32]) {
            assert!(info.newly_relevant);
            s[0] = self.0;
        }
        fn pre_update(&self, info: &TraitUpdate<'_, '_>, s: &mut [f32]) {
            s[0] += info.weight;
        }
        fn post_update(&self, _: &TraitUpdate<'_, '_>, s: &mut [f32]) {
            s[0] += 2.;
        }
        fn on_exit(&self, _: &mut [f32]) {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        fn evaluate(&self, _: &UafEvalContext, state: &[f32], pose: &mut CompactPose) {
            pose.hip.x += state[0];
        }
    }
    let mut bank = bank();
    let mut registry = TraitRegistry::default();
    let exits = Arc::new(AtomicUsize::new(0));
    let counter = exits.clone();
    registry
        .register("offset", move |p: f32, _| Ok(Offset(p, counter.clone())))
        .unwrap();
    let json = br#"{"root":"layer","nodes":[
       {"id":"layer","op":"blend","a":"base","b":"stack","weight":"overlay"},
       {"id":"base","op":"reference"},
       {"id":"stack","op":"trait_stack","input":"base","traits":[
           {"name":"offset","params":1.0},{"name":"offset","params":3.0}]}
    ]}"#;
    assert!(bank.set_evaluation_graph(json).is_err());
    bank.set_graph_with_registry(json, &registry).unwrap();
    let stack = TraitStack::default();
    let mut a = actor(&bank, 0);
    let mut b = actor(&bank, 1);
    a.upper_body_overlay = true;
    b.upper_body_overlay = true;
    stack.tick(&context(&bank), &mut a);
    stack.tick(&context(&bank), &mut a);
    stack.tick(&context(&bank), &mut b);
    assert_eq!((a.current_pose.hip.x, b.current_pose.hip.x), (16., 10.));
    a.upper_body_overlay = false;
    stack.tick(&context(&bank), &mut a);
    assert_eq!(a.current_pose.hip.x, 0.);
    assert_eq!(exits.load(Ordering::Relaxed), 2);
    bank.set_graph_with_registry(json, &registry).unwrap();
    stack.tick(&context(&bank), &mut b);
    assert_eq!(b.current_pose.hip.x, 10.);
    assert_eq!(exits.load(Ordering::Relaxed), 4);
}

#[test]
fn stack_prunes_covered_layers_and_resolves_named_masks_before_playback() {
    let mut bank = bank();
    let (range, name) = bank.clips()[0].clone();
    let bone = bank.bone_names[3].clone();
    let mut json = serde_json::json!({"root":"stack",
    "masks":{"neck":{"bones":{(bone):0.6},"hip":0.4}},
    "nodes":[
        {"id":"base","op":"motion_match"},
        {"id":"neutral","op":"reference"},
        {"id":"turn","op":"sequence","clip":name},
        {"id":"stack","op":"blend_stack","base":"base","layers":[
            {"input":"neutral","weight":1.0},
            {"input":"turn","weight":0.5,"mask":"neck"}
        ]}
    ]});
    bank.set_evaluation_graph(json.to_string().as_bytes())
        .unwrap();
    let mut a = actor(&bank, 1);
    let stack = TraitStack::default();
    a.desired_clip_range = None;
    a.search_cooldown_s = -1.;
    stack.tick(&context(&bank), &mut a);
    assert!(a.last_update.locomotion_background && a.search_cooldown_s < 0.);
    assert_eq!(a.last_evaluation.samples, 1);
    let pose = &bank.poses[range.start];
    let pose_rots = bank.pose_rotations(range.start);
    assert_eq!(a.current_pose.rotations[0], Quat::IDENTITY);
    assert!(
        a.current_pose.rotations[3].abs_diff_eq(Quat::IDENTITY.slerp(pose_rots[3], 0.3), 1e-6)
    );
    assert!(a.current_pose.hip.abs_diff_eq(pose.hip * 0.2, 1e-6));
    json["masks"]["neck"]["bones"]["bad"] = 1.into();
    assert!(
        bank.set_evaluation_graph(json.to_string().as_bytes())
            .is_err()
    );
    json["nodes"][2]["timeline"] = serde_json::json!({"markers":[{"name":"a","phase":1.1}]});
    json["masks"]["neck"]["bones"] = serde_json::json!({});
    assert!(
        bank.set_evaluation_graph(json.to_string().as_bytes())
            .is_err()
    );
}

#[test]
fn uniform_masks_cull_only_fully_hidden_inputs_and_preserve_fractional_weight() {
    let mut bank = bank();
    let (clip, name) = bank.clips()[0].clone();
    let stack = TraitStack::default();
    for level in [0., 0.25, 1.] {
        let graph = serde_json::json!({"root":"out",
        "masks":{"uniform":{"hip":level,"default":level}},
        "nodes":[
            {"id":"base","op":"reference"},
            {"id":"source","op":"sequence","clip":name,
             "timeline":{"notifies":[{"name":"entry","phase":0.0}]}},
            {"id":"out","op":"blend","a":"base","b":"source","weight":1.0,"mask":"uniform"}
        ]});
        bank.set_evaluation_graph(graph.to_string().as_bytes())
            .unwrap();
        let mut a = actor(&bank, 0);
        stack.tick(&context(&bank), &mut a);
        assert_eq!(a.notifies().len(), usize::from(level > 0.));
        assert_eq!(a.last_update.active.contains(0), level < 1.);
        assert_eq!(a.last_update.active.contains(1), level > 0.);
        assert!(
            a.current_pose
                .hip
                .abs_diff_eq(bank.poses[clip.start].hip * level, 1e-6)
        );
    }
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

#[test]
fn warping_uses_the_matched_target_window_and_stops_at_zero_delta() {
    use crate::{MotionWarpingTrait, WarpMode, WarpTarget, WarpWindow};
    use glam::{Vec2, Vec3};
    let mut bank = bank();
    let clip = bank
        .clips()
        .iter()
        .find(|(r, _)| r.len() > 40)
        .unwrap()
        .0
        .clone();
    for (i, travel) in bank.cumulative_root_xz[clip.clone()].iter_mut().enumerate() {
        *travel = Vec2::Y * i as f32 / bank.fps;
    }
    let mut actor = actor(&bank, 1);
    actor.current_sample = clip.start;
    let step = RootMotionDelta {
        translation: Vec3::Z * 0.1,
        yaw_delta: 0.,
    };
    let target = WarpTarget::new("land", DVec3::Z * 2., Quat::IDENTITY);
    let mut ctx = context(&bank);
    ctx.dt = 0.1;
    ctx.warp_targets = std::slice::from_ref(&target);
    let mut warper = MotionWarpingTrait {
        windows: vec![
            WarpWindow::new("missing", 0., 0.2, WarpMode::SkewWarp),
            WarpWindow::new("land", 0., 1.0, WarpMode::SkewWarp),
        ],
    };
    let delta = warper.warp_root_motion(&ctx, &actor, step);
    assert!(delta.translation.abs_diff_eq(Vec3::Z * 0.2, 1e-6));
    warper.windows.remove(0);
    assert_eq!(
        warper.warp_root_motion(&ctx, &actor, step).translation,
        delta.translation
    );
    ctx.dt = 0.;
    actor.clip_time_s = 1.;
    let paused = warper.warp_root_motion(&ctx, &actor, Default::default());
    assert_eq!(paused.translation, Vec3::ZERO);
    assert_eq!(paused.yaw_delta, 0.);
}

#[test]
fn a_cut_captures_the_stack_duration_and_evaluate_does_not_advance_it() {
    let bank = bank();
    let mut stack = TraitStack::default();
    let mut inst = actor(&bank, 1);
    let ctx = context(&bank);
    stack.tick(&ctx, &mut inst);
    stack.inertialization.default_duration_s = 0.31;
    inst.desired_clip_range = Some(bank.sample_range_by_prefix("run").unwrap());
    stack.update(&ctx, &mut inst);
    assert_eq!(inst.hermite_duration_s, 0.31);
    let elapsed = inst.hermite_elapsed_s;
    stack.inertialization.default_duration_s = 0.19;
    stack.evaluate(&ctx, &mut inst);
    stack.evaluate(&ctx, &mut inst);
    assert_eq!(inst.hermite_elapsed_s, elapsed);
    assert_eq!(inst.hermite_duration_s, 0.31);
}

#[test]
fn compiled_graph_combines_explicit_implicit_and_extension_history_readers() {
    use crate::HistoryScope::*;
    let mut bank = bank();
    assert_eq!(bank.graph.evaluation().history_scope(true), Feet);
    assert_eq!(bank.graph.evaluation().history_scope(false), Disabled);
    bank.set_evaluation_graph(br#"{"root":"p","nodes":[{"id":"p","op":"reference"}]}"#)
        .unwrap();
    assert_eq!(bank.graph.evaluation().history_scope(true), Disabled);
    bank.set_evaluation_graph(
        br#"{"history":"post_ik","root":"p","nodes":[{"id":"p","op":"reference"}]}"#,
    )
    .unwrap();
    assert_eq!(bank.graph.evaluation().history_scope(false), Full);
    struct Reader(crate::HistoryScope);
    impl AnimationTrait for Reader {
        type State = ();
        fn history_scope(&self) -> crate::HistoryScope {
            self.0
        }
    }
    let mut registry = TraitRegistry::default();
    registry
        .register_node("feet", |(): (), _| Ok(Reader(Feet)))
        .unwrap();
    registry
        .register_node("off", |(): (), _| Ok(Reader(Disabled)))
        .unwrap();
    bank.set_graph_with_registry(br#"{"root":"p","nodes":[{"id":"p","op":"reference","traits":[{"name":"feet"},{"name":"off"}]}]}"#,&registry).unwrap();
    assert_eq!(bank.graph.evaluation().history_scope(false), Feet);
}
