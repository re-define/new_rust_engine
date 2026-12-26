use super::skinned::instance_parts;
use super::static_emit::static_row_transform;
use super::*;

#[test]
fn articulated_instances_are_all_or_nothing_and_match_palette_skinning() {
    use glam::Vec3;
    let model = Mat4::from_rotation_y(0.75) * Mat4::from_translation(Vec3::Z * 11.);
    let parts = [(0, 15), (2, 21)];
    let mut pose = [
        Mat4::IDENTITY,
        Mat4::IDENTITY,
        Mat4::from_translation(Vec3::X),
    ];
    let mut output = Vec::new();
    let mut emit = |m: Mat4, b, joint| output.push((m, b, joint));
    assert!(!instance_parts(&[], model, &pose, &mut emit));
    assert!(!instance_parts(&parts, model, &pose[..2], &mut emit));
    let wrist = pose[2];
    pose[2] = Mat4::ZERO;
    assert!(!instance_parts(&parts, model, &pose, &mut emit));
    pose[2] = wrist;
    assert!(instance_parts(&parts, model, &pose, &mut emit));
    assert_eq!(output, vec![(model, 15, 0), (model * wrist, 21, 2)]);
}

#[test]
fn removing_a_sibling_cannot_invalidate_a_reloaded_blas() {
    let a = AssetId::from_path("a");
    let b = AssetId::from_path("b");
    let mut table = HashMap::from([(a, 1), (b, 2)]);
    let mut group = vec![a, b];
    assert!(!detach(&mut table, &mut group, |id| id == a));
    assert_eq!(table, HashMap::from([(b, 2)]));
    table.insert(a, 3);
    assert!(detach(&mut table, &mut group, |id| id == b));
    assert_eq!(table, HashMap::from([(a, 3)]));
    assert!(detach(&mut table, &mut vec![a], |_| true));
    assert!(table.is_empty());
}

#[test]
fn fast_static_row_transform_matches_mat4_roundtrip() {
    use engine_world::static_scene::StaticRow;
    use glam::{DVec3, Quat, Vec3};
    let rot = Mat4::from_scale_rotation_translation(
        Vec3::new(1.2, 0.85, 2.1),
        Quat::from_euler(glam::EulerRot::YXZ, 0.7, -0.3, 0.2),
        Vec3::new(14.5, -3.25, 88.0),
    );
    let row = StaticRow {
        model: crate::snapshot::mat4_to_rows3(rot),
        bounds: [0.0; 4],
        radius_floor: 0.0,
        wind_offset: u32::MAX,
    };
    let delta = DVec3::new(-120.25, 4.5, 67.75);
    let expected = transform(row.model_at(delta));
    let fast = static_row_transform(row.model, delta.as_vec3()).expect("valid affine");
    for (a, b) in expected.iter().zip(fast.iter()) {
        assert!((a - b).abs() < 1e-6, "mismatch {a} vs {b}");
    }
    // Degenerate zero-scale transform must be rejected.
    let singular = [[0.0; 4]; 3];
    assert!(static_row_transform(singular, Vec3::ZERO).is_none());
}
