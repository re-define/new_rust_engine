use super::*;
use glam::Vec3;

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
        frozen.complete_display(&skeleton, &dense);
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
