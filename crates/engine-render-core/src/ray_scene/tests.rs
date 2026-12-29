use super::dag_blas::{DAG_BLAS_TAG_BIT, DagBlasPool};
use super::deformed_mega::{
    DEFORM_BLAS_TAG_BIT, DeformedMegaPool, WIND_INNER_M, WIND_OUTER_M, wind_strength,
};
use super::static_emit::static_row_transform;
use super::*;

#[test]
fn ray_page_tables_read_the_packet_that_contains_both_bank_arrays() {
    use crate::snapshot::CameraPacket;
    use bytemuck::Zeroable;

    let packet = CameraPacket::zeroed();
    let handle = BufferHandle::from_raw(9);
    let camera = crate::BufferRef::new(handle, std::ptr::from_ref(&packet).addr() as u64);
    let mut graph = GpuSystemGraph::new();
    let tables = RayPageTables::bind(&mut graph, camera);
    let mut reads = Vec::new();
    let (root, stream) = tables.read(&mut reads);

    assert_eq!(
        root,
        std::ptr::from_ref(&packet.root_addresses).addr() as u64
    );
    assert_eq!(
        stream,
        std::ptr::from_ref(&packet.stream_addresses).addr() as u64
    );
    assert_eq!(
        reads,
        [(
            graph.track_buffer(handle),
            RdgBufferUsage::ComputeStorageRead
        )]
    );
}

#[test]
fn indirect_blas_tags_and_wind_strength_are_disjoint_and_monotonic() {
    let static_tag = DagBlasPool::encode_indirect_blas(42);
    let deform_tag = DeformedMegaPool::encode_indirect_blas(42);
    assert_ne!(static_tag & DAG_BLAS_TAG_BIT, 0);
    assert_eq!(static_tag & DEFORM_BLAS_TAG_BIT, 0);
    assert_ne!(deform_tag & DEFORM_BLAS_TAG_BIT, 0);
    assert_eq!(deform_tag & DAG_BLAS_TAG_BIT, 0);
    assert_eq!(
        DeformedMegaPool::pose_header_bda(0x1000, 3),
        0x1000 + 3 * 32
    );

    assert_eq!(wind_strength(0.0), 1.0);
    assert_eq!(wind_strength(WIND_INNER_M), 1.0);
    assert_eq!(wind_strength(WIND_OUTER_M), 0.0);
    assert_eq!(wind_strength(WIND_OUTER_M + 5.0), 0.0);
    let mid = wind_strength(0.5 * (WIND_INNER_M + WIND_OUTER_M));
    assert!((mid - 0.5).abs() < 1e-6);
}

#[test]
fn fast_static_row_transform_matches_mat4_roundtrip() {
    use engine_assets::StaticRow;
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
