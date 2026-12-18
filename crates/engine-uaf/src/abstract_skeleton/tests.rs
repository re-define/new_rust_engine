use super::*;
use glam::{Quat, Vec3};
use std::collections::HashMap;

#[test]
fn abstract_skeleton_decouples_two_different_skeleton_naming_conventions() {
    let mixamo = vec![
        "Hips".into(),
        "Spine".into(),
        "RightUpLeg".into(),
        "RightLeg".into(),
        "RightFoot".into(),
        "LeftShoulder".into(),
        "LeftForeArm".into(),
        "LeftHand".into(),
    ];
    let mannequin = vec![
        "pelvis".into(),
        "spine_01".into(),
        "thigh_r".into(),
        "calf_r".into(),
        "foot_r".into(),
        "upperarm_l".into(),
        "lowerarm_l".into(),
        "hand_l".into(),
    ];
    let a = create_default_bindings(&mixamo, None).unwrap();
    let b = create_default_bindings(&mannequin, None).unwrap();

    // Cross-skeleton mapping resolves every bone through shared AbstractSkeleton labels!
    let mapping = b
        .label_binding
        .map_bones_from(&mixamo, &a.label_binding, &mannequin);
    assert_eq!(
        mapping,
        vec![
            Some(0),
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(5),
            Some(6),
            Some(7)
        ]
    );

    // Same AbstractBlendMask populates weights consistently across both skeletons.
    let schema_a = AttributeSchema::bake(&a.set_binding, &mixamo, None, &[]);
    let schema_b = AttributeSchema::bake(&b.set_binding, &mannequin, None, &[]);
    let mut overrides = HashMap::new();
    overrides.insert("UpperBody".into(), 1.0);
    overrides.insert("LeftArm".into(), 0.5);
    let mask =
        AbstractBlendMask::from_set_weights(a.set_collection.clone(), 0.0, &overrides).unwrap();

    let mut weights_a = WeightValueBundle::default();
    let mut weights_b = WeightValueBundle::default();
    mask.populate_weights_bundle(&schema_a, 0, &mut weights_a);
    mask.populate_weights_bundle(&schema_b, 0, &mut weights_b);
    assert_eq!(weights_a.bone_weights, weights_b.bone_weights);
    // Pelvis/legs are in LowerBody -> 0.0; Spine -> 1.0; LeftArm -> 0.5
    assert_eq!(weights_a.bone_weights[0], 0.0);
    assert_eq!(weights_a.bone_weights[1], 1.0);
    assert_eq!(weights_a.bone_weights[2], 0.0);
    assert_eq!(weights_a.bone_weights[5], 0.5);
    assert_eq!(weights_a.bone_weights[7], 0.5);
}

#[test]
fn attribute_schema_supports_multi_lod_and_translation_retarget_modes() {
    let bones = vec![
        "root".into(),
        "pelvis".into(),
        "spine".into(),
        "head".into(),
    ];
    let parents = [None, Some(0), Some(1), Some(2)];
    let abs = create_default_bindings(&bones, None).unwrap();
    let lod0 = [0usize, 1, 2, 3];
    let lod1 = [0usize, 1, 2];
    let schema = AttributeSchema::bake(&abs.set_binding, &bones, Some(&parents), &[&lod0, &lod1]);
    assert_eq!(schema.num_lods(), 2);
    assert_eq!(schema.root_set(0).unwrap().bone_set().unwrap().len(), 4);
    assert_eq!(schema.root_set(1).unwrap().bone_set().unwrap().len(), 3);
    assert!(
        schema
            .find_named_set("Head", 0)
            .unwrap()
            .bone_set()
            .unwrap()
            .len()
            == 1
    );
    assert!(
        schema
            .find_named_set("Head", 1)
            .unwrap()
            .bone_set()
            .unwrap()
            .is_empty()
    );

    let src_bind = Vec3::new(0.0, 1.0, 0.0);
    let tgt_bind = Vec3::new(0.0, 1.5, 0.0);
    let authored = Vec3::new(0.2, 1.2, 0.0);
    assert_eq!(
        TranslationRetargetMode::Skeleton.apply(authored, src_bind, tgt_bind),
        tgt_bind
    );
    assert!(
        (TranslationRetargetMode::AnimationScaled.apply(authored, src_bind, tgt_bind)
            - authored * 1.5)
            .length()
            < 1e-5
    );
    assert!(
        (TranslationRetargetMode::AnimationRelative.apply(authored, src_bind, tgt_bind)
            - Vec3::new(0.2, 1.7, 0.0))
        .length()
            < 1e-5
    );
}

#[test]
fn bone_space_mesh_rotation_round_trips_accurately() {
    let parents = [None, Some(0), Some(1)];
    let local = [
        Quat::from_rotation_y(0.5),
        Quat::from_rotation_x(0.4),
        Quat::from_rotation_z(-0.3),
    ];
    let mut mesh = [Quat::IDENTITY; 3];
    let mut back = [Quat::IDENTITY; 3];
    BoneSpace::local_to_mesh_rotation(&local, &parents, &mut mesh);
    BoneSpace::mesh_rotation_to_local(&mesh, &parents, &mut back);
    for (a, b) in local.iter().zip(&back) {
        assert!(a.abs_diff_eq(*b, 1e-5) || a.abs_diff_eq(-*b, 1e-5));
    }
}

#[test]
fn graph_abstract_mask_mesh_space_blend_and_cross_skeleton_binding() {
    let dir = crate::test_motion::directory();
    let mut bank = crate::MotionBank::load_from_dir(dir.path()).unwrap();
    let n = bank.bone_names.len();
    // Give bank a simple linear parent chain so MeshSpace rotation blending exercises BoneSpace.
    bank.bone_parents = Some((0..n).map(|i| i.checked_sub(1).map(|p| p as u16)).collect());
    bank.set_evaluation_graph(
        br#"{
            "root":"mix",
            "masks":{"arms":{"default":0.0,"hip":0.0,"sets":{"UpperBody":1.0,"LeftArm":0.5}}},
            "channels":{"grip":{"default":0.0,"bone":"RightHand"}},
            "nodes":[
                {"id":"a","op":"sequence","clip":"walk_41"},
                {"id":"b","op":"sequence","clip":"run_41"},
                {"id":"mix","op":"blend","a":"a","b":"b","weight":0.5,"mask":"arms","rotation_space":"mesh_space"}
            ]
        }"#,
    )
    .unwrap();
    let mut actor = crate::UafInstance::new(
        engine_core::EntityId {
            index: 1,
            generation: 1,
        },
        n,
        0.,
        false,
    );
    let ctx = crate::UafEvalContext {
        dt: 1.0 / 60.0,
        world_pos: glam::DVec3::ZERO,
        world_rot: Quat::IDENTITY,
        mesh_to_world: Quat::IDENTITY,
        trajectory: Default::default(),
        warp_targets: &[],
        physics: Default::default(),
        bank: &bank,
        leg_bone_lengths: [[0.4; 2]; 2],
    };
    crate::TraitStack::default().tick(&ctx, &mut actor);
    assert_eq!(actor.last_evaluation.samples, 2);
    assert!(
        actor
            .current_pose
            .rotations
            .iter()
            .all(|q| q.is_normalized())
    );

    // Bind a skeleton using UE Mannequin names against the test bank's bone names via AbstractSkeleton.
    let skel = engine_assets::SkeletonAsset {
        name: "mannequin_test".into(),
        joint_names: vec![
            "pelvis".into(),
            "spine_01".into(),
            "thigh_r".into(),
            "calf_r".into(),
            "foot_r".into(),
        ],
        parents: vec![None, Some(0), Some(0), Some(2), Some(3)],
        bind_local_transforms: vec![glam::Mat4::IDENTITY; 5],
        inverse_bind_matrices: vec![glam::Mat4::IDENTITY; 5],
    };
    let binding = crate::SkeletonBankBinding::build(&skel, &bank);
    // Every semantic mannequin bone resolves onto the bank through shared AbstractSkeleton labels!
    assert!(binding.joint_to_bank_bone.iter().all(Option::is_some));
}
