use super::*;
use engine_assets::{primitives, skin_foliage_mesh};
use crate::{StreamSources, StreamingConfig};
fn config() -> StreamingConfig {
    StreamingConfig {
        representation: Some(RepresentationConfig {
            leaf_m: 32.,
            levels: 3,
            aggregate_m: 80.,
            hysteresis_m: 8.,
            prewarm_m: 22.,
            max_error_px: 1.5,
            warmup_frames: 5,
        }),
        ..Default::default()
    }
}
fn row(mesh: AssetId, x: f64) -> EntitySpawnDesc {
    EntitySpawnDesc {
        mesh,
        world_position: DVec3::new(x, 0., 1.),
        tags: T::SPATIALLY_LOADED | T::VISIBLE | T::CAST_SHADOW,
        ..Default::default()
    }
}
fn select(w: &mut World, x: f64) -> Result<StaticFrame> {
    w.stream_sync(StreamSources::camera(DVec3::X * x))?;
    Ok(StaticScene::snapshot(w, Some(2), Some(20)))
}

#[test]
fn thin_render_tiles_keep_tight_bounds_for_distance_and_coverage() -> Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("box", primitives::unit_cube()).id;
    let mut w = World::new(config(), 1)?;
    let bp = ChunkBlueprint {
        shared_entities: [1., 11., 30.].map(|x| row(mesh, x)).to_vec(),
        ..Default::default()
    };
    install_cells(&mut w, &assets, [bp])?;
    let node = &w.representation_index().unwrap().nodes()[0];
    let page = &w.resource::<StaticScene>().unwrap().pages[0];
    assert!(node.max.z - node.min.z < f64::from(page.radius));
    for r in &page.rows {
        let center = page.origin + r.center().as_dvec3();
        let radius = f64::from(r.bounds[3]);
        assert!(node.min.cmple(center - radius).all());
        assert!(node.max.cmpge(center + radius).all());
    }
    Ok(())
}

#[test]
fn identical_local_layouts_share_geometry_and_keep_distinct_world_placements() -> Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("block", primitives::unit_cube()).id;
    let mut w = World::new(config(), 1)?;
    let mut bp = ChunkBlueprint::default();
    for x in [1., 4., 7., 33., 36., 39., 65., 69., 71.] {
        bp.shared_entities.push(row(mesh, x));
    }
    install_cells(&mut w, &assets, [bp])?;
    let mut frame = select(&mut w, -110.)?;
    frame
        .pages
        .sort_by(|a, b| a.origin.x.total_cmp(&b.origin.x));
    assert_eq!(frame.pages.len(), 3);
    assert!(
        frame
            .pages
            .iter()
            .all(|p| p.is_aggregate() && p.original_rows == 3)
    );
    assert_eq!(frame.pages[1].origin.x - frame.pages[0].origin.x, 32.);
    assert_eq!(frame.pages[0].mesh, frame.pages[1].mesh);
    assert_ne!(frame.pages[1].mesh, frame.pages[2].mesh);
    Ok(())
}

#[test]
fn mid_size_meshes_build_real_hlod_proxies_without_dead_zone() -> Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets
        .insert_named("ball", primitives::uv_sphere(16, 12))
        .id;
    let mut w = World::new(config(), 1)?;
    install_cells(
        &mut w,
        &assets,
        [ChunkBlueprint {
            shared_entities: [1., 5., 9.].map(|x| row(mesh, x)).to_vec(),
            ..Default::default()
        }],
    )?;
    let frame = select(&mut w, -160.)?;
    assert!(
        frame.pages.iter().any(|p| p.is_aggregate()),
        "mid-size meshes (>128 tris) must generate real HLOD proxies instead of falling into a dead-zone"
    );
    assert!(frame.pages.iter().any(|p| matches!(
        p.layer_type,
        HlodLayerType::SimplifiedMesh | HlodLayerType::MergedMesh
    )));
    Ok(())
}

#[test]
fn a_real_indexed_parent_replaces_the_entire_subtree_but_not_its_caster_policy() -> Result<()> {
    let assets = AssetRegistry::new();
    let cube = primitives::unit_cube();
    let id = assets.insert_named("box", cube.clone()).id;
    let mut w = World::new(config(), 1)?;
    let mut bp = ChunkBlueprint::default();
    for x in [1., 5., 9., 35., 41., 57.] {
        let mut r = row(id, x);
        r.tags |= T::TRADITIONAL_MESH;
        r.scale = Vec3::new(1.5, 2., 0.25);
        r.rotation = glam::Quat::from_rotation_y(1.3);
        bp.shared_entities.push(r);
    }
    install_cells(&mut w, &assets, [bp])?;
    assert!(w.blueprints().is_empty());
    let near = select(&mut w, 0.)?;
    assert_eq!(near.row_count, 6);
    assert_eq!(near.pages.len(), 2);
    assert!(
        near.pages
            .iter()
            .all(|p| p.policy.mode == GeometryMode::Traditional)
    );
    assert_eq!(w.last_streaming_stats.total_entities, 0);
    // The right leaf has already crossed the threshold. Each side warms
    // its opposite representation without drawing the parent as well.
    let warm = select(&mut w, -60.)?;
    assert_eq!(warm.row_count, 4);
    assert_eq!(warm.prewarm.len(), 2);
    let mid = select(&mut w, -105.)?;
    assert_eq!(mid.row_count, 2);
    let far = select(&mut w, -220.)?;
    assert_eq!(far.row_count, 1);
    let p = &far.pages[0];
    assert_eq!(p.sources.len(), 2);
    let ray_cut = |frame: &StaticFrame| {
        frame
            .pages
            .iter()
            .flat_map(|p| frame.sources(p))
            .map(|source| (source.id, source.mesh, source.rows.len()))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let expected = ray_cut(&near);
    assert_eq!(expected.iter().map(|(_, _, n)| n).sum::<usize>(), 6);
    for frame in [&warm, &mid, &far] {
        assert_eq!(
            ray_cut(frame),
            expected,
            "raster cuts must share the same caster templates"
        );
    }
    assert!(p.cast_shadow && !p.far_shadow && p.radius > FAR_SHADOW_MIN_RADIUS_M);
    assert_eq!(p.policy.mode, GeometryMode::ClusterLod);
    let mesh = assets.get(AssetHandle::<MeshAsset>::new(p.mesh)).unwrap();
    assert!(mesh.flags.contains(MeshFlags::PROXY_HLOD | MeshFlags::DAG_ELIGIBLE));
    assert_eq!(mesh.indices.len(), 6 * cube.indices.len());
    assert_eq!(mesh.uvs[..cube.uvs.len()], cube.uvs);
    let expected = near.pages[0].rows[0].model_at(near.pages[0].origin - p.origin);
    let v = expected.transform_point3(Vec3::from_array(cube.positions[0]));
    assert!(v.abs_diff_eq(Vec3::from_array(mesh.positions[0]), 1e-5));
    assert!(
        mesh.normals
            .iter()
            .all(|&n| Vec3::from_array(n).is_normalized())
    );
    let again = select(&mut w, 0.)?;
    assert!(Arc::ptr_eq(&near.pages[0], &again.pages[0]));
    Ok(())
}

#[test]
fn mixed_policy_wind_and_interactive_rows_are_separated_before_publication() -> Result<()> {
    let assets = AssetRegistry::new();
    let mut cube = primitives::unit_cube();
    cube.flags = MeshFlags::DAG_ELIGIBLE;
    let mesh = assets.insert_named("source", cube.clone()).id;
    skin_foliage_mesh(&mut cube);
    let plant = assets.insert_named("plant", cube).id;
    let mut rows = vec![];
    for i in 0..3 {
        let mut draw = row(mesh, i as f64 + 1.);
        draw.tags |= T::CLUSTER_LOD;
        rows.push(draw.clone());
        draw.tags |= T::TRADITIONAL_MESH;
        rows.push(draw);
        let mut tree = row(plant, i as f64 + 5.);
        tree.tags |= T::WIND_ANIMATED;
        rows.push(tree);
    }
    let mut named = row(mesh, 4.);
    named.name = "switch".into();
    rows.push(named);
    let mut collider = row(mesh, 9.);
    collider.physics_proxy = AssetId::from_path("box_collider");
    collider.tags |= T::STATIC_COLLIDER | T::PHYSICS_CAPABLE;
    rows.push(collider);
    let mut w = World::new(config(), 8)?;
    let bp = ChunkBlueprint {
        shared_entities: rows,
        ..Default::default()
    };
    install_cells(&mut w, &assets, [bp])?;
    let frame = select(&mut w, 0.)?;
    // 4 families: ClusterLod, Traditional, Wind foliage, plus the static collider's Auto visual family.
    assert_eq!(frame.pages.len(), 4);
    // The unnamed static collider had its physics proxy extracted to FastGeoPage::colliders and its
    // static visual packed into StaticScene HLOD (10 visual rows, 1 FastGeo collider, only 1 ECS entity: "switch"!).
    assert_eq!(frame.row_count, 10);
    assert_eq!(w.last_streaming_stats.total_entities, 1);
    assert_eq!(w.last_streaming_stats.fast_geo_colliders, 1);
    for mode in [GeometryMode::Traditional, GeometryMode::ClusterLod] {
        assert!(
            frame
                .pages
                .iter()
                .any(|p| p.mesh == mesh && p.policy.mode == mode)
        );
    }
    let original = frame.pages.iter().find(|p| p.wind).unwrap();
    let far = select(&mut w, -220.)?;
    let tree = far.pages.iter().find(|p| p.wind).unwrap();
    assert!(Arc::ptr_eq(original, tree));
    assert_eq!(far.stats.aggregates, 2);
    for (i, r) in tree.rows.iter().enumerate() {
        let phase = foliage_wind_variant(DVec3::new(i as f64 + 5., 0., 1.));
        assert_eq!(r.wind_offset, (phase * FOLIAGE_BONE_COUNT) as u32);
    }
    Ok(())
}

#[test]
fn rebinding_a_source_rebuilds_bounds_and_material_eligibility_from_compact_originals() -> Result<()>
{
    let registry = AssetRegistry::new();
    let id = registry.insert_named("cube", primitives::unit_cube()).id;
    let mat = registry.insert_named("wall", MaterialAsset::default()).id;
    let mut w = World::new(config(), 2)?;
    let bp = ChunkBlueprint {
        shared_entities: (1..4)
            .map(|i| EntitySpawnDesc {
                material: mat,
                ..row(id, i as f64)
            })
            .collect(),
        ..Default::default()
    };
    install_cells(&mut w, &registry, [bp])?;
    let near = select(&mut w, 0.)?;
    assert!(select(&mut w, -200.)?.pages[0].is_aggregate());
    registry.insert_named("other", primitives::unit_cube());
    refresh(&mut w, &registry)?;
    assert!(Arc::ptr_eq(&near.pages[0], &select(&mut w, 0.)?.pages[0]));
    let mut large = primitives::unit_cube();
    for p in &mut large.positions {
        *p = p.map(|v| v * 10.);
    }
    large.compute_bounds();
    registry.insert_with_id(id, large);
    registry.insert_with_id(
        mat,
        MaterialAsset {
            alpha_cutoff: 0.4,
            ..Default::default()
        },
    );
    refresh(&mut w, &registry)?;
    let updated = select(&mut w, -200.)?;
    assert_eq!(updated.row_count, 3);
    assert!(!updated.pages[0].is_aggregate() && updated.pages[0].far_shadow);
    assert!(!near.pages[0].far_shadow);
    registry.insert_with_id(id, primitives::unit_cube());
    refresh(&mut w, &registry)?;
    assert!(!select(&mut w, 0.)?.pages[0].far_shadow);
    Ok(())
}
