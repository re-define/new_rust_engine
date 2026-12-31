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
    write_regions(path, &[2.])
}
fn write_regions(path: &Path, spacing: &[f64]) -> Result<()> {
    let assets = registry();
    let mut w = world()?;
    let cells = spacing
        .iter()
        .enumerate()
        .map(|(region, &pitch)| ChunkBlueprint {
            coord: glam::IVec3::X * (region as i32 * 32),
            shared_entities: (0..6)
                .map(|i| EntitySpawnDesc {
                    mesh: AssetId::from_path("cube"),
                    world_position: DVec3::new(
                        4096. * region as f64 + 1. + f64::from(i) * pitch,
                        0.,
                        0.,
                    ),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
    install_cells(&mut w, &assets, cells)?;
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
    assert_eq!(archive.chunks.len(), 1);
    assert!(archive.resident.is_empty());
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
fn lru_accounts_for_shared_meshes_and_updates_only_their_page_ids() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("regions");
    write_regions(&path, &[1., 2., 3., 1.])?;
    let io = IoPool::new(1, Default::default())?;
    let assets = registry();
    let mut w = world()?;
    install(&mut w, &assets, &io, path)?;
    let stats = |w: &World| {
        w.resource::<StaticScene>()
            .unwrap()
            .archive_stats()
            .unwrap()
    };
    let visit = |w: &mut World, region, frame| -> Result<AssetId> {
        view(w, 4096. * f64::from(region) - 90.)?;
        prepare(w, &assets, frame, true)?;
        let loaded = StaticScene::snapshot(w, None, None);
        assert_eq!((loaded.row_count, loaded.fallback_pages), (1, 0));
        Ok(loaded.pages[0].mesh)
    };

    let first = visit(&mut w, 0, 1)?;
    assert_eq!(stats(&w).page_changes, 2);
    w.insert_resource(StreamingConfig {
        hlod_cache_bytes: 2 * stats(&w).decoded_bytes,
        hlod_cache_idle_frames: 10,
        ..w.config()
    });
    // New indices start their traversal at the same epoch even if the viewer moved.
    // Rebuild the CPU gate from the catalog and discard the old settled-cut stamp.
    // The renderer only sends deltas. An unchanged page will not be re-announced.
    w.representation_index_mut()
        .unwrap()
        .apply_resident_page_deltas(&[0], &[]);
    let previous = w.representation_index().unwrap();
    let mut config = previous.config();
    config.max_error_px *= 0.9;
    let replacement = RepresentationIndex::new(
        config,
        previous.nodes().to_vec(),
        w.resource::<StaticScene>()
            .unwrap()
            .pages()
            .len()
            .try_into()?,
    )?;
    w.install_representations(replacement)?;
    let current = w.representation_index_mut().unwrap();
    let version = current.residency_version();
    current.apply_resident_page_deltas(&[0], &[]);
    assert_eq!(
        version,
        current.residency_version(),
        "lost GPU feedback on retune"
    );
    let bad = RepresentationIndex::new(config, Vec::new(), 0)?;
    assert!(w.install_representations(bad).is_err());
    let second = visit(&mut w, 1, 2)?;
    assert_eq!(visit(&mut w, 3, 3)?, first);
    let third = visit(&mut w, 2, 4)?;
    let has = |id| assets.get(AssetHandle::<MeshAsset>::new(id)).is_some();
    assert!(has(first) && !has(second) && has(third));
    assert_eq!(
        (stats(&w).loads, stats(&w).evictions, stats(&w).page_changes),
        (3, 1, 5)
    );
    let version = w.representation_index().unwrap().residency_version();
    for frame in 5..14 {
        prepare(&mut w, &assets, frame, false)?;
    }
    assert_eq!(
        w.representation_index().unwrap().residency_version(),
        version
    );
    prepare(&mut w, &assets, 14, false)?;
    assert!(!has(first) && has(third));
    assert_eq!(stats(&w).page_changes, 7);
    assert_eq!(visit(&mut w, 0, 15)?, first);
    assert_eq!(stats(&w).loads, 4);
    // A full replacement must invalidate feedback even with matching page counts.
    install(&mut w, &assets, &io, dir.path().join("regions"))?;
    let current = w.representation_index_mut().unwrap();
    let version = current.residency_version();
    current.apply_resident_page_deltas(&[0], &[]);
    assert_ne!(version, current.residency_version());
    drop(w);
    assert!(!has(first) && !has(third));
    Ok(())
}

#[test]
fn pressure_pins_crossfades_and_published_frames_then_reloads_the_cold_cut() -> Result<()> {
    use crate::static_scene::handoff::Handoffs;
    use engine_core::time::{EngineClock, FrameInput};

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pinned");
    fixture(&path)?;
    let io = IoPool::new(1, Default::default())?;
    let assets = registry();
    let mut w = world()?;
    w.insert_resource(StreamingConfig {
        hlod_cache_bytes: 0,
        ..w.config()
    });
    install(&mut w, &assets, &io, path)?;
    let stats = |w: &World| {
        w.resource::<StaticScene>()
            .unwrap()
            .archive_stats()
            .unwrap()
    };
    let mut history = Handoffs::default();
    let mut clock = EngineClock::default();
    let mut draw = |w: &World, visible| {
        let mut frame = StaticScene::snapshot(w, None, None);
        let scene = w.resource::<StaticScene>().unwrap();
        history.advance(
            scene.pages(),
            &mut frame,
            clock.advance(FrameInput::WARMUP),
            |_| visible,
        );
        frame
    };
    assert_eq!(view(&mut w, -90.)?.fallback_pages, 1);
    prepare(&mut w, &assets, 1, true)?;
    let loaded = draw(&w, true);
    let handle = AssetHandle::<MeshAsset>::new(loaded.pages[0].mesh);
    let old = Arc::downgrade(&assets.get(handle).unwrap());
    assert!(stats(&w).decoded_bytes > 0);
    assert_eq!(stats(&w).over_budget_bytes, stats(&w).decoded_bytes);
    let warm_version = w.representation_index().unwrap().residency_version();
    drop(loaded);

    // The parent departs, is hidden for a frame and comes back mid-transition.
    view(&mut w, 0.)?;
    prepare(&mut w, &assets, 2, true)?;
    assert!(draw(&w, false).overlap.is_none());
    prepare(&mut w, &assets, 3, true)?;
    let in_flight = draw(&w, true);
    assert!(
        in_flight
            .overlap
            .as_ref()
            .is_some_and(|fade| fade.outgoing[0].0.mesh == handle.id)
    );
    for tick in 4..40 {
        prepare(&mut w, &assets, tick, true)?;
        draw(&w, true);
    }
    assert!(old.upgrade().is_some());
    assert_eq!(
        w.representation_index().unwrap().residency_version(),
        warm_version
    );
    drop(in_flight);
    prepare(&mut w, &assets, 40, true)?;
    assert_eq!((stats(&w).decoded_bytes, stats(&w).evictions), (0, 1));
    assert!(old.upgrade().is_none());
    assert!(assets.get(handle).is_none());
    assert_ne!(
        w.representation_index().unwrap().residency_version(),
        warm_version
    );

    let fallback = view(&mut w, -90.)?;
    assert_eq!((fallback.row_count, fallback.fallback_pages), (6, 1));
    prepare(&mut w, &assets, 41, true)?;
    let revisited = StaticScene::snapshot(&w, None, None);
    assert_eq!(revisited.pages[0].mesh, handle.id);
    assert_eq!((stats(&w).loads, stats(&w).page_changes), (2, 3));
    drop(w);
    assert!(
        assets.get(handle).is_some(),
        "the submitted frame still needs its mesh"
    );
    drop(revisited);
    assert!(assets.get(handle).is_none());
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
