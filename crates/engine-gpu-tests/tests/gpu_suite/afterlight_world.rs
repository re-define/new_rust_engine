use super::*;
use engine_runtime::assets::ArchiveDirs;
use engine_runtime::{EngineRuntime, scene::CelestialFrame};
use engine_world::static_scene::StaticScene;
use std::collections::BTreeSet;

fn collect_visible_tree_blocks(world: &engine_world::World) -> (BTreeSet<u32>, usize) {
    let scene = world.resource::<StaticScene>().unwrap();
    let selection = world.representation_selection().unwrap();
    let mut original = BTreeSet::new();
    let mut trees = BTreeSet::new();
    let mut rows = 0;
    for &id in &selection.visible {
        let page = scene.page(id);
        if page.wind && page.horizon {
            assert!(!page.is_aggregate());
            assert!(trees.insert(id));
            rows += page.rows.len();
        }
        if page.is_aggregate() {
            for &leaf in &page.sources {
                assert!(original.insert(leaf), "overlap on leaf {leaf}");
            }
        } else {
            assert!(original.insert(id), "duplicate original {id}");
        }
    }
    assert!(
        selection
            .prewarm
            .iter()
            .all(|id| !selection.visible.contains(id))
    );
    (trees, rows)
}

fn check_skyline_clustered_peak(
    engine: &mut EngineRuntime,
    package: &StudioScene,
    cel: &CelestialFrame,
    size: [u32; 2],
) -> Result<()> {
    // Phase 2: dense district skyline streams >8192 clustered instances alongside indexed water.
    let mut peak = 0;
    let mut skyline_mixed = false;
    let skyline_cam = make_camera(
        package.camera(),
        (glam::DVec3::new(0., 198., 190.), glam::DVec3::ZERO),
        size,
        size,
        cel,
        [0.; 2],
    );
    for i in 0..72 {
        let out = engine.step_frame(
            skyline_cam.clone(),
            FrameInput::BENCHMARK,
            i == 71,
            None,
            cel.phase,
        )?;
        let gs = out.metrics.gpu_stream;
        peak = peak.max(gs.dag_instances_active);
        skyline_mixed |= gs.static_blocks.indexed_rows > 0
            && gs.static_blocks.rows > gs.static_blocks.indexed_rows;
        if i == 71 {
            assert_eq!(out.rgba8.unwrap().len(), (size[0] * size[1] * 4) as usize);
        }
    }
    assert!(peak > 8192, "only {peak} clustered instances");
    assert!(skyline_mixed, "no mixed indexed and clustered static pages");
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_climb_streams_tree_blocks_without_growing_the_simulation() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    let package = packages::afterlight()?;
    let run = packages::StudioRun {
        size: [640, 360],
        npcs: package.default_npcs(),
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&package)?;
    let train = engine
        .world
        .query::<engine_world::LightComponent>()
        .find(|(_, l)| matches!(l.kind, engine_world::LightKind::Spot { .. }))
        .expect("headlight")
        .0;
    let (base, focus) = package.sample_camera(0.);
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let low = prime_view(&mut engine.world, package.camera(), (base, focus), run.size)?;
    let cfg = engine.world.config();
    let mut layers = Vec::new();
    let mut counts = Vec::new();
    let mut saw_mixed = false;
    let mut saw_hlod = false;
    let mut warm = false;
    let mut reused = 0;
    let mut start = None;
    let mut end = None;
    let mut loaded = Vec::new();
    let rise = glam::DVec3::Y * 152.;
    // Isolate elevation from pitch. Only the near-vertical view should
    // widen the detail sector. Independent module activation stays constant for both.
    for (leg, view) in [
        (base, focus),
        (base + rise, focus + rise),
        (base + rise, focus),
        (base, focus),
    ]
    .into_iter()
    .enumerate()
    {
        let cam = make_camera(package.camera(), view, run.size, run.size, &cel, [0.; 2]);
        for _ in 0..48 {
            let out =
                engine.step_frame(cam.clone(), FrameInput::BENCHMARK, false, None, cel.phase)?;
            let stats = engine.world.last_streaming_stats;
            assert!(stats.committed_entities as usize <= cfg.max_spawns_per_frame);
            if leg <= 1 {
                assert_eq!(stats.activated_chunks, low.activated_chunks);
                assert_eq!(stats.loaded_chunks, low.loaded_chunks);
            }
            let b = out.metrics.gpu_stream.static_blocks;
            saw_mixed |= b.indexed_rows > 0 && b.rows > b.indexed_rows;
            saw_hlod |= b.aggregated_pages > 0;
            warm |= b.warmed_pages > 0;
            reused = reused.max(b.reused_rows);
            assert!(b.reused_rows + b.patched_rows <= b.rows);
            assert_eq!(out.metrics.gpu_stream.shadow_jobs_dropped, [0; 4]);
            let pos = engine.world.world_position(train).unwrap();
            start.get_or_insert(pos);
            end = Some(pos);
        }
        let stats = engine.world.last_streaming_stats;
        assert_eq!(stats.deferred_transitions, 0);
        assert_eq!(engine.agent_ids().len(), run.npcs);
        let (trees, rows) = collect_visible_tree_blocks(&engine.world);
        loaded.push(stats.loaded_chunks);
        counts.push((trees.len(), rows));
        layers.push(trees);
    }
    assert!(saw_mixed && saw_hlod && warm && reused > 0);
    assert!(
        counts[0].1 > 0 && counts[1].1 > counts[0].1 && counts[3].1 < counts[1].1,
        "{counts:?}"
    );
    assert_eq!(layers[1], layers[2], "maximum horizon already reached");
    assert!(layers[0].is_subset(&layers[3]) && layers[3].is_subset(&layers[1]));
    assert!(start.unwrap().distance(end.unwrap()) > 2.);
    println!(
        "Afterlight tree (blocks,rows) {counts:?} activated={} loaded={loaded:?} agents={} peak reused={reused}",
        low.activated_chunks, run.npcs
    );

    check_skyline_clustered_peak(&mut engine, &package, &cel, run.size)
}

fn cook_and_load_afterlight(
    folder: &std::path::Path,
    run: &packages::StudioRun,
) -> Result<(
    EngineRuntime,
    engine_runtime::scene::SceneClock,
    StudioScene,
)> {
    let assets = packages::assets();
    let source = packages::afterlight()?;
    let expected = {
        let (ctx, _) = source.build_cpu(&assets, 0, Some(assets.join(ArchiveDirs::DEV_DAG_DIR)))?;
        let info = *ctx.world.resource::<scene_afterlight::Inventory>().unwrap();
        // The 128 m district contains 374 source cells including geometry-only tiles.
        assert_eq!(ctx.world.config().chunk_size_m, 128.);
        assert_eq!(info.cells, 374);
        assert!(info.unique_triangles > 1_000_000);
        assert!(info.instanced_triangles > 500_000_000 && info.lamps > 10000);
        let cells = source.cook_cells(&ctx.world, &ctx.assets, folder, 0)?;
        // Geometry-only tiles are packed in static.rpack and need no ECS file.
        assert_eq!(cells, ctx.world.blueprints().len());
        assert!(cells > 0 && cells <= info.cells);
        ctx.world
            .blueprints()
            .iter()
            .map(|(&coord, source)| (coord, source.content_bounds()))
            .collect::<Vec<_>>()
    };
    let scene = packages::catalog()?.open(folder)?;
    let (engine, clock) = run.load_offscreen(&scene)?;
    assert!(!engine.synchronous_streaming);
    let catalog = engine.world.blueprints();
    assert_eq!(catalog.len(), expected.len());
    for (coord, expected_bounds) in expected {
        let engine_world::ChunkSource::File { path, info } = &catalog[&coord] else {
            anyhow::bail!("cooked cell {coord:?} was regenerated in memory");
        };
        assert_eq!(info.file_bytes, path.metadata()?.len());
        assert_eq!(info.content_bounds, expected_bounds);
    }
    assert!(
        engine
            .world
            .resource::<scene_afterlight::Inventory>()
            .is_none()
    );
    Ok((engine, clock, scene))
}

fn settle_cooked_segment(
    engine: &mut EngineRuntime,
    camera: &engine_render_core::CameraSnapshot,
    phase: &str,
    segment: usize,
    totals: &mut [u32; 2],
) -> Result<()> {
    use engine_render_core::layout::MAX_LIGHTS;
    use engine_world::GeometryMode;
    let mut stable = 0;
    for frame in 0..120 {
        let input = if frame == 0 {
            FrameInput::BENCHMARK.with_camera_cut()
        } else {
            FrameInput::BENCHMARK
        };
        let out = engine.step_frame(camera.clone(), input, false, None, phase)?;
        let stats = engine.world.last_streaming_stats;
        totals[0] += stats.chunks_loaded_this_frame;
        totals[1] += stats.chunks_unloaded_this_frame;
        let gpu = out.metrics.gpu_stream;
        assert!(gpu.lights[1] <= MAX_LIGHTS && gpu.lights[0] >= gpu.lights[1] + gpu.lights[2]);
        if stats.pending_reads
            + stats.pending_builds
            + stats.deferred_transitions
            + stats.staged_entities
            == 0
        {
            stable += 1;
        } else {
            stable = 0;
        }
        if stable >= 10 && frame >= 36 {
            assert!(
                gpu.geom_root_pages_resident > 512
                    && gpu.geom_root_pages_resident <= gpu.geom_root_pages_capacity
            );
            assert!(gpu.lights[1] > 20 && gpu.dag_instances_active > 0);
            // Water uses indexed draws. Its pages leave the visible set on the
            // inland leg, while the clustered district and its lamps remain.
            let pages = engine.world.resource::<StaticScene>().unwrap();
            let selected = engine.world.representation_selection().unwrap();
            let indexed: u32 = selected
                .visible
                .iter()
                .map(|&id| pages.page(id))
                .filter(|page| page.policy.mode == GeometryMode::Traditional)
                .map(|page| page.rows.len() as u32)
                .sum();
            assert_eq!(indexed > 0, segment != 1, "water cut in segment {segment}");
            assert_eq!(gpu.static_blocks.indexed_rows, indexed, "segment {segment}");
            break;
        }
    }
    assert!(stable >= 10, "did not settle in segment {segment}");
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn afterlight_cooked_cells_retire_and_recreate_the_same_street_lights() -> Result<()> {
    use engine_world::{LightComponent, LightKind};
    use glam::DVec3;
    let tmp = packages::scratch()?;
    let folder = tmp.path().join("cooked");
    let run = packages::StudioRun {
        size: [480, 270],
        ..Default::default()
    };
    let (mut engine, mut clock, scene) = cook_and_load_afterlight(&folder, &run)?;
    let cel = clock.publish_daylight(&mut engine.world, None, false, FrameInput::WARMUP);
    let (eye, focus) = scene.sample_camera(0.);
    let mut retired = Vec::new();
    let mut original = Vec::new();
    let mut totals = [0, 0];
    for (segment, offset) in [DVec3::ZERO, DVec3::X * 864., DVec3::ZERO]
        .into_iter()
        .enumerate()
    {
        let camera = make_camera(
            scene.camera(),
            (eye + offset, focus + offset),
            run.size,
            run.size,
            &cel,
            [0.; 2],
        );
        settle_cooked_segment(&mut engine, &camera, cel.phase, segment, &mut totals)?;
        if segment != 0 {
            assert!(retired.iter().all(|id| !engine.world.is_alive(*id)));
        }
        let mut locations = Vec::new();
        for (id, light) in engine.world.query::<LightComponent>() {
            let p = engine.world.world_position(id).unwrap();
            if p.length() < 32. && matches!(light.kind, LightKind::TubeArea { .. }) {
                locations.push((p.to_array().map(f64::to_bits), light.casts_shadows));
                if segment == 0 {
                    retired.push(id);
                }
            }
        }
        locations.sort_unstable();
        match segment {
            0 => {
                // Both shadowed storefront strips and unshadowed fill lights
                // must survive the cooked-cell round trip, including their flags.
                assert!(locations.iter().any(|&(_, casts)| casts));
                assert!(locations.iter().any(|&(_, casts)| !casts));
                original = locations;
            }
            1 => assert!(locations.is_empty()),
            _ => assert_eq!(locations, original),
        }
    }
    assert!(totals[0] > 0 && totals[1] > 0);
    engine.flush_gpu()?;
    drop(engine);
    tmp.close()?;
    Ok(())
}
