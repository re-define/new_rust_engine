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
    let mut batch = CellBatch::new(&[ExternalChunk {
        coord: [1, 0, -1],
        file: "empty.json".into(),
        info: None,
    }]);
    assert!(!batch.needs(glam::IVec3::new(1, 0, -1)));
    assert!(batch.needs(glam::IVec3::new(1, 1, -1)));
    batch.add([cell(1, 20.), cell(2, 36.)]);
    batch.add([cell(2, 40.)]);
    batch.install(&mut w, &assets)?;
    let pages = w.resource::<StaticScene>().unwrap().pages();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].rows.len(), 1);
    assert_eq!(pages[0].rows[0].model_at(pages[0].origin).w_axis.x, 40.);
    Ok(())
}

#[test]
fn manifest_validates_chunk_coords_and_rejects_invalid_specs() -> Result<()> {
    let mut r = SceneRegistry::default();
    let no_op: Build<()> = |_, _, _| Ok(());
    r.register("example", no_op, |eye| eye)?;
    for name in ["example", "", "   "] {
        assert!(r.register(name, no_op, |eye| eye).is_err(), "{name:?}");
    }
    let spec = serde_json::json!({
        "version":1,"title":"Test","builder":"example","npcs":0,
        "streaming":{"loading_range_m":50},
        "chunks": [
            {"coord": [2, -3], "file": "cell_2_-3.wcell"},
            {"coord": [2, 1, -3], "file": "cell_2_1_-3.wcell"}
        ],
        "camera":{"tour_seconds":1,"fly_speed":2,"fov_y_degrees":60,"near":0.1,"keys":[
            {"t":0,"eye":[0,0,1],"target":[0,0,0]},
            {"t":1,"eye":[1,0,1],"target":[1,0,0]}]}
    });
    let parse = |v: &serde_json::Value| r.parse(&v.to_string(), Path::new("test/scene.json"));
    let local = r.parse(&spec.to_string(), Path::new("scene.json"))?;
    // A bare file name still has a canonical scene root for relative audio.
    assert_eq!(
        local.directory().canonicalize()?,
        Path::new(".").canonicalize()?
    );
    let mut p = parse(&spec)?;
    assert_eq!(p.directory(), Path::new("test"));
    assert_eq!(p.manifest.streaming.loading_range_m, 50.0);
    assert_eq!(p.manifest.chunks[0].coord, [2, 0, -3]);
    assert_eq!(p.manifest.chunks[1].coord, [2, 1, -3]);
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
        ("/chunks/1/coord", serde_json::json!([2, 0, -3])),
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
    let build: Build<(usize, bool)> = |b, _, npcs| {
        let mesh = b
            .assets()
            .insert_named("cpu_cube", engine_assets::primitives::unit_cube())
            .id;
        if !b.needs_source_cell(glam::IVec3::ZERO) {
            return Ok((npcs, false));
        }
        b.publish_cells([ChunkBlueprint {
            coord: glam::IVec3::ZERO,
            content_bounds: Some([DVec3::ZERO, DVec3::new(680., 12., 20.)]),
            detail_entities: vec![engine_world::EntitySpawnDesc {
                mesh,
                world_position: DVec3::new(2.0, 0.0, 2.0),
                tags: engine_core::EntityTags::SPATIALLY_LOADED | engine_core::EntityTags::VISIBLE,
                ..Default::default()
            }],
            ..Default::default()
        }]);
        Ok((npcs, true))
    };
    r.register("cpu_demo", build, |eye| eye)?;
    let spec = serde_json::json!({
        "version": 1, "title": "CpuDemo", "builder": "cpu_demo", "npcs": 3,
        "camera": {"tour_seconds": 1, "fly_speed": 2, "fov_y_degrees": 60, "near": 0.1, "keys": [
            {"t": 0, "eye": [0, 0, 1], "target": [0, 0, 0]},
            {"t": 1, "eye": [1, 0, 1], "target": [1, 0, 0]}
        ]}
    });
    // Empty manifests still load without an audio directory.
    let legacy = r.parse(&spec.to_string(), Path::new("cpu_demo/scene.json"))?;
    assert!(legacy.manifest.audio.is_empty());
    let tmp = tempfile::tempdir()?;
    std::fs::create_dir(tmp.path().join("audio"))?;
    std::fs::write(tmp.path().join("audio/bell.wav"), b"copy verbatim")?;
    // Exercise the documented scene fragment in both the authoring and
    // the cooked package, including a second ID referring to the same file.
    let manual = include_str!("../../../../docs/modules/engine-audio.md");
    let json = manual
        .split_once("```json")
        .expect("audio JSON example")
        .1
        .split_once("```")
        .expect("closed audio example")
        .0;
    let mut spec = spec;
    let mut fragment = serde_json::from_str::<serde_json::Value>(json)?;
    spec["audio"] = fragment["audio"].take();
    spec["audio"]["clips"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"id":"echo","file":"audio/bell.wav"}));
    let pkg = r.parse(&spec.to_string(), &tmp.path().join("scene.json"))?;
    let (ctx, (count, generated)) = pkg.build_cpu(Path::new("."), 3, None)?;
    assert_eq!(count, 3);
    assert!(generated);
    assert_eq!(ctx.world.blueprints().len(), 1);
    assert!(ctx.assets.type_revision::<engine_assets::MeshAsset>() >= 1);

    let dir = tmp.path().join("cooked");
    let cooked = pkg.cook_cells(&ctx.world, &ctx.assets, &dir, 3)?;
    assert_eq!(cooked, 1);
    let cooked = r.open(&dir)?;
    let info = cooked.manifest.chunks[0].info.unwrap();
    assert_eq!(
        info.file_bytes,
        dir.join("cell_0_0.wcell").metadata()?.len()
    );
    std::fs::remove_file(tmp.path().join("audio/bell.wav"))?;
    assert_eq!(std::fs::read(dir.join("audio/bell.wav"))?, b"copy verbatim");
    let (mut loaded, (_, generated)) = cooked.build_cpu(tmp.path(), 3, None)?;
    assert!(!generated);
    let timeline = loaded
        .world
        .resource_mut::<engine_audio::AudioTimeline>()
        .unwrap();
    assert!(timeline.drain_due(2.)?.is_empty());
    assert_eq!(
        timeline.drain_due(2.5)?,
        [engine_audio::AudioEvent::play("bell")]
    );
    assert_eq!(
        loaded.world.blueprints()[&glam::IVec3::ZERO].content_bounds(),
        ctx.world.blueprints()[&glam::IVec3::ZERO].content_bounds()
    );
    // Contact the far end of a landmark whose authoring cell is outside the loading ring.
    assert_eq!(
        loaded
            .world
            .update_streaming(DVec3::X * 680.)?
            .activated_chunks,
        1
    );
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
    assert_eq!(manifest_path, proj_dir.join("scene.json"));
    let mut reg = SceneRegistry::default();
    register_project_builder(&mut reg)?;
    let mut pkg = reg.open(&manifest_path)?;
    assert_eq!(pkg.builder_name(), "project");

    let local_rel = copy_asset_into_project(&local_src_path, pkg.directory())?;
    let (mut initial, _) = pkg.build_cpu(tmp.path(), 0, None)?;
    let bindings = initial
        .world
        .resource_mut::<ProjectAssetBindings>()
        .unwrap();
    let texture = |path| SceneAssetEntry {
        id: "albedo".to_owned(),
        path,
        kind: SceneAssetKind::Texture,
        shading: None,
        srgb: true,
    };
    let (local_id, added) = pkg.link_asset(
        bindings,
        &initial.assets,
        tmp.path(),
        texture(local_rel.clone()),
    )?;
    assert!(added);
    assert!(
        !pkg.link_asset(bindings, &initial.assets, tmp.path(), texture(local_rel))?
            .1
    );
    let ext_norm = normalize_manifest_path(&ext_tex_path, pkg.directory());
    let (ext_id, _) = pkg.link_asset(bindings, &initial.assets, tmp.path(), texture(ext_norm))?;
    assert_ne!(local_id, ext_id, "distinct files with colliding names");
    assert!(pkg.placements().is_empty());
    assert!(
        bindings
            .entries
            .values()
            .all(|asset| matches!(asset, LoadedProjectAsset::Texture { card: None, .. }))
    );
    assert!(
        pkg.link_asset(
            bindings,
            &initial.assets,
            tmp.path(),
            texture("missing.png".into())
        )
        .is_err()
    );
    assert_eq!(pkg.declared_assets().len(), 2);
    assert_eq!(bindings.entries.len(), 2);
    // Simulate a placement authored in an existing project.
    pkg.manifest.placements.push(ScenePlacement {
        name: "LocalCard".into(),
        asset: local_id.clone(),
        position: [0.0, 0.0, 0.0],
        rotation_deg: [0.0; 3],
        scale: [1.0; 3],
        cast_shadow: true,
    });
    assert!(pkg.unlink_asset(bindings, &local_id).is_err());
    assert!(bindings.entries.contains_key(&local_id));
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
    assert!(
        inv.iter()
            .any(|a| a.manifest_asset_id.as_deref() == Some(&local_id)
                && a.category == engine_telemetry::AssetCategory::Mesh)
    );
    assert!(
        !inv.iter()
            .any(|a| a.manifest_asset_id.as_deref() == Some(&ext_id)
                && a.category == engine_telemetry::AssetCategory::Mesh)
    );
    assert_eq!(local_row.origin, engine_telemetry::AssetOriginKind::Local);
    assert_eq!(ext_row.origin, engine_telemetry::AssetOriginKind::External);
    Ok(())
}

#[test]
fn import_isolates_sibling_files_and_rejects_incomplete_models() -> Result<()> {
    use std::fs;
    let tmp = tempfile::tempdir()?;
    let project = tmp.path().join("scene");
    let src = tmp.path().join("model.gltf");
    let image = tmp.path().join("base color.png");
    fs::write(
        &src,
        r#"{"images":[{"uri":"base%20color.png"},{"uri":"base%20color.png"}]}"#,
    )?;
    assert!(copy_asset_into_project(&src, &project).is_err());
    assert_eq!(fs::read_dir(project.join("assets"))?.count(), 0);
    let mut paths = Vec::new();
    for bytes in [b"first".as_slice(), b"second"] {
        fs::write(&image, bytes)?;
        let model = project.join(copy_asset_into_project(&src, &project)?);
        paths.push(model.with_file_name("base color.png"));
        paths.push(project.join(copy_asset_into_project(&image, &project)?));
    }
    for (i, path) in paths.iter().enumerate() {
        assert_eq!(
            fs::read(path)?,
            if i < 2 {
                b"first".as_slice()
            } else {
                b"second"
            }
        );
    }
    for uri in [
        "%2e%2e/nested.bin",
        "/asset.bin",
        "file:///x.bin",
        "https://example.invalid/a.bin",
    ] {
        let json = serde_json::json!({"buffers":[{"uri":uri}]});
        fs::write(&src, json.to_string())?;
        assert!(
            copy_asset_into_project(&src, &project)
                .unwrap_err()
                .root_cause()
                .to_string()
                .contains("invalid relative")
        );
    }

    // A GLB can still reference files beside it. Preserve its original
    // bytes, resolve percent-encoded UTF-8, and skip inline data.
    let binary = tmp.path().join("ship.glb");
    let mut json = br#"{"asset":{"version":"2.0"},"images":[{"uri":"textures/%E8%89%B2.png"},{"uri":"data:image/png;base64,YQ=="}]}"#.to_vec();
    json.resize(json.len().next_multiple_of(4), b' ');
    let mut glb = b"glTF".to_vec();
    for word in [2u32, 20 + json.len() as u32, json.len() as u32] {
        glb.extend(word.to_le_bytes());
    }
    glb.extend(b"JSON");
    glb.extend(json);
    fs::write(&binary, &glb)?;
    assert!(copy_asset_into_project(&binary, &project).is_err());
    let path = tmp.path().join("textures/色.png");
    fs::create_dir(path.parent().unwrap())?;
    fs::write(&path, b"texture")?;
    let file = project.join(copy_asset_into_project(&binary, &project)?);
    assert_eq!(fs::read(&file)?, glb);
    assert_eq!(
        fs::read(file.parent().unwrap().join("textures/色.png"))?,
        b"texture"
    );
    Ok(())
}
