use super::manifest::ExternalChunk;
use super::registry::Build;
use super::*;
use engine_world::StreamingConfig;
use glam::DVec3;
use std::path::Path;

#[test]
fn source_replacement_precedes_render_tile_extraction() -> Result<()> {
    use engine_core::EntityTags as T;
    use engine_world::static_scene::StaticScene;
    let assets = AssetRegistry::new();
    let mesh = assets
        .insert_named("block", engine_assets::primitives::unit_cube())
        .id;
    let mut w = World::new(
        StreamingConfig {
            chunk_size_m: 16.,
            representation: Some(engine_world::RepresentationConfig {
                leaf_m: 64.,
                levels: 2,
                aggregate_m: 100.,
                hysteresis_m: 2.,
                prewarm_m: 8.,
                max_error_px: 1.5,
                warmup_frames: 5,
            }),
            ..Default::default()
        },
        8,
    )?;
    let cell = |x, position| ChunkBlueprint {
        coord: glam::IVec3::new(x, 0, -1),
        shared_entities: vec![engine_world::EntitySpawnDesc {
            mesh,
            world_position: DVec3::new(position, 0., -4.),
            tags: T::SPATIALLY_LOADED | T::VISIBLE,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut batch = CellBatch::default();
    batch.add([cell(1, 20.), cell(2, 36.)]);
    batch.add([cell(2, 40.)]);
    batch.install(
        &mut w,
        &assets,
        &[ExternalChunk {
            coord: [1, 0, -1],
            file: "empty.json".into(),
        }],
    )?;
    let pages = w.resource::<StaticScene>().unwrap().pages();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].rows.len(), 1);
    assert_eq!(pages[0].rows[0].model_at(pages[0].origin).w_axis.x, 40.);
    Ok(())
}

#[test]
fn manifest_supports_both_2d_and_3d_external_chunk_coords() -> Result<()> {
    let mut r = SceneRegistry::default();
    let no_op: Build<()> = |_, _, _| Ok(());
    r.register("vertical", no_op, |eye| eye)?;
    let spec = serde_json::json!({
        "version": 1, "title": "Vertical", "builder": "vertical", "npcs": 0,
        "chunks": [
            {"coord": [2, -3], "file": "cell_2_-3.wcell"},
            {"coord": [2, 1, -3], "file": "cell_2_1_-3.wcell"}
        ],
        "camera": {"tour_seconds": 1, "fly_speed": 2, "fov_y_degrees": 60, "near": 0.1, "keys": [
            {"t": 0, "eye": [0, 0, 1], "target": [0, 0, 0]},
            {"t": 1, "eye": [1, 0, 1], "target": [1, 0, 0]}
        ]}
    });
    let pkg = r.parse(&spec.to_string(), Path::new("vert/scene.json"))?;
    assert_eq!(pkg.manifest.chunks[0].coord, [2, 0, -3]);
    assert_eq!(pkg.manifest.chunks[1].coord, [2, 1, -3]);
    // Duplicate 2D & equivalent 3D coord `[2, 0, -3]` must be rejected.
    let mut dup = spec.clone();
    dup["chunks"][1]["coord"] = serde_json::json!([2, 0, -3]);
    assert!(
        r.parse(&dup.to_string(), Path::new("vert/scene.json"))
            .is_err()
    );
    Ok(())
}

#[test]
fn reject_invalid_manifests_before_creating_a_world() -> Result<()> {
    let mut r = SceneRegistry::default();
    let no_op: Build<()> = |_, _, _| Ok(());
    r.register("example", no_op, |eye| eye)?;
    assert!(r.register("example", no_op, |eye| eye).is_err());
    let spec = serde_json::json!({
        "version":1,"title":"Test","builder":"example","npcs":0,
        "streaming":{"loading_range_m":50},
        "camera":{"tour_seconds":1,"fly_speed":2,"fov_y_degrees":60,"near":0.1,"keys":[
            {"t":0,"eye":[0,0,1],"target":[0,0,0]},
            {"t":1,"eye":[1,0,1],"target":[1,0,0]}]}
    });
    let parse = |v: &serde_json::Value| r.parse(&v.to_string(), Path::new("test/scene.json"));
    let mut p = parse(&spec)?;
    assert_eq!(p.directory(), Path::new("test"));
    assert_eq!(p.manifest.streaming.loading_range_m, 50.0);
    assert_eq!(p.sample_camera(0.5).0, DVec3::new(0.5, 0.0, 1.0));
    let mut override_path = spec["camera"].clone();
    override_path["fly_speed"] = 16.into();
    p.set_camera(serde_json::from_value(override_path.clone())?)?;
    assert_eq!(p.camera().fly_speed, 16.);
    override_path["keys"][0]["t"] = 1.into();
    assert!(
        p.set_camera(serde_json::from_value(override_path)?)
            .is_err()
    );
    assert_eq!(p.sample_camera(0.5).0, DVec3::new(0.5, 0.0, 1.0));
    for (key, value) in [
        ("/builder", serde_json::json!("missing")),
        ("/version", serde_json::json!(2)),
        ("/streaming", serde_json::json!({"max_spawns_per_frame":0})),
        ("/streaming/loading_range_m", serde_json::json!(4000)),
        ("/camera/keys/1/t", serde_json::json!(0)),
        ("/camera/tour_seconds", serde_json::json!(0)),
        ("/camera/keys/1/target", serde_json::json!([1, 0, 1])),
    ] {
        let mut bad = spec.clone();
        *bad.pointer_mut(key).unwrap() = value;
        assert!(parse(&bad).is_err(), "{key}");
    }
    Ok(())
}

#[test]
fn build_cpu_and_cook_cells_run_without_vulkan() -> Result<()> {
    let mut r = SceneRegistry::default();
    let build: Build<usize> = |b, _, npcs| {
        let mesh = b
            .assets()
            .insert_named("cpu_cube", engine_assets::primitives::unit_cube())
            .id;
        b.publish_cells([ChunkBlueprint {
            coord: glam::IVec3::ZERO,
            detail_entities: vec![engine_world::EntitySpawnDesc {
                mesh,
                world_position: DVec3::new(2.0, 0.0, 2.0),
                tags: engine_core::EntityTags::SPATIALLY_LOADED | engine_core::EntityTags::VISIBLE,
                ..Default::default()
            }],
            ..Default::default()
        }]);
        Ok(npcs)
    };
    r.register("cpu_demo", build, |eye| eye)?;
    let spec = serde_json::json!({
        "version": 1, "title": "CpuDemo", "builder": "cpu_demo", "npcs": 3,
        "camera": {"tour_seconds": 1, "fly_speed": 2, "fov_y_degrees": 60, "near": 0.1, "keys": [
            {"t": 0, "eye": [0, 0, 1], "target": [0, 0, 0]},
            {"t": 1, "eye": [1, 0, 1], "target": [1, 0, 0]}
        ]}
    });
    let pkg = r.parse(&spec.to_string(), Path::new("cpu_demo/scene.json"))?;
    let (ctx, count) = pkg.build_cpu(Path::new("."), 3, None)?;
    assert_eq!(count, 3);
    assert_eq!(ctx.world.blueprints().len(), 1);
    assert!(ctx.assets.type_revision::<engine_assets::MeshAsset>() >= 1);

    let dir = std::env::temp_dir().join(format!(
        "new_rust_engine_cpu_cook_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cooked = pkg.cook_cells(&ctx.world, &ctx.assets, &dir, 3)?;
    assert_eq!(cooked, 1);
    assert!(dir.join("scene.json").is_file());
    assert!(dir.join("cell_0_0.wcell").is_file());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn scene_project_folder_resolves_local_and_external_assets_and_saves_manifest() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ext_dir = tmp.path().join("shared_kit");
    std::fs::create_dir_all(&ext_dir)?;
    let ext_tex_path = ext_dir.join("albedo_ext.png");
    let local_src_path = ext_dir.join("albedo_copy.png");
    let tiny_png = image::RgbaImage::from_pixel(4, 4, image::Rgba([220, 140, 80, 255]));
    tiny_png.save(&ext_tex_path)?;
    tiny_png.save(&local_src_path)?;

    let proj_dir = tmp.path().join("my_scene");
    let manifest_path = create_new_project(&proj_dir, "My Studio Scene")?;
    let mut reg = SceneRegistry::default();
    register_project_builder(&mut reg)?;
    let mut pkg = reg.open(&manifest_path)?;
    assert_eq!(pkg.builder_name(), "project");

    let local_rel = copy_asset_into_project(&local_src_path, pkg.directory())?;
    let local_id = pkg.add_declared_asset(SceneAssetEntry {
        id: infer_asset_id(&local_rel),
        path: local_rel,
        kind: SceneAssetKind::Texture,
        shading: None,
        srgb: true,
    });
    let ext_norm = normalize_manifest_path(&ext_tex_path, pkg.directory());
    let ext_id = pkg.add_declared_asset(SceneAssetEntry {
        id: infer_asset_id(&ext_tex_path),
        path: ext_norm,
        kind: SceneAssetKind::Texture,
        shading: None,
        srgb: true,
    });
    pkg.add_placement(ScenePlacement {
        name: "LocalCard".into(),
        asset: local_id.clone(),
        position: [0.0, 0.0, 0.0],
        rotation_deg: [0.0; 3],
        scale: [1.0; 3],
        cast_shadow: true,
    });
    pkg.save_manifest()?;

    let reloaded = reg.open(&proj_dir)?;
    assert_eq!(reloaded.declared_assets().len(), 2);
    assert_eq!(reloaded.placements().len(), 1);
    let (ctx, _) = reloaded.build_cpu(tmp.path(), 0, None)?;
    let inv = crate::build_scene_asset_inventory(
        &ctx.world,
        &ctx.assets,
        reloaded.directory(),
        reloaded.declared_assets(),
    );
    let local_row = inv
        .iter()
        .find(|a| {
            a.manifest_asset_id.as_deref() == Some(local_id.as_str())
                && a.category == engine_telemetry::AssetCategory::Texture
        })
        .expect("local texture in inventory");
    let ext_row = inv
        .iter()
        .find(|a| {
            a.manifest_asset_id.as_deref() == Some(ext_id.as_str())
                && a.category == engine_telemetry::AssetCategory::Texture
        })
        .expect("external texture in inventory");
    assert_eq!(local_row.origin, engine_telemetry::AssetOriginKind::Local);
    assert_eq!(ext_row.origin, engine_telemetry::AssetOriginKind::External);
    Ok(())
}
