use super::*;

fn unit_cube(flip: bool) -> MeshAsset {
    let positions = vec![
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let mut indices = vec![
        4, 5, 6, 4, 6, 7, // +Z
        1, 0, 3, 1, 3, 2, // -Z
        0, 4, 7, 0, 7, 3, // -X
        5, 1, 2, 5, 2, 6, // +X
        3, 7, 6, 3, 6, 2, // +Y
        0, 1, 5, 0, 5, 4, // -Y
    ];
    if flip {
        for tri in indices.as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }
    MeshAsset {
        bake_surface: None,
        name: "cube".into(),
        positions,
        normals: vec![],
        uvs: vec![],
        joints: vec![],
        weights: vec![],
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 2.0,
        flags: MeshFlags::NONE,
    }
}

#[test]
fn closed_outward_manifold_is_cullable_while_inverted_and_open_shells_are_not() {
    assert!(unit_cube(false).is_backface_cullable());
    assert!(!unit_cube(true).is_backface_cullable());

    // Removing one face turns the cube into an open shell -> must NOT be backface culled.
    let mut open = unit_cube(false);
    open.indices.truncate(open.indices.len() - 6);
    assert!(!open.is_backface_cullable());

    // Upward terrain heightfield (>= 256 triangles) -> safely backface cullable from above.
    let mut t_pos = Vec::new();
    let mut t_idx = Vec::new();
    let n = 16u32;
    for z in 0..=n {
        for x in 0..=n {
            t_pos.push([x as f32, 0.0, z as f32]);
        }
    }
    for z in 0..n {
        for x in 0..n {
            let i0 = z * (n + 1) + x;
            let i1 = i0 + (n + 1);
            let i2 = i1 + 1;
            let i3 = i0 + 1;
            t_idx.extend_from_slice(&[i0, i1, i2, i0, i2, i3]);
        }
    }
    let terrain = MeshAsset {
        bake_surface: None,
        name: "terrain".into(),
        positions: t_pos,
        normals: vec![],
        uvs: vec![],
        joints: vec![],
        weights: vec![],
        indices: t_idx,
        bounds_center: [8.0, 0.0, 8.0],
        bounds_radius: 12.0,
        flags: MeshFlags::DAG_ELIGIBLE,
    };
    assert!(terrain.is_backface_cullable());
}

#[test]
fn cold_cpu_geometry_release_preserves_bounds_and_cullability_without_bumping_revision() {
    let reg = crate::AssetRegistry::new();
    let mut cube = unit_cube(false);
    cube.compute_bounds();
    cube.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
    let handle = reg.insert_named("static_cube", cube.clone());
    let rev_before = reg.revision();
    let mesh_rev_before = reg.type_revision::<MeshAsset>();

    let uploaded = reg.get(handle).unwrap();
    let freed = reg.release_mesh_cpu_geometry(handle.id, &uploaded);
    assert!(freed > 0);
    assert_eq!(reg.revision(), rev_before);
    assert_eq!(reg.type_revision::<MeshAsset>(), mesh_rev_before);

    let compacted = reg.get(handle).unwrap();
    assert!(compacted.is_cpu_geometry_released());
    assert!(compacted.positions.is_empty() && compacted.indices.is_empty());
    assert_eq!(compacted.bounds_center, cube.bounds_center);
    assert_eq!(compacted.bounds_radius, cube.bounds_radius);
    assert!(compacted.is_backface_cullable());
    // Second call is an idempotent no-op.
    assert_eq!(reg.release_mesh_cpu_geometry(handle.id, &compacted), 0);

    // Skinned meshes and default Keep meshes must never be compacted.
    let mut skinned = unit_cube(false);
    skinned.joints = vec![[0, 0, 0, 0]; skinned.positions.len()];
    skinned.weights = vec![[1.0, 0.0, 0.0, 0.0]; skinned.positions.len()];
    skinned.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
    assert_eq!(skinned.cpu_retention(), MeshCpuRetention::Keep);
    let sh = reg.insert_named("skinned_cube", skinned);
    assert_eq!(
        reg.release_mesh_cpu_geometry(sh.id, &reg.get(sh).unwrap()),
        0
    );
}

#[test]
fn delayed_upload_cannot_compact_a_replacement_or_publish_stale_archive_metadata() {
    let reg = crate::AssetRegistry::new();
    let mut cube = unit_cube(false);
    cube.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
    let handle = reg.insert_named_from_path("cube", "cube.glb", cube.clone());
    let obsolete = reg.get(handle).unwrap();
    cube.positions[0][0] += 0.2;
    reg.insert_with_id(handle.id, cube.clone());
    assert_eq!(reg.release_mesh_cpu_geometry(handle.id, &obsolete), 0);
    let current = reg.get(handle).unwrap();
    assert_eq!(current.positions, cube.positions);
    assert!(
        reg.record::<MeshAsset>(handle.id)
            .unwrap()
            .dag_hash
            .is_none()
    );
    assert!(reg.release_mesh_cpu_geometry(handle.id, &current) > 0);
    let compact = reg.mesh_snapshot(handle.id).unwrap();
    reg.insert_with_id(handle.id, unit_cube(true));
    let record = reg.record::<MeshAsset>(handle.id).unwrap();
    assert_eq!(
        record.source_path.unwrap(),
        std::path::Path::new("cube.glb")
    );
    assert_eq!((record.dag_hash, record.cached_triangles), (None, 0));
    assert!(compact.mesh.is_cpu_geometry_released());
    assert_eq!(
        compact.recovery.unwrap().dag_hash,
        Some(crate::compute_paged_dag_hash(&cube, false))
    );
}
