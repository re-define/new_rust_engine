use super::*;
use glam::Vec3;

fn animated_bank() -> MotionBank {
    let mut bank = bank();
    bank.set_evaluation_graph(
        br#"{"root":"walk","nodes":[
        {"id":"walk","op":"sequence","clip":"walk_41",
         "timeline":{"notifies":[{"name":"foot","phase":0.003}]}}
    ]}"#,
    )
    .unwrap();
    bank
}

pub(super) fn hierarchy(bank: &MotionBank) -> SkeletonAsset {
    // Root, torso/head, two arms and two legs. Deliberately omit the head and
    // toes from one skin. Contact chains must remain exact without the tips
    // appearing in the mesh weights.
    let parents: [i32; 21] = [
        -1, 0, 1, 2, 3, 2, 5, 6, 7, 2, 9, 10, 11, 0, 13, 14, 15, 0, 17, 18, 19,
    ];
    let n = parents.len();
    assert_eq!(bank.bone_names.len(), n);
    let mut transforms = vec![Mat4::IDENTITY; n];
    let mut bind = vec![Mat4::IDENTITY; n];
    for (j, &parent) in parents.iter().enumerate() {
        transforms[j] = Mat4::from_translation(match j {
            0 => Vec3::Y,
            13 => Vec3::X * 0.12,
            17 => -Vec3::X * 0.12,
            14 | 15 | 18 | 19 => -Vec3::Y * 0.4,
            _ => Vec3::new(0.1, 0.13, 0.03),
        });
        bind[j] = if parent < 0 {
            transforms[j]
        } else {
            bind[parent as usize] * transforms[j]
        };
    }
    SkeletonAsset {
        name: "test".into(),
        joint_names: bank.bone_names.clone(),
        bind_local_transforms: transforms,
        inverse_bind_matrices: bind.into_iter().map(|m| m.inverse()).collect(),
        parents: parents
            .into_iter()
            .map(|p| (p >= 0).then_some(p as u16))
            .collect(),
    }
}

#[test]
fn plan_closes_parents_and_ik_and_rejects_invalid_indices_without_mutating() {
    let bank = bank();
    let mut skeleton = hierarchy(&bank);
    let mut binding = SkeletonBankBinding::build(&skeleton, &bank)
        .with_required_joints(&skeleton, [4, 4])
        .unwrap();
    let kept = binding.required_joints().unwrap().to_vec();
    assert_eq!(
        kept,
        (0..21).filter(|&j| j != 16 && j != 20).collect::<Vec<_>>()
    );
    assert!(binding.set_required_joints(&skeleton, [21]).is_err());
    assert!(binding.set_required_joints(&skeleton, []).is_err());
    skeleton.parents[7] = Some(8);
    assert!(binding.set_required_joints(&skeleton, [0]).is_err());
    assert_eq!(binding.required_joints().unwrap(), kept);
    skeleton.parents[7] = Some(6);
    binding.set_required_joints(&skeleton, [16, 20, 4]).unwrap();
    assert!(binding.required_joints().is_none());
}

#[test]
fn sparse_fk_matches_interpolated_dense_contacts_and_fills_new_sockets_without_ticking() {
    let bank = bank();
    let skeleton = hierarchy(&bank);
    let dense = SkeletonBankBinding::build(&skeleton, &bank);
    let sparse = dense.clone().with_required_joints(&skeleton, [2]).unwrap();
    let kept = sparse.required_joints().unwrap();
    let stack = TraitStack::default();
    let pool = WorkerPool::new("lod", 2);
    let mut full = actor(&bank, 16);
    let mut partial = full.clone();
    let mut jobs =
        [(&mut full, &dense), (&mut partial, &sparse)].map(|(instance, binding)| PoseJob {
            ctx: context(&bank),
            instance,
            skeleton: &skeleton,
            binding,
            stack: &stack,
            interval: 1. / 15.,
            reset: false,
            force_full_skeleton: false,
            bone_lod: 0,
            mover_active: true,
        });
    let mut skipped = 0;
    for i in 0..55 {
        for job in &mut jobs {
            job.ctx.world_pos.z = i as f64 * 0.006;
            job.ctx.physics.velocity = Vec3::Z * 1.6;
        }
        let due = evaluate_pose_jobs(&pool, &mut jobs);
        if due == 0 {
            skipped += 1;
        }
        let a = &jobs[0].instance;
        let b = &jobs[1].instance;
        assert_eq!(a.solved_joints, 21);
        assert_eq!(b.solved_joints, kept.len());
        assert_eq!(
            a.history.foot_features(false),
            b.history.foot_features(false)
        );
        assert_eq!(a.foot_lock_world, b.foot_lock_world);
        for &j in kept {
            assert_eq!(a.palette[j], b.palette[j]);
        }
        assert_eq!(b.palette[4], b.palette[2]);
        assert_eq!(b.palette[16], b.palette[15]);
        assert_eq!(b.palette[20], b.palette[19]);
        let mut frozen = (**b).clone();
        let state = (
            frozen.notify_serial(),
            frozen.last_update.revision,
            frozen.last_evaluation.revision,
        );
        assert!(!frozen.needs_display_refresh(&sparse));
        assert!(frozen.needs_display_refresh(&dense));
        frozen.complete_display(&skeleton, &dense, &bank);
        assert!(!frozen.needs_display_refresh(&dense));
        for (j, m) in frozen.palette.iter().enumerate() {
            assert!(
                a.palette[j].abs_diff_eq(*m, 2e-5),
                "mismatch at {i}, joint {j}"
            );
        }
        assert_eq!(
            state,
            (
                frozen.notify_serial(),
                frozen.last_update.revision,
                frozen.last_evaluation.revision
            )
        );
    }
    assert!(skipped > 10);
    jobs[1].instance.history.request(crate::HistoryScope::Full);
    evaluate_pose_jobs(&pool, &mut jobs);
    assert_eq!(jobs[1].instance.solved_joints, 21);
    assert_eq!(jobs[1].instance.history.frame(0).unwrap().1.len(), 21);
    assert_eq!(jobs[0].instance.palette, jobs[1].instance.palette);
}

#[test]
fn distant_bone_lod_prunes_distal_joints_while_keeping_valid_palette() {
    let bank = bank();
    let skeleton = hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let distant_kept = binding
        .distant_lod_joints()
        .expect("21-joint hierarchy has distal joints at depth >= 3");
    assert!(distant_kept.len() < skeleton.joint_names.len());
    let stack = TraitStack::default();
    let pool = WorkerPool::new("dist-lod", 2);
    let mut near_actor = actor(&bank, 16);
    let mut far_actor = actor(&bank, 17);
    // The dense actor fills the same worker scratch with a different gait.
    near_actor.desired_clip_range = bank.sample_range_by_prefix("run");
    far_actor.desired_clip_range = bank.sample_range_by_prefix("idle");
    far_actor.history.request(crate::HistoryScope::Feet);
    let mut jobs = [
        PoseJob {
            ctx: context(&bank),
            instance: &mut near_actor,
            skeleton: &skeleton,
            binding: &binding,
            stack: &stack,
            interval: 0.0,
            reset: true,
            force_full_skeleton: false,
            bone_lod: 0,
            mover_active: true,
        },
        PoseJob {
            ctx: context(&bank),
            instance: &mut far_actor,
            skeleton: &skeleton,
            binding: &binding,
            stack: &stack,
            interval: 1.0 / 30.0,
            reset: true,
            force_full_skeleton: false,
            bone_lod: 1,
            mover_active: true,
        },
    ];
    evaluate_pose_jobs(&pool, &mut jobs);
    assert_eq!(jobs[0].instance.solved_joints, 21);
    assert_eq!(jobs[1].instance.solved_joints, distant_kept.len());
    assert_eq!(jobs[1].instance.palette.len(), 21);
    assert!(jobs[1].instance.palette.iter().all(|m| m.is_finite()));
    let far = &jobs[1].instance;
    for ankle in binding.ankles_left_right.map(Option::unwrap) {
        assert!(!distant_kept.contains(&ankle));
        let displayed = (far.palette[ankle] * binding.bind_model[ankle].w_axis).truncate();
        let sampled = far.history.joint_position(ankle, 0.).unwrap();
        assert!(
            sampled.abs_diff_eq(displayed, 1e-6),
            "{sampled} != {displayed}"
        );
    }
}

#[test]
fn expanding_demand_between_deadlines_recovers_both_endpoints_without_replaying_time() {
    let bank = animated_bank();
    let skeleton = hierarchy(&bank);
    let binding = SkeletonBankBinding::build(&skeleton, &bank);
    let stack = TraitStack::default();
    let pool = WorkerPool::new("expand", 1);
    let mut full = actor(&bank, 0);
    let mut reduced = full.clone();
    let mut jobs =
        [(&mut full, true), (&mut reduced, false)].map(|(instance, force_full_skeleton)| PoseJob {
            ctx: context(&bank),
            instance,
            skeleton: &skeleton,
            binding: &binding,
            stack: &stack,
            interval: 1. / 15.,
            reset: false,
            force_full_skeleton,
            bone_lod: 1,
            mover_active: true,
        });
    for frame in 0..=6 {
        for job in &mut jobs {
            job.instance.mirrored = frame >= 4;
        }
        // First a normal near transition, then a deep socket while still distant.
        jobs[1].bone_lod = u8::from(frame != 3);
        jobs[1].force_full_skeleton = frame == 6;
        let due = evaluate_pose_jobs(&pool, &mut jobs);
        let [a, b] = &jobs;
        let (a, b) = (&*a.instance, &*b.instance);
        assert_eq!(a.notifies(), b.notifies());
        assert_eq!(a.notify_serial(), b.notify_serial());
        assert_eq!(a.sequence_state(0), b.sequence_state(0));
        assert_eq!(a.last_update.revision, b.last_update.revision);
        assert_eq!(a.last_evaluation.revision, b.last_evaluation.revision);
        if matches!(frame, 2 | 5) {
            assert!(
                b.pose_demand_changed(None),
                "expected sparse VM work at {frame}"
            );
            let mut frozen = b.clone();
            // The skipped display can be between samples. A teleport must
            // preserve that palette's interpolation until its socket is filled.
            frozen.reset_frozen_history();
            frozen.complete_display(&skeleton, &binding, &bank);
            assert_eq!(frozen.notify_serial(), b.notify_serial());
            assert_eq!(frozen.sequence_state(0), b.sequence_state(0));
            assert_eq!(frozen.last_evaluation.revision, b.last_evaluation.revision);
            for (x, y) in frozen.palette.iter().zip(&a.palette) {
                assert!(x.abs_diff_eq(*y, 2e-5));
            }
        }
        if matches!(frame, 3 | 6) {
            assert_eq!(due, 0, "expansion must not force a new sample");
            assert!(!b.pose_demand_changed(None));
            assert_eq!(a.current_pose.rotations, b.current_pose.rotations);
            assert_eq!(a.prev_pose.rotations, b.prev_pose.rotations);
            assert_eq!(a.palette, b.palette);
        }
    }
    assert_eq!(jobs[1].instance.notify_serial(), 1);
}

#[test]
fn sparse_pose_is_completed_for_zero_step_display_or_first_admitted_mover_step() {
    let bank = animated_bank();
    with_warm_pose(&bank, |pool, job| {
        assert!(job.instance.pose_demand_changed(None));
        let mut direct = job.instance.clone();
        let mut expected = direct.clone();
        expected.complete_display(job.skeleton, job.binding, &bank);
        direct.enable_simulation(GraphDrive::FollowMover);
        job.instance.enable_simulation(GraphDrive::FollowMover);
        job.instance.begin_simulation_frame(0.25, false);
        assert_eq!(evaluate_pose_jobs(pool, std::slice::from_mut(job)), 0);
        assert!(!job.instance.pose_demand_changed(None));
        assert_eq!(job.instance.notify_serial(), expected.notify_serial());
        assert_eq!(
            job.instance.last_update.revision,
            expected.last_update.revision
        );
        assert_eq!(
            job.instance.current_pose.rotations,
            expected.current_pose.rotations
        );
        assert_eq!(
            job.instance.prev_pose.rotations,
            expected.prev_pose.rotations
        );

        direct.begin_simulation_frame(0.25, false);
        let root = job
            .stack
            .update_step(10, &job.ctx, &mut direct, None)
            .unwrap();
        assert!(!direct.pose_demand_changed(None));
        assert_eq!(
            direct.current_pose.rotations,
            expected.current_pose.rotations
        );
        assert!(
            job.stack
                .evaluate_step(10, &job.ctx, &mut direct, None, root)
        );
        assert_eq!(
            direct.last_update.revision,
            expected.last_update.revision + 1
        );
        assert_eq!(
            direct.last_evaluation.revision,
            expected.last_evaluation.revision + 1
        );
        assert_eq!(direct.simulation().unwrap().steps_this_frame(), 1);
    });
}

#[test]
fn rebinding_a_frozen_pose_rebuilds_the_new_rig_and_rejects_an_old_graph_recipe() {
    let bank = animated_bank();
    let replacement = animated_bank();
    with_warm_pose(&bank, |pool, job| {
        assert!(job.instance.pose_demand_changed(None));
        let mut remapped = job.skeleton.clone();
        // Equal joint counts and parent indices do not imply equal channel bindings.
        remapped.joint_names.swap(14, 18);
        let binding = SkeletonBankBinding::build(&remapped, &bank);
        let mut rebound = job.instance.clone();
        assert!(rebound.needs_display_refresh(&binding));
        rebound.complete_display(&remapped, &binding, &bank);
        assert!(!rebound.needs_display_refresh(&binding));
        assert_ne!(rebound.palette[14], job.instance.palette[14]);
        assert_eq!(
            rebound.last_update.revision,
            job.instance.last_update.revision
        );
        let mut reference = actor(&bank, 0);
        let mut dense = PoseJob {
            ctx: context(&bank),
            instance: &mut reference,
            skeleton: &remapped,
            binding: &binding,
            stack: job.stack,
            interval: job.interval,
            reset: false,
            force_full_skeleton: true,
            bone_lod: 0,
            mover_active: true,
        };
        dense.ctx.physics.velocity.x = 1.;
        for _ in 0..2 {
            evaluate_pose_jobs(pool, std::slice::from_mut(&mut dense));
        }
        assert_eq!(reference.palette, rebound.palette);

        let mut resumed = job.instance.clone();
        let next = SkeletonBankBinding::build(job.skeleton, &replacement);
        resumed.complete_display(job.skeleton, &next, &replacement);
        assert!(!resumed.pose_demand_changed(None));
        assert!(resumed.palette.iter().all(|m| *m == Mat4::IDENTITY));
        assert_eq!(resumed.notify_serial(), job.instance.notify_serial());
        let mut fresh = PoseJob {
            ctx: context(&replacement),
            instance: &mut resumed,
            skeleton: job.skeleton,
            binding: &next,
            stack: job.stack,
            interval: job.interval,
            reset: false,
            force_full_skeleton: false,
            bone_lod: 1,
            mover_active: true,
        };
        assert_eq!(
            evaluate_pose_jobs(pool, std::slice::from_mut(&mut fresh)),
            1
        );
        assert_eq!(
            resumed.graph_generation(),
            Some(replacement.graph.evaluation().generation())
        );
        assert!(!resumed.pose_demand_changed(None));
        assert_eq!(resumed.solved_joints, job.skeleton.joint_names.len());
        assert_eq!(
            resumed.last_update.revision,
            job.instance.last_update.revision + 1
        );
    });
}
