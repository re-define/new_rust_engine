use super::*;
use crate::TranslationRetargetMode;
use glam::{Quat, Vec3};

#[test]
fn display_pose_uses_shortest_arc_unit_nlerp_without_limb_shrinkage() {
    let mut prev = CompactPose::identity(2);
    let mut curr = CompactPose::identity(2);
    prev.rotations[0] = Quat::IDENTITY;
    curr.rotations[0] = -Quat::from_rotation_y(140_f32.to_radians());
    prev.rotations[1] = Quat::from_rotation_x(-1.0);
    curr.rotations[1] = -Quat::from_rotation_x(1.0);

    let mut scratch = CompactPose::identity(2);
    let mid = display_pose(&mut scratch, &prev, &curr, 0.5, None);
    for (i, &q) in mid.rotations.iter().enumerate() {
        assert!(
            (q.length() - 1.0).abs() < 1e-5,
            "joint {i} quaternion must stay unit length, got {}",
            q.length()
        );
    }
    let expected = Quat::from_rotation_y(70_f32.to_radians());
    assert!(
        mid.rotations[0].angle_between(expected) < 1e-4,
        "expected shortest-arc midpoint ~70 deg, got {:.2} deg",
        mid.rotations[0].angle_between(Quat::IDENTITY).to_degrees()
    );
    let m = Mat4::from_scale_rotation_translation(Vec3::ONE, mid.rotations[0], Vec3::ZERO);
    let det = glam::Mat3::from_mat4(m).determinant();
    assert!(
        (det - 1.0).abs() < 1e-4,
        "rotation matrix determinant must stay 1.0 (no shrinkage), got {det}"
    );
}

#[test]
fn five_mode_translation_retargeting_is_applied_in_fk_local_matrix() {
    let dir = crate::test_motion::directory();
    let mut bank = crate::MotionBank::load_from_dir(dir.path()).unwrap();
    let bone_names: Vec<String> = bank.bone_names.iter().take(5).cloned().collect();
    bank.bind_translations = vec![Vec3::new(0.0, 1.0, 0.0); bank.bone_names.len()];

    let skeleton = SkeletonAsset {
        name: "tall_rig".into(),
        joint_names: bone_names,
        parents: vec![None, Some(0), Some(1), Some(2), Some(3)],
        inverse_bind_matrices: vec![Mat4::IDENTITY; 5],
        bind_local_transforms: vec![
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0)),
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            Mat4::from_translation(Vec3::new(1.5, 0.0, 0.0)),
        ],
    };
    let mut binding = SkeletonBankBinding::build(&skeleton, &bank);
    binding.hip_joint_idx = Some(1);
    binding.set_retarget_mode(0, TranslationRetargetMode::Skeleton);
    binding.set_retarget_mode(1, TranslationRetargetMode::AnimationScaled);
    binding.set_retarget_mode(2, TranslationRetargetMode::Animation);
    binding.set_retarget_mode(3, TranslationRetargetMode::AnimationRelative);
    binding.set_retarget_mode(4, TranslationRetargetMode::OrientAndScale);

    let mut pose = CompactPose::identity(bank.bone_names.len());
    pose.hip = Vec3::new(0.2, 0.3, 0.0);

    let t0 = local_matrix(&skeleton, &binding, &pose, 0)
        .w_axis
        .truncate();
    let t1 = local_matrix(&skeleton, &binding, &pose, 1)
        .w_axis
        .truncate();
    let t2 = local_matrix(&skeleton, &binding, &pose, 2)
        .w_axis
        .truncate();
    let t3 = local_matrix(&skeleton, &binding, &pose, 3)
        .w_axis
        .truncate();
    let t4 = local_matrix(&skeleton, &binding, &pose, 4)
        .w_axis
        .truncate();

    assert!(t0.abs_diff_eq(Vec3::new(0.0, 1.5, 0.0), 1e-5));
    assert!(t1.abs_diff_eq(Vec3::new(0.4, 2.6, 0.0), 1e-5));
    assert!(t2.abs_diff_eq(Vec3::new(0.0, 1.0, 0.0), 1e-5));
    assert!(t3.abs_diff_eq(Vec3::new(0.0, 1.5, 0.0), 1e-5));
    assert!(t4.abs_diff_eq(Vec3::new(1.5, 0.0, 0.0), 1e-4));
}
