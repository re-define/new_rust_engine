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
    let memory_only = MeshSource::resolve(key, &original, &Default::default())?.unwrap();
    assert!(!can_compact(&original.mesh, &memory_only.dag.unwrap().0));
    let baker = engine_assets::ArchiveDirs::cache(dir.path());
    let first = MeshSource::resolve(key, &original, &baker)?.context("no draw source")?;
    let (archive, hit) = first.dag.unwrap();
    assert!(!hit);
    let user = tempfile::tempdir()?;
    let dirs = engine_assets::ArchiveDirs {
        installed: Some(dir.path().to_owned()),
        writable: Some(user.path().join("cache")),
    };
    let resolve = |snapshot: &engine_assets::MeshSnapshot| -> Result<MeshSource> {
        MeshSource::resolve(key, snapshot, &dirs)?.context("no draw source")
    };
    let (cached, hit) = resolve(&original)?.dag.unwrap();
    assert!(hit);
    assert_eq!(cached.file_path, archive.file_path);
    assert!(!dirs.writable.as_ref().unwrap().exists());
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
    // A new generated mesh in a shipped game must not mutate the package.
    let mut mesh = engine_assets::primitives::unit_cube();
    mesh.flags |= engine_assets::MeshFlags::DAG_ELIGIBLE;
    let (metadata, hit) = load_or_bake_paged_dag_metadata(&mesh, false, &dirs).unwrap();
    assert!(!hit);
    assert!(
        metadata
            .file_path
            .unwrap()
            .starts_with(dirs.writable.unwrap())
    );
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}
