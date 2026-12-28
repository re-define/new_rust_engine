use super::*;

fn test_binding() -> SkeletonBankBinding {
    let abs = crate::create_default_bindings(&[], None).unwrap();
    let schema = std::sync::Arc::new(crate::AttributeSchema::bake(
        &abs.set_binding,
        &[],
        None,
        &[],
    ));
    SkeletonBankBinding {
        lod: None,
        distant_lod: None,
        hip_joint_idx: Some(0),
        ankles_left_right: [Some(1), Some(2)],
        joint_to_bank_bone: vec![],
        bind_trs: vec![],
        retarget_modes: vec![],
        source_bind_translations: vec![],
        full_body: None,
        leg_bone_lengths: [[0.4; 2]; 2],
        bind_model: vec![Mat4::IDENTITY; 3],
        label_binding: abs.label_binding,
        attribute_schema: schema,
        set_binding: abs.set_binding,
    }
}

#[test]
fn compact_positions_match_full_skeleton_and_follow_request_changes() {
    let mut binding = test_binding();
    binding.hip_joint_idx = Some(3);
    binding.ankles_left_right = [Some(0), Some(4)];
    binding.bind_model = (0..5)
        .map(|j| Mat4::from_translation(Vec3::Y * j as f32))
        .collect();
    let mut full = PoseHistory::default();
    let mut compact = PoseHistory::default();
    for i in 0..14 {
        let dt = if i == 5 { 0. } else { 0.04 };
        let mount = Quat::from_rotation_y(i as f32 * 0.21);
        let model = std::array::from_fn::<_, 5, _>(|j| {
            Mat4::from_rotation_translation(mount, Vec3::new(j as f32 * i as f32, j as f32, -2.))
        });
        for (h, scope) in [
            (&mut full, HistoryScope::Full),
            (&mut compact, HistoryScope::Feet),
        ] {
            h.prepare(PoseStage::Published, scope, &binding, model.len());
            h.record(dt, mount, &model);
            if i % 2 == 0 {
                h.publish(&binding, &model);
            }
        }
        assert_eq!(full.len(), compact.len());
        for mirror in [false, true] {
            assert_eq!(full.foot_features(mirror), compact.foot_features(mirror));
        }
        for j in [0, 3, 4] {
            assert_eq!(
                full.joint_position(j, 0.017),
                compact.joint_position(j, 0.017)
            );
        }
        assert_eq!(compact.joint_position(2, 0.), None);
        assert!(compact.frame(0).is_none());
        assert_eq!(full.frame(0).unwrap().1.len(), 5);
    }
    assert!(compact.foot_features(false).is_some());
    compact.request(HistoryScope::Full);
    compact.prepare(PoseStage::PostIk, HistoryScope::Feet, &binding, 5);
    assert_eq!(compact.scope(), HistoryScope::Full);
    assert!(compact.is_empty());
    compact.record(0.1, Quat::IDENTITY, &[Mat4::IDENTITY; 5]);
    assert!(compact.frame(0).is_some());
    compact.request(HistoryScope::Disabled);
    binding.ankles_left_right[1] = None;
    compact.prepare(PoseStage::PostIk, HistoryScope::Feet, &binding, 5);
    compact.record(0.1, Quat::IDENTITY, &[Mat4::IDENTITY; 5]);
    assert!(compact.is_empty());
    assert_eq!(compact.scope(), HistoryScope::Disabled);
}

#[test]
fn history_uses_actual_hip_relative_joints_and_replaces_publication_in_place() {
    let binding = test_binding();
    let mut h = PoseHistory::default();
    h.prepare(PoseStage::Published, HistoryScope::Full, &binding, 3);
    let sample = |x: f32| {
        [
            Mat4::from_translation(Vec3::Y),
            Mat4::from_translation(Vec3::X * x),
            Mat4::from_translation(-Vec3::X),
        ]
    };
    h.record(0.1, Quat::IDENTITY, &sample(0.));
    assert!(h.foot_features(false).is_none());
    h.record(0.1, Quat::IDENTITY, &sample(0.2));
    h.publish(&binding, &sample(0.3));
    assert_eq!(h.len(), 2);
    let f = h.foot_features(false).unwrap();
    assert!((f[6] - 3.).abs() < 1e-5 && f[1] == -1.);
    assert_eq!(h.foot_features(true).unwrap()[3], -0.3);
    assert!(
        h.joint_position(1, 0.05)
            .unwrap()
            .abs_diff_eq(0.15 * Vec3::X, 1e-6)
    );
    h.record(
        0.1,
        Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
        &sample(0.3),
    );
    let turning = h.foot_features(false).unwrap();
    assert!((turning[6] + 3.).abs() < 1e-5 && (turning[8] + 3.).abs() < 1e-5);
    assert_eq!(h.len(), 3);
    for i in 1..10 {
        h.record(0.1, Quat::IDENTITY, &sample(i as f32));
    }
    assert_eq!(h.len(), PoseHistory::CAPACITY);
    assert_eq!(h.joint_position(1, 10.).unwrap().x, 6.);
    h.prepare(PoseStage::PostIk, HistoryScope::Full, &binding, 3);
    h.record(0., Quat::IDENTITY, &sample(4.));
    assert_eq!(h.len(), 1);
    assert!(h.foot_features(false).is_none());
}

#[test]
fn configurable_capacity_sampling_interval_and_curves() {
    let binding = test_binding();
    let mut h = PoseHistory::default();
    h.configure(PoseHistoryConfig {
        pose_count: 8,
        sampling_interval_s: 0.05,
        collected_bones: vec![0, 1],
        collected_curves: vec!["speed".into()],
        root_bone_recovery_time_s: 0.2,
    });
    h.prepare(PoseStage::PostIk, HistoryScope::Full, &binding, 3);
    let pose = [Mat4::IDENTITY; 3];
    for step in 0..12 {
        h.record(0.025, Quat::IDENTITY, &pose);
        h.record_curves([("speed".to_owned(), step as f32)]);
    }
    assert_eq!(h.capacity(), 8);
    assert!(h.len() >= 5 && h.len() <= 8);
    let latest_speed = h.curve_value("speed", 0.0).unwrap();
    assert_eq!(latest_speed, 11.0);
    let older_speed = h.curve_value("speed", 0.05).unwrap();
    assert!(older_speed < latest_speed);
}

#[test]
fn sparse_collected_bones_subset_and_root_bone_recovery() {
    let mut binding = test_binding();
    binding.hip_joint_idx = Some(0);
    binding.ankles_left_right = [None, None];
    binding.joint_to_bank_bone = vec![Some(0), Some(1), Some(2), Some(3), Some(4)];
    binding.bind_model = vec![Mat4::IDENTITY; 5];

    let mut h = PoseHistory::default();
    h.configure(PoseHistoryConfig {
        pose_count: 4,
        sampling_interval_s: 0.0,
        collected_bones: vec![0, 3],
        collected_curves: Vec::new(),
        root_bone_recovery_time_s: 0.2,
    });
    h.prepare(PoseStage::PostIk, HistoryScope::Full, &binding, 5);
    assert_eq!(h.collected_subset_joints(), Some(&[0, 3][..]));
    assert!(h.frame(0).is_none());

    let model = std::array::from_fn::<_, 5, _>(|j| {
        Mat4::from_translation(Vec3::new(j as f32 * 2.0, 1.0, 0.0))
    });
    h.record(0.05, Quat::IDENTITY, &model);
    assert_eq!(h.joint_position(0, 0.0), Some(Vec3::new(0.0, 1.0, 0.0)));
    assert_eq!(h.joint_position(3, 0.0), Some(Vec3::new(6.0, 1.0, 0.0)));
    assert_eq!(h.joint_position(2, 0.0), None);

    h.inject_root_offset(Vec3::new(0.4, 0.0, 0.0), Quat::from_rotation_y(0.5));
    let (off_mid, rot_mid) = h.tick_root_recovery(0.1);
    assert!(off_mid.x > 0.01 && off_mid.x < 0.35);
    assert!(rot_mid.angle_between(Quat::IDENTITY) < 0.45);
    let (off_end, _) = h.tick_root_recovery(0.5);
    assert!(off_end.length() < 1e-3);
}
