use super::*;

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

    let count = FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT;
    let foliage_input = |frame_id: u64| SnapshotInput {
        foliage_skin_base: Some(0),
        prev_foliage_skin_base: Some(count as u32),
        skin_matrices: vec![Mat4::IDENTITY; count * 2],
        ..test_input(frame_id)
    };
    let mut history = ExtractionCache::default();
    let snap = history.extract(&world, &assets, foliage_input(1));
    assert_eq!(
        snap.scene.instance_count(),
        2,
        "2 assembly entities must emit 2 items (zero flattening!)"
    );
    for item in snap.scene.instances() {
        assert_eq!(item.geometry().assembly, asm_h.id);
        assert_ne!(item.skin().offset, u32::MAX);
        assert_eq!(item.skin().count as usize, FOLIAGE_BONE_COUNT);
        assert_eq!((item.skin().previous - item.skin().offset) as usize, count);
        assert!(item.motion_valid());
        assert!(item.bounds().radius >= 4.5);
    }

    // Rigid placements inherit their parent palette even without vertex weights.
    assets.insert_with_id(trunk_h.id, primitives::unit_cube());
    assets.insert_with_id(bough_h.id, primitives::unit_cube());
    let rigid = history.extract(&world, &assets, foliage_input(2));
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
    let s1 = cache.extract(&world, &assets, test_input(1));
    assert_eq!(s1.scene.instance_count(), 32);
    let ptr1 = s1
        .scene
        .instance_batches()
        .next()
        .unwrap()
        .geometry
        .as_ptr();

    // Steady frame 2 reuses the exact same Arc<RenderColumns> batch in O(1)!
    let s2 = cache.extract(&world, &assets, test_input(2));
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
    let s3 = cache.extract(&world, &assets, test_input(3));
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

    let c1 = cache.extract(&world, &assets, test_input(4));
    assert_eq!(c1.scene.entity_instance_count(), 0);
    assert_eq!(c1.scene.static_frame.fast_geo_pages.len(), 1);
    assert!(c1.scene.static_frame.fast_geo_pages[0].is_fast_geo());
    assert_eq!(c1.scene.instance_count(), 24);
    let sp1 = std::sync::Arc::as_ptr(&c1.scene.static_frame.fast_geo_pages[0]);

    let c2 = cache.extract(&world, &assets, test_input(5));
    assert_eq!(cache.reused_items, 24);
    let sp2 = std::sync::Arc::as_ptr(&c2.scene.static_frame.fast_geo_pages[0]);
    assert_eq!(sp1, sp2);

    assert!(world.unmount_fast_geo_page(glam::IVec3::ZERO, 0));
    let c3 = cache.extract(&world, &assets, test_input(6));
    assert!(c3.scene.static_frame.fast_geo_pages.is_empty());
    assert_eq!(c3.scene.instance_count(), 0);
    Ok(())
}
