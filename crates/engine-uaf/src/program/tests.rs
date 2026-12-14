use super::*;
use crate::{
    MotionBank, MotionWarpingTrait, PhysicsAnimFeedback, PoseJob, SkeletonBankBinding,
    evaluate_pose_jobs,
};
use engine_assets::SkeletonAsset;
use engine_core::EntityId;
use engine_jobs::WorkerPool;
use glam::{DVec3, Mat4, Quat};
use std::path::Path;

fn bank() -> MotionBank {
    MotionBank::load_from_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion"))
        .unwrap()
}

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

fn tick(stack: &TraitStack, ctx: &UafEvalContext, inst: &mut UafInstance) {
    stack.update(ctx, inst);
    stack.evaluate(ctx, inst);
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
            EvaluationGraph::compile(json.as_bytes(), &[]).is_err(),
            "{json}"
        );
    }
}

#[test]
fn traversal_skips_locomotion_but_keeps_root_clock_and_transition_endpoints() {
    let bank = bank();
    let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());
    let mut ctx = context(&bank);
    let mut inst = actor(&bank, 2);
    tick(&stack, &ctx, &mut inst);
    assert_eq!(inst.last_evaluation.samples, 1);
    let old = inst.current_pose.clone();
    ctx.physics = PhysicsAnimFeedback {
        traversal: Some(crate::TraversalPose::test_vault(0.5)),
        ..Default::default()
    };
    inst.foot_lock_world = [Some(DVec3::ONE); 2];
    tick(&stack, &ctx, &mut inst);
    assert_eq!(inst.current_pose.rotations, old.rotations);
    assert_eq!(inst.last_evaluation.samples, 0);
    assert_eq!(inst.foot_lock_world, [None; 2]);
    ctx.dt = 0.04;
    tick(&stack, &ctx, &mut inst);
    assert_eq!(inst.last_evaluation.blend_depth, 1);
    let time = inst.clip_time_s;
    ctx.dt = 0.1;
    tick(&stack, &ctx, &mut inst);
    assert!(inst.clip_time_s > time);
    let stats = inst.last_evaluation;
    let nodes: Vec<_> = bank.graph.evaluation().active_nodes(stats.active).collect();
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
fn shared_subgraph_is_sampled_once_and_blended_on_the_pose_stack() {
    let mut bank = bank();
    let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());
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
    tick(&stack, &ctx, &mut a);
    let stats = a.last_evaluation;
    assert_eq!(
        (stats.cache_hits, stats.samples, stats.blend_depth),
        (1, 1, 1)
    );
    stack
        .matching
        .evaluate(&ctx, &mut b, &mut RootMotionDelta::default());
    let base = b.current_pose.clone();
    UpperBodyOverlayTrait.evaluate(&ctx, &mut b, &mut RootMotionDelta::default());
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
    let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());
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
    tick(&stack, &ctx, &mut a);
    tick(&stack, &ctx, &mut a);
    tick(&stack, &ctx, &mut b);
    assert_eq!(a.last_evaluation.newly_relevant, 0);
    assert!(a.sequence_frames[0] > 0.99);
    assert_eq!(b.sequence_frames[0], 0.);
    assert_eq!(b.current_pose.hip, bank.poses[start].hip);
    a.upper_body_overlay = false;
    tick(&stack, &ctx, &mut a);
    a.upper_body_overlay = true;
    tick(&stack, &ctx, &mut a);
    assert_eq!(a.sequence_frames[0], 0.);
    assert_eq!(
        bank.graph
            .evaluation()
            .active_nodes(a.last_evaluation.newly_relevant)
            .collect::<Vec<_>>(),
        ["cycle"]
    );
    assert!(bank.set_evaluation_graph(b"{}").is_err());
    tick(&stack, &context(&bank), &mut a);
    assert!(a.sequence_frames[0] > 0.);
    bank.set_evaluation_graph(json.as_bytes()).unwrap();
    assert!(stack.update(&context(&bank), &mut a));
    stack.evaluate(&context(&bank), &mut a);
    assert_eq!(a.sequence_frames[0], 0.);
}

#[test]
fn hit_compression_follows_world_up_and_recovers_across_empty_solver_frames() {
    use crate::{AnimTrait, FootIkTrait};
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
            FootIkTrait.evaluate(&ctx, &mut inst, &mut Default::default());
            let delta = ctx.mesh_to_world * inst.current_pose.hip;
            assert!(delta.x.abs() + delta.z.abs() < 1e-6);
            assert!((delta.y - previous).abs() < 0.045);
            previous = delta.y;
            peak = peak.max(-delta.y);
        }
        assert!(peak > 0.17 && previous == 0.);
        ctx.physics.ground_height_offset = 0.12;
        FootIkTrait.evaluate(&ctx, &mut inst, &mut Default::default());
        assert!((ctx.mesh_to_world * inst.current_pose.hip).abs_diff_eq(0.12 * Vec3::Y, 1e-6));
    }
}

#[test]
fn workers_update_every_actor_before_throttling_pose_and_wake_on_impact() {
    let bank = bank();
    let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());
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
        })
        .collect();
    assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 64);
    assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 0);
    for job in &mut jobs[..32] {
        job.ctx.physics.impact_impulse = 5.;
    }
    for job in &mut jobs[32..48] {
        job.ctx.physics.landed = true;
    }
    assert_eq!(evaluate_pose_jobs(&pool, &mut jobs), 48);
    for (i, job) in jobs.iter().enumerate() {
        let a = &job.instance;
        assert_eq!(a.graph.hit_weight > 0., i < 32);
        assert_eq!(a.graph.state == AnimState::Land, (32..48).contains(&i));
        assert_eq!(a.last_evaluation.revision, if i < 48 { 2 } else { 1 });
        assert!(a.palette.iter().all(|m| m.is_finite()));
        assert_eq!(job.ctx.dt, 1. / 60.);
    }
    assert!((jobs[63].instance.graph.time - 3. / 60.).abs() < 1e-6);
}

#[test]
fn full_weight_mask_keeps_lower_body_and_blends_upper_bones() {
    let mut bank = bank();
    let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());
    let (range, clip) = bank.clips().iter().find(|(r, _)| r.len() > 10).unwrap();
    let other = bank.poses[range.start].clone();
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
    tick(&stack, &ctx, &mut inst);
    stack
        .matching
        .evaluate(&ctx, &mut base, &mut RootMotionDelta::default());
    assert_eq!(inst.last_evaluation.samples, 2);
    assert_eq!(inst.current_pose.hip, base.current_pose.hip);
    let mut changed = false;
    for (i, &weight) in bank.upper_body_mask.weights.iter().enumerate() {
        let original = base.current_pose.rotations[i];
        let result = inst.current_pose.rotations[i];
        if weight == 0. {
            assert_eq!(result, original);
        } else {
            assert!(result.abs_diff_eq(original.slerp(other.rotations[i], weight), 1e-5));
            changed |= !result.abs_diff_eq(original, 1e-4);
        }
    }
    assert!(changed);
}

#[test]
fn documented_layer_graph_loads_and_prunes_the_overlay() {
    let mut bank = bank();
    let example = include_str!("../../../../docs/uaf.md")
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    bank.set_evaluation_graph(example.as_bytes()).unwrap();
    let mut inst = actor(&bank, 1);
    let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());
    let ctx = context(&bank);
    tick(&stack, &ctx, &mut inst);
    assert_eq!(inst.last_evaluation.samples, 1);
    inst.upper_body_overlay = true;
    tick(&stack, &ctx, &mut inst);
    assert_eq!(inst.last_evaluation.samples, 2);
    assert_eq!(inst.last_evaluation.blend_depth, 1);
    assert!(
        inst.current_pose
            .rotations
            .iter()
            .all(|q| q.is_normalized())
    );
}
