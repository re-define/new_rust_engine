use super::*;
use engine_assets::{
    MeshFlags, TextureAsset, compute_paged_dag_hash, foliage, load_or_bake_paged_dag_metadata,
    primitives,
};

#[test]
fn inventory_sorting_and_extension_counting_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("a.ndag"), b"12345")?;
    std::fs::write(dir.path().join("b.ndag"), b"678")?;
    std::fs::write(dir.path().join("ignore.txt"), b"hello")?;
    assert_eq!(count_cached_ext(dir.path(), "ndag"), (2, 8));

    let mut rows = vec!["\"b\",b.ndag,1".to_owned(), "\"a\",a.ndag,2".to_owned()];
    let csv_path = write_mesh_cost_inventory(dir.path(), &mut rows)?;
    let content = std::fs::read_to_string(csv_path)?;
    let lines: Vec<_> = content.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[1].starts_with("\"a\""));
    assert!(lines[2].starts_with("\"b\""));
    Ok(())
}

#[test]
fn bake_assets_includes_eighth_displacement_texture_slot_in_parallel() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let baked_dir = dir.path().join("baked");
    let vtex_dir = dir.path().join("vtex");
    let assets = AssetRegistry::new();
    let albedo = assets.insert_named(
        "albedo",
        TextureAsset::new("albedo", 4, 4, true, vec![200u8; 4 * 4 * 4]),
    );
    let disp = assets.insert_named(
        "disp",
        TextureAsset::new("disp", 4, 4, false, vec![128u8; 4 * 4 * 4]),
    );
    let mat = MaterialAsset {
        albedo_tex: Some(albedo),
        displacement_tex: Some(disp),
        ..Default::default()
    };
    assets.insert_named("test_mat", mat);

    let workers = WorkerPool::new("baker-test", 2);
    let mut baker1 = OfflineBaker::new(baked_dir.clone(), vtex_dir.clone())?;
    let rep1 = baker1.bake_registry(&assets, &workers)?;
    assert_eq!(
        rep1.vtex_total, 2,
        "must bake both albedo and displacement_tex"
    );
    assert_eq!(rep1.vtex_baked, 2);
    assert_eq!(rep1.vtex_hits, 0);

    let mut baker2 = OfflineBaker::new(baked_dir, vtex_dir)?;
    let rep2 = baker2.bake_registry(&assets, &workers)?;
    assert_eq!(rep2.vtex_total, 2);
    assert_eq!(rep2.vtex_baked, 0);
    assert_eq!(rep2.vtex_hits, 2);
    Ok(())
}

#[test]
fn parallel_mesh_keys_match_runtime_after_aliases_reloads_and_policy_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = ArchiveDirs::cache(dir.path().join("baked"));
    let mut baker = OfflineBaker::new(dir.path().join("baked"), dir.path().join("vtex"))?;
    let workers = WorkerPool::new("baker-test", 2);
    let assets = AssetRegistry::new();
    let mut mesh = primitives::unit_cube();
    mesh.flags |= MeshFlags::DAG_ELIGIBLE;
    mesh.name = "z_base".into();
    let handle = assets.insert_named("base", mesh.clone());
    mesh.name = "a_alias".into();
    assets.insert_named("alias", mesh.clone());
    let first = baker.bake_registry(&assets, &workers)?;
    assert_eq!(first.baked_dags, 1);
    assert!(first.csv_rows[0].starts_with("\"a_alias\","));
    assert!(
        load_or_bake_paged_dag_metadata(&mesh, false, &cache)
            .unwrap()
            .1
    );

    // The same registry ID now refers to different geometry, then to a
    // voxel-enabled variant. Each revision must use the exact runtime key.
    mesh.positions[0][0] += 0.25;
    for voxels in [false, true] {
        if voxels {
            mesh.flags |= MeshFlags::ALLOW_VOXEL_FALLBACK;
        }
        assets.insert_with_id(handle.id, mesh.clone());
        let report = baker.bake_registry(&assets, &workers)?;
        assert_eq!((report.unique_dags, report.baked_dags), (1, 1));
        let (meta, hit) = load_or_bake_paged_dag_metadata(&mesh, voxels, &cache).unwrap();
        assert!(hit);
        let file = meta.file_path.unwrap();
        assert!(report.csv_rows[0].contains(file.file_name().unwrap().to_str().unwrap()));
    }
    assert_eq!(baker.total_baked, 3);
    assert_eq!(count_cached_ext(&dir.path().join("baked"), "ndag").0, 3);
    Ok(())
}

#[test]
fn streaming_crc_failure_keeps_batch_retryable_and_preserves_scene_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = dir.path().join("baked");
    let assets = AssetRegistry::new();
    let workers = WorkerPool::new("baker-test", 2);
    let mut mesh = primitives::uv_sphere(64, 48);
    mesh.flags |= MeshFlags::DAG_ELIGIBLE | MeshFlags::ALLOW_VOXEL_FALLBACK;
    foliage::skin_foliage_mesh(&mut mesh);
    let path = cache.join(engine_assets::paged_dag_cache_filename(
        compute_paged_dag_hash(&mesh, true),
    ));
    mesh.name = "z_sphere".into();
    assets.insert_named("mesh-late", mesh.clone());
    mesh.name = "a_sphere".into();
    assets.insert_named("mesh-first", mesh);
    let mut baker = OfflineBaker::new(cache.clone(), dir.path().join("vtex"))?;
    let initial = baker.bake_registry(&assets, &workers)?;
    assert_eq!(initial.unique_dags, 1);
    assert!(initial.stream_pages > 0);
    assert_eq!(initial.csv_rows.len(), 1);
    assert!(initial.csv_rows[0].starts_with("\"a_sphere\","));
    assert_eq!(initial.csv_rows[0].split(',').count(), 18);
    let mut data = std::fs::read(&path)?;
    let last = data.len() - 1;
    data[last] ^= 1;
    std::fs::write(&path, &data)?;
    let mut next = OfflineBaker::new(cache, dir.path().join("vtex"))?;
    let error = next.bake_registry(&assets, &workers).unwrap_err();
    assert!(format!("{error:#}").contains("streaming page checksum mismatch"));
    assert_eq!(next.total_hits, 0);
    data[last] ^= 1;
    std::fs::write(&path, data)?;
    let retry = next.bake_registry(&assets, &workers)?;
    assert_eq!(retry.hit_dags, 1);
    assert_eq!(initial.csv_rows, retry.csv_rows);
    assert_eq!(next.bake_registry(&assets, &workers)?.unique_dags, 0);
    let csv = std::fs::read_to_string(next.finish_inventory()?)?;
    assert!(
        csv.lines()
            .skip(1)
            .eq(retry.csv_rows.iter().map(String::as_str))
    );
    Ok(())
}

#[test]
fn texture_content_and_usage_define_archive_identity_across_registries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut baker = OfflineBaker::new(dir.path().join("dag"), dir.path().join("vtex"))?;
    let workers = WorkerPool::new("baker-test", 2);
    let scene = |key: &str, pixel: u8| {
        let assets = AssetRegistry::new();
        let tex = assets.insert_named(key, TextureAsset::new(key, 4, 4, true, vec![pixel; 64]));
        let alias = assets.insert_named(
            "alias",
            TextureAsset::new("alias", 4, 4, true, vec![pixel; 64]),
        );
        assets.insert_named(
            "mat",
            MaterialAsset {
                albedo_tex: Some(tex),
                detail_tex_a: Some(alias),
                detail_tex_b: Some(tex),
                normal_tex: Some(tex),
                ..Default::default()
            },
        );
        assets
    };
    let first = scene("day", 100);
    let second = scene("night", 100);
    assert_eq!(baker.bake_registry(&first, &workers)?.vtex_total, 2);
    assert_eq!(baker.bake_registry(&second, &workers)?.vtex_total, 0);
    let changed = scene("day", 200);
    assert_eq!(baker.bake_registry(&changed, &workers)?.vtex_baked, 2);
    assert_eq!(baker.total_vtex_baked, 4);
    let incomplete = AssetRegistry::new();
    incomplete.insert_named(
        "mat",
        MaterialAsset {
            albedo_tex: Some(first.iter::<TextureAsset>()[0].0),
            ..Default::default()
        },
    );
    let error = baker.bake_registry(&incomplete, &workers).unwrap_err();
    assert!(format!("{error:#}").contains("missing texture"));
    Ok(())
}
