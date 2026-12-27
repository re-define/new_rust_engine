use super::*;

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
    let frame = |w: &World, c: &mut ExtractionCache| {
        c.extract(
            w,
            &assets,
            SnapshotInput {
                time: test_time(1),
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![],
                selected_entity: None,
                extensions: Default::default(),
            },
        )
        .scene
    };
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
                time: test_time(1),
                camera: eye,
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![Mat4::IDENTITY],
                selected_entity: None,
                extensions: Default::default(),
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
        let (source, skin) = cache.resume_frame(frame.into_buffers());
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
                time: test_time(1),
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::from([(root, (2, 2))]),
                entity_prev_skin_slices: &SkinSlices::from([(root, (0, 2))]),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![Mat4::IDENTITY; 4],
                selected_entity: None,
                extensions: Default::default(),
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
fn gpu_native_zero_flattening_assembly_extracts_single_item_with_skin_and_tight_bounds() {
    let assets = AssetRegistry::new();
    let mut trunk = primitives::unit_cube();
    skin_foliage_mesh(&mut trunk);
    let mut bough = primitives::unit_cube();
    skin_foliage_mesh(&mut bough);
    let trunk_h = assets.insert_named("test_trunk", trunk);
    let bough_h = assets.insert_named("test_bough", bough);
    let mat_h = assets.insert_named("test_mat", MaterialAsset::default());

    let asm_h = assets.insert_named(
        "test_conifer_assembly",
        NaniteAssemblyAsset {
            name: "test_conifer_assembly".into(),
            parts: vec![
                NaniteAssemblyPart {
                    name: "trunk".into(),
                    mesh: trunk_h,
                    material: mat_h,
                },
                NaniteAssemblyPart {
                    name: "bough".into(),
                    mesh: bough_h,
                    material: mat_h,
                },
            ],
            placements: vec![
                AssemblyPartPlacement {
                    part_index: 0,
                    local_transform: Mat4::IDENTITY,
                    bone_index: 0,
                    tint: [1.0; 4],
                },
                AssemblyPartPlacement {
                    part_index: 1,
                    local_transform: Mat4::from_translation(Vec3::new(1.5, 3.0, 0.0)),
                    bone_index: 2,
                    tint: [0.9, 1.0, 0.9, 1.0],
                },
                AssemblyPartPlacement {
                    part_index: 1,
                    local_transform: Mat4::from_translation(Vec3::new(-1.5, 3.5, 0.0)),
                    bone_index: 3,
                    tint: [0.95, 1.0, 0.95, 1.0],
                },
            ],
            bounds_radius: 4.5,
        },
    );

    let mut world = World::new(StreamingConfig::default(), 4).expect("create world");
    let e0 = world
        .spawn(EntitySpawnDesc {
            name: "ZeroFlattenTree0".into(),
            world_position: DVec3::new(10.0, 0.0, 20.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::splat(1.2),
            bounds_radius: 4.5,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::WIND_ANIMATED
                | EntityTags::CLUSTER_LOD
                | EntityTags::PERSISTENT,
            assembly: asm_h.id,
            ..Default::default()
        })
        .expect("spawn assembly 0");
    let e1 = world
        .spawn(EntitySpawnDesc {
            name: "ZeroFlattenTree1".into(),
            world_position: DVec3::new(25.0, 0.0, 40.0),
            rotation: Quat::from_rotation_y(1.0),
            scale: Vec3::ONE,
            bounds_radius: 4.5,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::WIND_ANIMATED
                | EntityTags::CLUSTER_LOD
                | EntityTags::PERSISTENT,
            assembly: asm_h.id,
            ..Default::default()
        })
        .expect("spawn assembly 1");

    // Zero flattened child entities, zero CPU bone_attachments!
    assert!(
        world
            .query::<engine_world::BoneSocketAttachment>()
            .next()
            .is_none()
    );
    assert_eq!(world.query::<engine_world::AssemblyComponent>().count(), 2);

    let cam = test_camera();
    let mut history = ExtractionCache::default();
    let snap = history.extract(
        &world,
        &assets,
        SnapshotInput {
            time: test_time(1),
            camera: cam,
            prev_view_proj: Mat4::IDENTITY,
            entity_skin_slices: &SkinSlices::default(),
            entity_prev_skin_slices: &SkinSlices::default(),
            foliage_skin_base: Some(0),
            prev_foliage_skin_base: Some((FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT) as u32),
            skin_matrices: vec![Mat4::IDENTITY; FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT * 2],
            selected_entity: None,
                extensions: Default::default(),
        },
    );
    assert_eq!(
        snap.scene.instance_count(),
        2,
        "2 assembly entities must emit 2 items (zero flattening!)"
    );
    for item in snap.scene.instances() {
        assert_eq!(item.geometry().assembly, asm_h.id);
        assert_ne!(item.skin().offset, u32::MAX);
        assert_eq!(item.skin().count as usize, FOLIAGE_BONE_COUNT);
        assert_eq!(
            (item.skin().previous - item.skin().offset) as usize,
            FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT
        );
        assert!(item.motion_valid());
        assert!(item.bounds().radius >= 4.5);
    }

    // Rigid placements inherit their parent palette even without vertex weights.
    assets.insert_with_id(trunk_h.id, primitives::unit_cube());
    assets.insert_with_id(bough_h.id, primitives::unit_cube());
    let count = FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT;
    let rigid = history.extract(
        &world,
        &assets,
        SnapshotInput {
            time: test_time(2),
            camera: test_camera(),
            prev_view_proj: Mat4::IDENTITY,
            entity_skin_slices: &SkinSlices::default(),
            entity_prev_skin_slices: &SkinSlices::default(),
            foliage_skin_base: Some(0),
            prev_foliage_skin_base: Some(count as u32),
            skin_matrices: vec![Mat4::IDENTITY; count * 2],
            selected_entity: None,
                extensions: Default::default(),
        },
    );
    assert_eq!(rigid.scene.instance_count(), 2);
    for item in rigid.scene.instances() {
        assert_eq!(item.skin().count as usize, FOLIAGE_BONE_COUNT);
        assert_eq!(item.skin().previous, item.skin().offset + count as u32);
    }

    world.despawn(e0);
    world.despawn(e1);
    assert!(
        world
            .query::<engine_world::AssemblyComponent>()
            .next()
            .is_none()
    );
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
        let frame = cache.extract(
            &w,
            &assets,
            SnapshotInput {
                time: test_time(f as u64 + 1),
                camera: test_camera(),
                prev_view_proj: Mat4::IDENTITY,
                entity_skin_slices: &SkinSlices::default(),
                entity_prev_skin_slices: &SkinSlices::default(),
                foliage_skin_base: None,
                prev_foliage_skin_base: None,
                skin_matrices: vec![],
                selected_entity: None,
                extensions: Default::default(),
            },
        );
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


#[test]
fn fast_geo_zero_entity_extraction_reuses_shared_batch_and_unmounts_cleanly() -> anyhow::Result<()>
{
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("fg_rock", engine_assets::primitives::unit_cube());
    let mut world = World::new(Default::default(), 1)?;

    let mut page = engine_world::FastGeoPage::new(glam::IVec3::ZERO, 0);
    for i in 0..32u32 {
        page.instances.push(engine_world::FastGeoInstance {
            world_position: DVec3::new(i as f64 * 2.0, 0.0, 0.0),
            mesh: mesh.id,
            ..Default::default()
        });
    }
    world.mount_fast_geo_page(std::sync::Arc::new(page));
    assert_eq!(world.arena().used_blocks_count(), 0);

    let mut cache = ExtractionCache::default();
    let empty_skins = SkinSlices::default();
    let make_input = |frame: u64| SnapshotInput {
        time: test_time(frame),
        camera: test_camera(),
        prev_view_proj: Mat4::IDENTITY,
        entity_skin_slices: &empty_skins,
        entity_prev_skin_slices: &empty_skins,
        foliage_skin_base: None,
        prev_foliage_skin_base: None,
        skin_matrices: vec![],
        selected_entity: None,
                extensions: Default::default(),
    };

    let s1 = cache.extract(&world, &assets, make_input(1));
    assert_eq!(s1.scene.instance_count(), 32);
    let ptr1 = s1
        .scene
        .instance_batches()
        .next()
        .unwrap()
        .geometry
        .as_ptr();

    // Steady frame 2 reuses the exact same Arc<RenderColumns> batch in O(1)!
    let s2 = cache.extract(&world, &assets, make_input(2));
    assert_eq!(s2.scene.instance_count(), 32);
    assert_eq!(cache.reused_items, 32);
    let ptr2 = s2
        .scene
        .instance_batches()
        .next()
        .unwrap()
        .geometry
        .as_ptr();
    assert_eq!(ptr1, ptr2);

    // Unmounting clears the FastGeo batch cleanly.
    assert!(world.unmount_fast_geo_page(glam::IVec3::ZERO, 0));
    let s3 = cache.extract(&world, &assets, make_input(3));
    assert_eq!(s3.scene.instance_count(), 0);

    // Compacted `FastGeoStaticCluster` pages route directly into `StaticFrame::fast_geo_pages`
    // (persistent GPU `Blocks` + multi-threaded `RayScene` static emitter) and reuse `Arc<StaticPage>` in O(1).
    let mut cpage = engine_world::FastGeoPage::new(glam::IVec3::ZERO, 0);
    for i in 0..24u32 {
        cpage.instances.push(engine_world::FastGeoInstance {
            world_position: DVec3::new(i as f64 * 3.0, 0.0, 2.0),
            mesh: mesh.id,
            ..Default::default()
        });
    }
    cpage.compact_clusters(128.0, engine_world::FastGeoTransformMode::Auto);
    assert!(cpage.instances.is_empty() && cpage.clusters.len() == 1);
    world.mount_fast_geo_page(std::sync::Arc::new(cpage));

    let c1 = cache.extract(&world, &assets, make_input(4));
    assert_eq!(c1.scene.entity_instance_count(), 0);
    assert_eq!(c1.scene.static_frame.fast_geo_pages.len(), 1);
    assert!(c1.scene.static_frame.fast_geo_pages[0].is_fast_geo());
    assert_eq!(c1.scene.instance_count(), 24);
    let sp1 = std::sync::Arc::as_ptr(&c1.scene.static_frame.fast_geo_pages[0]);

    let c2 = cache.extract(&world, &assets, make_input(5));
    assert_eq!(cache.reused_items, 24);
    let sp2 = std::sync::Arc::as_ptr(&c2.scene.static_frame.fast_geo_pages[0]);
    assert_eq!(sp1, sp2);

    assert!(world.unmount_fast_geo_page(glam::IVec3::ZERO, 0));
    let c3 = cache.extract(&world, &assets, make_input(6));
    assert!(c3.scene.static_frame.fast_geo_pages.is_empty());
    assert_eq!(c3.scene.instance_count(), 0);
    Ok(())
}

