use super::*;

#[test]
fn cold_mesh_reopens_disk_dag_after_slot_eviction() -> Result<()> {
    let registry = AssetRegistry::new();
    let dir = tempfile::tempdir()?;
    let mut cube = engine_assets::primitives::unit_cube();
    cube.flags |= engine_assets::MeshFlags::DAG_ELIGIBLE;
    cube.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
    let handle = registry.insert_named("cold/cube", cube);
    let key = (handle.id, true, true);
    let original = registry.mesh_snapshot(handle.id).unwrap();
    let resolve = |snapshot: &engine_assets::MeshSnapshot| -> Result<MeshSource> {
        MeshSource::resolve(key, snapshot, Some(dir.path()))?.context("no draw source")
    };
    let memory_only = MeshSource::resolve(key, &original, None)?.unwrap();
    assert!(!can_compact(&original.mesh, &memory_only.dag.unwrap().0));
    let first = resolve(&original)?;
    let (archive, _) = first.dag.unwrap();
    assert!(can_compact(&original.mesh, &archive));
    assert!(registry.release_mesh_cpu_geometry(handle.id, &original.mesh) > 0);
    drop(original);

    let cold = registry.mesh_snapshot(handle.id).unwrap();
    assert!(cold.mesh.indices.is_empty());
    let next = resolve(&cold)?;
    assert_eq!(next.count, first.count);
    let (restored, hit) = next.dag.unwrap();
    assert!(hit);
    assert_eq!(restored.root_pages[0].1, archive.root_pages[0].1);
    assert!(!can_compact(&cold.mesh, &restored));
    std::fs::remove_file(archive.file_path.unwrap())?;
    assert!(resolve(&cold).is_err());
    Ok(())
}
