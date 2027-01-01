use super::*;

#[test]
fn snapshot_seal_rejects_malformed_projection_before_submission() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("transient", primitives::unit_cube());
    let mut world = World::new(Default::default(), 1)?;
    world.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        tags: EntityTags::VISIBLE | EntityTags::MOVABLE,
        ..Default::default()
    })?;
    let mut cache = ExtractionCache::default();
    let mut build = || cache.extract(&world, &assets, test_input(7));
    let frame = build().finish()?;
    assert_eq!(frame.scene.transient.len(), 1);
    let mut reject = |damage: fn(&mut RenderSnapshotBuilder), diagnostic: &str| {
        let mut shot = build();
        damage(&mut shot);
        let Err(error) = shot.finish() else {
            panic!("accepted {diagnostic}");
        };
        let text = format!("{error:#}");
        assert!(
            text.contains("frame 7") && text.contains(diagnostic),
            "{text}"
        );
    };
    reject(|s| s.camera.fov_y_rad = f32::NAN, "invalid camera");
    reject(|s| s.camera.exposure_ev = f32::INFINITY, "invalid camera");
    reject(|s| s.camera.sun_toward_sky.x = f32::NAN, "invalid camera");
    reject(|s| s.camera.width = 0, "invalid camera");
    reject(|s| s.scene.transient.bounds.clear(), "column lengths");
    reject(
        |s| s.scene.batches.push(RenderBatch::Transient(0..1)),
        "transient batch",
    );
    reject(|s| s.scene.batches.clear(), "uncovered transient");
    reject(|s| s.scene.transient.skins[0].count = 2, "skin range");
    reject(
        |s| s.scene.static_frame.row_count = usize::MAX,
        "static row count",
    );
    reject(
        |s| s.scene.light_entities.push(EntityId::new(3, 1)),
        "light columns",
    );
    reject(|s| s.scene.primary_shadow_light_idx = 0, "primary shadow");

    // A reused immutable page must still fit the new frame's previous palette.
    let mut valid = build();
    let mut page = std::mem::take(&mut valid.scene.transient);
    page.history.clear();
    page.skins[0] = engine_render_api::RenderSkin {
        offset: 0,
        previous: 1,
        count: 1,
    };
    valid.scene.batches[0] = RenderBatch::Shared(SharedRenderPage::new(page));
    valid.scene.skin_matrices = vec![Mat4::IDENTITY; 2];
    let mut short = build();
    short.scene.transient = Default::default();
    short.scene.batches.clone_from(&valid.scene.batches);
    short.scene.skin_matrices.push(Mat4::IDENTITY);
    assert!(short.finish().is_err());
    let frame = valid.finish()?;
    let lease = match frame.scene.batch_refs().next().unwrap() {
        engine_render_api::RenderBatchRef::Shared(page) => Arc::downgrade(page),
        _ => unreachable!(),
    };
    let retired = frame.into_buffers();
    assert!(retired.batches.is_empty() && lease.upgrade().is_none());
    assert!(retired.capacity_bytes() >= 2 * size_of::<Mat4>());
    Ok(())
}

#[test]
fn static_pages_outlive_unload_and_track_overrides_per_world() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("page", primitives::unit_cube());
    let scene = |x: f64| -> anyhow::Result<World> {
        let mut w = World::new(Default::default(), 1)?;
        w.register_chunk_blueprint(engine_world::ChunkBlueprint {
            detail_entities: vec![EntitySpawnDesc {
                mesh: mesh.id,
                world_position: DVec3::X * x,
                ..Default::default()
            }],
            ..Default::default()
        });
        w.update_streaming(DVec3::ZERO)?;
        Ok(w)
    };
    let mut w = scene(1.)?;
    let mut cache = ExtractionCache::default();
    let frame = |w: &World, c: &mut ExtractionCache| c.extract(w, &assets, test_input(1)).scene;
    let first = frame(&w, &mut cache);
    let id = first.instances().next().unwrap().entity();
    let ptr = |s: &RenderScene| s.instance_batches().next().unwrap().entities.as_ptr();
    let next = frame(&w, &mut cache);
    assert_eq!(ptr(&first), ptr(&next));
    assert_eq!(cache.render_world.stats().shared, 1);
    let tint = [0.1, 0.2, 0.3, 1.];
    w.insert_component(id, engine_world::TintComponent(tint));
    let changed = frame(&w, &mut cache);
    assert_ne!(ptr(&changed), ptr(&first));
    assert!(changed.instances().next().unwrap().motion_valid());
    let stable = frame(&w, &mut cache);
    assert_eq!(ptr(&stable), ptr(&frame(&w, &mut cache)));
    assert_eq!(stable.instances().next().unwrap().surface().tint, tint);
    w.component_mut::<engine_world::TintComponent>(id)
        .unwrap()
        .0 = [0.; 4];
    let updated = frame(&w, &mut cache);
    assert!(updated.instances().next().unwrap().motion_valid());
    assert_eq!(cache.render_world.stats().updated, 1);
    w.remove_component::<engine_world::TintComponent>(id);
    assert_eq!(
        frame(&w, &mut cache)
            .instances()
            .next()
            .unwrap()
            .surface()
            .tint,
        first.instances().next().unwrap().surface().tint
    );
    let retained = frame(&w, &mut cache);
    let mut w2 = scene(2.)?;
    let replaced = frame(&w2, &mut cache);
    assert_eq!(
        replaced.instances().next().unwrap().transform().position.x,
        2.
    );
    assert_eq!(
        retained.instances().next().unwrap().transform().position.x,
        1.
    );
    // The first frame of another world cannot inherit history even if
    // its entity generation matches. Only the subsequent stable page is shared.
    assert!(!replaced.instances().next().unwrap().motion_valid());
    let steady = frame(&w2, &mut cache);
    assert!(steady.instances().next().unwrap().motion_valid());
    assert_eq!(ptr(&steady), ptr(&frame(&w2, &mut cache)));
    assert_eq!(cache.render_world.page_count(), 1);
    w2.update_streaming(DVec3::splat(5000.))?;
    assert_eq!(frame(&w2, &mut cache).instance_count(), 0);
    assert_eq!(cache.render_world.page_count(), 0);
    assert_eq!(cache.render_world.stats().retired, 1);
    assert_eq!(
        replaced.instances().next().unwrap().transform().position.x,
        2.
    );
    Ok(())
}

#[test]
fn cached_blocks_rebase_and_invalidate_on_transform_asset_and_slot_reuse() {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("cached", primitives::unit_cube());
    let mut w = World::new(StreamingConfig::default(), 1).unwrap();
    w.register_chunk_blueprint(engine_world::ChunkBlueprint {
        coord: glam::IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc {
            mesh: mesh.id,
            world_position: DVec3::X * 12.,
            ..Default::default()
        }],
        ..Default::default()
    });
    w.update_streaming(DVec3::ZERO).unwrap();
    let cam = test_camera();
    let extract = |w: &World, cache: &mut ExtractionCache, x: f64| {
        let mut eye = cam.clone();
        eye.world_pos.x = x;
        let frame = cache.extract(
            w,
            &assets,
            SnapshotInput {
                skin_matrices: vec![Mat4::IDENTITY],
                ..test_input_at(test_time(1), eye)
            },
        );
        assert_eq!(frame.scene.instance_count(), 1);
        let first = frame.scene.instances().next().unwrap();
        assert_eq!(
            first.model_at(DVec3::X * x),
            first.previous_model_at(DVec3::X * x)
        );
        let result = (first.entity(), *first.transform(), *first.bounds());
        let ptr = frame.scene.skin_matrices.as_ptr();
        let (source, skin) = cache.resume_frame(frame.finish().unwrap().into_buffers());
        assert_eq!(source, Some(1));
        assert_eq!(skin, [Mat4::IDENTITY]);
        assert_eq!(ptr, skin.as_ptr());
        result
    };
    let mut cache = ExtractionCache::default();
    let first = extract(&w, &mut cache, 0.);
    assert_eq!(cache.reused_items, 0);
    let next = extract(&w, &mut cache, 1000.);
    assert_eq!(cache.reused_items, 1);
    assert_eq!(next.1.model_at(DVec3::X * 1000.).w_axis.x, -988.);
    assert_eq!(
        next.2.center_at(DVec3::X * 1000.).x,
        first.2.center_at(DVec3::ZERO).x - 1000.
    );
    w.set_world_transform(first.0, DVec3::X * 15., Quat::IDENTITY, None);
    assert_eq!(
        extract(&w, &mut cache, 10.)
            .1
            .model_at(DVec3::X * 10.)
            .w_axis
            .x,
        5.
    );
    assert_eq!(cache.reused_items, 0);
    assets.insert_named("unrelated", primitives::unit_cube());
    let _ = extract(&w, &mut cache, 0.);
    assert_eq!(cache.reused_items, 1);
    let mut changed = primitives::unit_cube();
    changed.bounds_radius = 35.;
    assets.insert_with_id(mesh.id, changed);
    assert_eq!(extract(&w, &mut cache, 0.).2.radius, 35.);
    w.update_streaming(DVec3::splat(5000.)).unwrap();
    w.update_streaming(DVec3::ZERO).unwrap();
    let fresh = extract(&w, &mut cache, 0.);
    assert_ne!(first.0, fresh.0);
    assert_eq!(fresh.1.position.x, 12.);
}

#[test]
fn typed_skin_and_surface_columns_are_independent_of_parent_and_history() -> anyhow::Result<()> {
    use engine_world::{
        ClusterGeometryComponent, GeometryMode, MaterialComponent, MaterialInstanceComponent,
        MeshComponent, SkinComponent, TextureOverrideComponent,
    };
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("box", primitives::unit_cube());
    let base = assets.insert_named("stone", MaterialAsset::default());
    let mut w = World::new(Default::default(), 1)?;
    let root = w.spawn(Default::default())?;
    let part = w.spawn(Default::default())?;
    let other = w.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        ..Default::default()
    })?;
    w.attach(other, root);
    w.insert_bundle(
        part,
        (
            MeshComponent(mesh.id),
            MaterialComponent(base.id),
            MaterialInstanceComponent(AssetId(2)),
            TextureOverrideComponent(AssetId(3)),
            SkinComponent { pose_source: root },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                allow_voxel_fallback: false,
            },
        ),
    );
    let capture = |world: &World| {
        ExtractionCache::default().extract(
            world,
            &assets,
            SnapshotInput {
                entity_skin_slices: &SkinSlices::from([(root, (2, 2))]),
                entity_prev_skin_slices: &SkinSlices::from([(root, (0, 2))]),
                skin_matrices: vec![Mat4::IDENTITY; 4],
                ..test_input(1)
            },
        )
    };
    let a = capture(&w);
    let b = a.scene.instance_batches().next().unwrap();
    assert_eq!(b.entities, [part, other]);
    assert_eq!(b.geometry[0].policy.mode, GeometryMode::Traditional);
    assert_eq!(
        b.surfaces[0].material,
        engine_assets::MaterialKey {
            base: base.id,
            parameters: AssetId(2),
            textures: AssetId(3)
        }
    );
    assert_eq!(
        (b.skins[0].offset, b.skins[0].previous, b.skins[0].count),
        (2, 0, 2)
    );
    assert_eq!(b.skins[1].count, 0);
    w.despawn(root);
    let recycled = w.spawn(Default::default())?;
    assert_eq!(root.index, recycled.index);
    let stale = capture(&w);
    assert_eq!(
        stale
            .scene
            .instances()
            .find(|v| v.entity() == part)
            .unwrap()
            .skin()
            .count,
        0
    );
    assert_eq!(b.skins[0].count, 2);
    Ok(())
}

#[test]
fn static_mesh_and_cluster_handles_share_their_page_through_physics_activation()
-> anyhow::Result<()> {
    use engine_world::{ChunkBlueprint, ClusterGeometryComponent, GeometryMode};
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("static", primitives::unit_cube());
    let mut w = World::new(Default::default(), 1)?;
    let desc = EntitySpawnDesc {
        tags: EntityTags::VISIBLE
            | EntityTags::CAST_SHADOW
            | EntityTags::STATIC_COLLIDER
            | EntityTags::PHYSICS_CAPABLE,
        physics_proxy: AssetId(84),
        mesh: mesh.id,
        ..Default::default()
    };
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![
            desc.clone(),
            EntitySpawnDesc {
                tags: desc.tags | EntityTags::CLUSTER_LOD,
                world_position: DVec3::X,
                ..desc
            },
        ],
        ..Default::default()
    });
    let mut cache = ExtractionCache::default();
    w.update_streaming(DVec3::ZERO)?;
    let first = w
        .query::<engine_world::MeshComponent>()
        .map(|(id, _)| id)
        .find(|id| w.world_position(*id) == Some(DVec3::ZERO))
        .unwrap();
    w.insert_component(
        first,
        ClusterGeometryComponent {
            mode: GeometryMode::Traditional,
            ..Default::default()
        },
    );
    let mut old = None;
    for (f, phys_on) in [false, true, false, true, false].into_iter().enumerate() {
        w.set_entity_domain_active(first, engine_world::SimulationDomain::Physics, phys_on);
        w.update_streaming(DVec3::ZERO)?;
        let frame = cache.extract(&w, &assets, test_input(f as u64 + 1));
        let scene = frame.scene;
        assert_eq!(scene.instance_count(), 2);
        for item in scene.instances() {
            assert!(item.geometry().cast_shadow && !item.dynamic());
            assert_eq!(item.geometry().mesh.id, mesh.id);
            assert_eq!(
                item.geometry().policy.mode,
                if item.entity() == first {
                    GeometryMode::Traditional
                } else {
                    GeometryMode::ClusterLod
                }
            );
        }
        if f >= 2 {
            assert_eq!(cache.render_world.stats().shared, 1);
            let page = |s: &RenderScene| s.instance_batches().next().unwrap().geometry.as_ptr();
            assert_eq!(page(old.as_ref().unwrap()), page(&scene));
        }
        old = Some(scene);
    }
    Ok(())
}
