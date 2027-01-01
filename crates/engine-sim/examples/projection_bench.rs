//! CPU-only snapshot replay. One changed spatial block per edit, with a
//! previous snapshot retained across each edit to check immutable publication.
use anyhow::{Result, ensure};
use engine_assets::{AssetRegistry, primitives};
use engine_core::time::FrameTime;
use engine_render_api::{CameraSnapshot, RenderSnapshot};
use engine_sim::{ExtractionCache, SkinSlices, SnapshotInput};
use engine_world::{ChunkBlueprint, EntitySpawnDesc, TintComponent, World};
use glam::{DVec3, Mat4, Vec3};
use std::time::Instant;

fn main() -> Result<()> {
    const ROWS: usize = 32_768;
    let mut args = std::env::args().skip(1);
    let lights = match args.next().as_deref() {
        None => None,
        Some("lights") => Some(engine_world::LightComponent::point([1.; 3], 1., 0.25, 0.1)),
        _ => anyhow::bail!("usage: projection_bench [lights]"),
    };
    ensure!(args.next().is_none(), "usage: projection_bench [lights]");
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("projection", primitives::unit_cube());
    let mut world = World::new(Default::default(), 64)?;
    world.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                light: lights,
                world_position: DVec3::new(0., 0., 30.),
                mesh: mesh.id,
                ..Default::default()
            };
            ROWS
        ],
        ..Default::default()
    });
    world.update_streaming(DVec3::ZERO)?;
    let camera = CameraSnapshot {
        world_pos: DVec3::ZERO,
        target: DVec3::NEG_Z,
        fov_y_rad: 1.,
        near: 0.1,
        aspect: 16. / 9.,
        width: 1280,
        height: 720,
        hour_of_day: 12.,
        sun_toward_sky: Vec3::Y,
        moon_toward_sky: Vec3::NEG_Y,
        wind_strength: 0.,
        exposure_ev: 0.,
        jitter_ndc: [0.; 2],
    };
    let skins = SkinSlices::default();
    let mut cache = ExtractionCache::default();
    let mut last: Option<RenderSnapshot> = None;
    let mut samples = [Vec::new(), Vec::new()];
    for frame_id in 1..=513 {
        let edit = frame_id % 2 == 0;
        let previous = last
            .as_ref()
            .and_then(|s| s.scene.instances().next())
            .map(|row| (row.entity(), row.surface().tint));
        let tint = [frame_id as f32 / 1024., 0.5, 1., 1.];
        if let Some((id, _)) = previous
            && edit
        {
            world.insert_component(id, TintComponent(tint));
        }
        let input = SnapshotInput {
            time: FrameTime {
                frame_id,
                history_epoch: 1,
                ..Default::default()
            },
            camera: camera.clone(),
            prev_view_proj: Mat4::IDENTITY,
            entity_skin_slices: &skins,
            entity_prev_skin_slices: &skins,
            foliage_skin_base: None,
            prev_foliage_skin_base: None,
            skin_matrices: Vec::new(),
            selected_entity: None,
            extensions: Default::default(),
        };
        let start = Instant::now();
        let snapshot = cache.extract(&world, &assets, input).finish()?;
        let us = start.elapsed().as_secs_f64() * 1e6;
        let stats = cache.render_world.stats();
        ensure!(
            snapshot.scene.instance_count() == ROWS,
            "incomplete projection"
        );
        if let Some((_, before)) = previous {
            let retired = last.take().unwrap();
            ensure!(
                retired.scene.instances().next().unwrap().surface().tint == before,
                "old frame changed"
            );
            let expected = if edit { tint } else { before };
            ensure!(
                snapshot.scene.instances().next().unwrap().surface().tint == expected,
                "wrong tint"
            );
            ensure!(
                stats.updated == usize::from(edit) && stats.created == 0,
                "unrelated page rebuilt"
            );
            ensure!(
                stats.shared + stats.updated == cache.render_world.page_count(),
                "lost page"
            );
            cache.resume_frame(retired.into_buffers());
            samples[usize::from(edit)].push(us);
        } else {
            println!("rows={ROWS} cold_us={us:.2} pages={}", stats.created);
        }
        last = Some(snapshot);
    }
    for (kind, mut times) in ["steady", "one_edit"].into_iter().zip(samples) {
        times.sort_unstable_by(f64::total_cmp);
        let p = |n: usize| times[(times.len() * n).div_ceil(100) - 1];
        println!(
            "{kind} samples={} p50_us={:.2} p95_us={:.2} p99_us={:.2}",
            times.len(),
            p(50),
            p(95),
            p(99)
        );
    }
    Ok(())
}
