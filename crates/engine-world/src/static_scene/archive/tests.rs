use super::*;
use crate::{StreamSources, StreamingConfig};
use engine_assets::primitives;

fn world() -> Result<World> {
    World::new(
        StreamingConfig {
            representation: Some(RepresentationConfig {
                leaf_m: 32.,
                levels: 2,
                aggregate_m: 60.,
                prewarm_m: 25.,
                hysteresis_m: 8.,
                max_error_px: 1.,
                warmup_frames: 5,
            }),
            ..Default::default()
        },
        1,
    )
}
fn registry() -> Arc<AssetRegistry> {
    let assets = AssetRegistry::new();
    assets.insert_named("cube", primitives::unit_cube());
    assets
}
fn fixture(path: &Path) -> Result<()> {
    let assets = registry();
    let mut w = world()?;
    let bp = ChunkBlueprint {
        shared_entities: (0..6)
            .map(|i| EntitySpawnDesc {
                mesh: AssetId::from_path("cube"),
                world_position: DVec3::new(1. + f64::from(i) * 2., 0., 0.),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    install_cells(&mut w, &assets, [bp])?;
    assert!(cook(&w, &assets, path)?);
    Ok(())
}
fn view(w: &mut World, x: f64) -> Result<StaticFrame> {
    w.stream_sync(StreamSources::camera(DVec3::X * x))?;
    Ok(StaticScene::snapshot(w, None, None))
}

#[test]
fn cold_aggregate_falls_back_without_a_gap_and_cancels_on_retreat() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("catalog");
    fixture(&path)?;
    let io = IoPool::new(1, Default::default())?;
    let assets = registry();
    let mut w = world()?;
    install(&mut w, &assets, &io, path.clone())?;
    let cold = view(&mut w, -78.)?;
    assert_eq!((cold.row_count, cold.fallback_pages), (6, 1));
    assert!(cold.prewarm.is_empty());
    prepare(&mut w, &assets, 1, false)?;
    let again = view(&mut w, 0.)?;
    prepare(&mut w, &assets, 2, false)?;
    assert_eq!(again.row_count, 6);
    let scene = w.resource::<StaticScene>().unwrap();
    let archive = scene.archive.as_ref().unwrap();
    assert!(archive.pending.is_empty());
    assert_eq!(archive.cold.len(), 1);
    let copy = dir.path().join("copy");
    assert!(cook(&w, &assets, &copy)?);
    assert_eq!(std::fs::read(&path)?, std::fs::read(&copy)?);
    // No active cut or view selection in an offline baker.
    let mut offline = world()?;
    let offline_assets = registry();
    install(&mut offline, &offline_assets, &io, copy)?;
    prepare_for_bake(&mut offline, &offline_assets)?;
    let cut = view(&mut offline, -100.)?;
    assert_eq!((cut.row_count, cut.fallback_pages), (1, 0));
    assert!(
        offline_assets
            .get(AssetHandle::<MeshAsset>::new(cut.pages[0].mesh))
            .is_some()
    );

    let original = view(&mut w, -50.)?;
    assert!(original.prewarm.is_empty());
    let begin = std::time::Instant::now();
    let mut frame = 2;
    loop {
        frame += 1;
        prepare(&mut w, &assets, frame, false)?;
        let warmed = StaticScene::snapshot(&w, None, None);
        if !warmed.prewarm.is_empty() {
            break;
        }
        assert!(begin.elapsed().as_secs() < 5);
        std::thread::yield_now();
    }
    let far = view(&mut w, -100.)?;
    assert_eq!((far.row_count, far.fallback_pages), (1, 0));
    let p = &far.pages[0];
    let mesh = assets.get(AssetHandle::<MeshAsset>::new(p.mesh)).unwrap();
    assert_eq!(mesh.indices.len(), 6 * 36);
    assert!(p.is_aggregate());
    assert!(Arc::ptr_eq(&cold.pages[0], &original.pages[0]));
    Ok(())
}

#[test]
fn corrupt_directory_or_geometry_cannot_publish_and_changed_sources_rebuild() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("file");
    fixture(&path)?;
    let mut bytes = std::fs::read(&path)?;
    let io = IoPool::new(1, Default::default())?;
    let assets = registry();
    let mut w = world()?;
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, &bytes)?;
    assert!(install(&mut w, &assets, &io, path.clone()).is_err());
    assert!(w.representation_index().is_none());
    *bytes.last_mut().unwrap() ^= 1;
    bytes[HEADER as usize] ^= 1;
    std::fs::write(&path, &bytes)?;
    install(&mut w, &assets, &io, path.clone())?;
    assert_eq!(view(&mut w, -200.)?.row_count, 6);
    assert!(prepare_for_bake(&mut w, &assets).is_err());
    assert!(prepare(&mut w, &assets, 0, true).is_err());
    assert_eq!(view(&mut w, -200.)?.row_count, 6);

    let mut mesh = primitives::unit_cube();
    mesh.positions[0][0] -= 0.125;
    mesh.compute_bounds();
    assets.insert_named("cube", mesh);
    install(&mut w, &assets, &io, path)?;
    assert!(w.resource::<StaticScene>().unwrap().archive.is_none());
    assert_eq!(view(&mut w, -200.)?.row_count, 1);
    Ok(())
}

#[test]
fn invalid_palette_span_and_coverage_counts_are_rejected_before_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("blocks");
    fixture(&path)?;
    let bytes = std::fs::read(path)?;
    let end = u64::from_le_bytes(bytes[12..20].try_into()?);
    let mut d: Directory = exact(&bytes[end as usize..])?;
    let check = |d: &Directory| validate(&d.nodes, &d.pages, &d.chunks, end);
    check(&d)?;
    let page = Arc::get_mut(&mut d.pages[0]).unwrap();
    page.wind = true;
    page.rows[0].wind_offset =
        (engine_assets::FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT - 1) as u32;
    assert!(check(&d).is_err());
    let page = Arc::get_mut(&mut d.pages[0]).unwrap();
    page.wind = false;
    page.rows[0].wind_offset = u32::MAX;
    page.original_rows = 0;
    assert!(check(&d).is_err());
    Ok(())
}
