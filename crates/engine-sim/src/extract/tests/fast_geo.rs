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
    let s1 = cache.extract(&world, &assets, test_input(1)).finish()?;
    assert_eq!(s1.scene.instance_count(), 32);
    let batch = s1.scene.instance_batches().next().unwrap();
    assert!(
        batch.history.is_none(),
        "shared pages must have no motion rows"
    );
    let ptr1 = batch.geometry.as_ptr();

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

#[test]
fn fast_geo_refreshes_only_dependencies_including_late_parts_and_overflow() -> anyhow::Result<()> {
    use engine_core::AssetHandle;
    use engine_world::{FastGeoInstance, FastGeoPage, FastGeoTransformMode};
    use glam::IVec3;

    let assets = AssetRegistry::with_journal_capacity(4);
    let mut world = World::new(Default::default(), 1)?;
    let cube = assets.insert_named("fixed", primitives::unit_cube());
    let mut fixed = FastGeoPage::new(IVec3::ZERO, 0);
    fixed.instances.push(FastGeoInstance {
        mesh: cube.id,
        ..Default::default()
    });
    fixed.compact_clusters(128., FastGeoTransformMode::Auto);
    world.mount_fast_geo_page(Arc::new(fixed));
    let mut overlay = FastGeoPage::new(IVec3::X, 1);
    let assembly = AssetId::from_path("assembly");
    overlay.instances.push(FastGeoInstance {
        assembly,
        ..Default::default()
    });
    world.mount_fast_geo_page(Arc::new(overlay));
    let mut cache = ExtractionCache::default();
    let first = cache.extract(&world, &assets, test_input(1));
    assert_eq!(first.scene.instance_count(), 1);
    let fixed = &first.scene.static_frame.fast_geo_pages[0];
    assets.insert_named("unrelated", primitives::unit_cube());
    let next = cache.extract(&world, &assets, test_input(2));
    assert!(Arc::ptr_eq(
        fixed,
        &next.scene.static_frame.fast_geo_pages[0]
    ));
    let part = AssetId::from_path("late_part");
    let make = |id| NaniteAssemblyAsset {
        name: "assembly".into(),
        parts: vec![NaniteAssemblyPart {
            name: "part".into(),
            mesh: AssetHandle::new(id),
            material: AssetHandle::new(AssetId::INVALID),
        }],
        placements: vec![AssemblyPartPlacement {
            part_index: 0,
            local_transform: Mat4::IDENTITY,
            bone_index: u32::MAX,
            tint: [1.; 4],
        }],
        bounds_radius: 1.,
    };
    assets.insert_with_id(assembly, make(part));
    let late = cache.extract(&world, &assets, test_input(3));
    assert_eq!(late.scene.instance_count(), 2);
    let mut mesh = primitives::unit_cube();
    mesh.bounds_radius = 10.;
    assets.insert_with_id(part, mesh);
    let refreshed = cache.extract(&world, &assets, test_input(4));
    let batch = refreshed.scene.instance_batches().next().unwrap();
    assert!(batch.bounds[0].radius >= 10.);
    assert!(Arc::ptr_eq(
        fixed,
        &refreshed.scene.static_frame.fast_geo_pages[0]
    ));
    assets.insert_with_id(assembly, make(cube.id));
    let replaced = cache.extract(&world, &assets, test_input(5));
    let before = replaced.scene.instance_batches().next().unwrap();
    assert!(before.bounds[0].radius < 10.);
    assets.insert_with_id(part, primitives::unit_cube());
    let stable = cache.extract(&world, &assets, test_input(6));
    assert_eq!(
        before.geometry.as_ptr(),
        stable
            .scene
            .instance_batches()
            .next()
            .unwrap()
            .geometry
            .as_ptr()
    );
    for _ in 0..5 {
        assets.insert_with_id(cube.id, primitives::unit_cube());
    }
    let rebuilt = cache.extract(&world, &assets, test_input(7));
    assert!(!Arc::ptr_eq(
        fixed,
        &rebuilt.scene.static_frame.fast_geo_pages[0]
    ));
    assert_eq!(rebuilt.scene.instance_count(), 2);
    world.unmount_fast_geo_page(IVec3::X, 1);
    for _ in 0..5 {
        world.advance_message_epoch();
    }
    let trimmed = cache.extract(&world, &assets, test_input(8));
    assert_eq!(trimmed.scene.instance_count(), 1);

    // A ray companion can arrive after the page. Preserve the old snapshot
    // and the single raster row, including when the ray mesh is republished.
    let original = &trimmed.scene.static_frame.fast_geo_pages[0];
    let foliage = engine_assets::FoliageGeometry {
        ray_mesh: part,
        ray_material: AssetId(77),
        canopy_height_m: 19,
    };
    assets.insert_with_id(cube.id, foliage);
    let bound = cache.extract(&world, &assets, test_input(9));
    let page = &bound.scene.static_frame.fast_geo_pages[0];
    assert_eq!(
        (page.id, page.mesh, page.rows.len()),
        (original.id, cube.id, 1)
    );
    assert_eq!(original.ray_mesh(), cube.id);
    assert_eq!(page.ray_mesh(), part);
    assert_eq!(page.ray_material(), foliage.ray_material);
    assets.insert_with_id(part, primitives::unit_cube());
    let updated = cache.extract(&world, &assets, test_input(10));
    let refreshed = &updated.scene.static_frame.fast_geo_pages[0];
    assert!(!Arc::ptr_eq(page, refreshed));
    assert_eq!(refreshed.foliage, Some(foliage));
    Ok(())
}

#[test]
fn fragmented_fast_geo_columns_reuse_holes_without_rewriting_a_submitted_frame()
-> anyhow::Result<()> {
    use engine_world::{FastGeoInstance, FastGeoPage};
    use glam::IVec3;

    let assets = AssetRegistry::new();
    let cube = assets.insert_named("flat", primitives::unit_cube());
    let mut world = World::new(Default::default(), 1)?;
    let mut cache = ExtractionCache::default();
    let mount = |world: &mut World, x, len| {
        let mut page = FastGeoPage::new(IVec3::X * x, 0);
        page.instances.extend((0..len).map(|i| FastGeoInstance {
            world_position: DVec3::new(128. * f64::from(x), 0., f64::from(i)),
            mesh: cube.id,
            ..Default::default()
        }));
        world.mount_fast_geo_page(Arc::new(page));
    };
    for x in 0..32 {
        mount(&mut world, x, 32);
    }
    let old = cache.extract(&world, &assets, test_input(1)).finish()?;
    let ids = |snapshot: &engine_render_api::RenderSnapshot| {
        snapshot
            .scene
            .instance_batches()
            .flat_map(|v| v.entities.iter().copied())
            .collect::<HashSet<_>>()
    };
    let before = ids(&old);
    assert_eq!(before.len(), 1024);
    for x in (0..32).step_by(2) {
        world.unmount_fast_geo_page(IVec3::X * x, 0);
    }
    let retained = ids(&cache.extract(&world, &assets, test_input(2)).finish()?);
    let holes = cache.fast_geo_slot_stats();
    assert_eq!((holes.free, holes.largest_hole, holes.end), (512, 32, 1024));
    mount(&mut world, 40, 64);
    let remounted = cache.extract(&world, &assets, test_input(3)).finish()?;
    let live = ids(&remounted);
    let packed = cache.fast_geo_slot_stats();
    assert_eq!((packed.live, packed.free, packed.peak), (576, 448, 1024));
    assert_eq!(
        live.iter().map(|id| id.index).collect::<HashSet<_>>().len(),
        576
    );
    assert!(retained.is_subset(&live));
    assert!(
        live.difference(&retained)
            .all(|id| id.index < 1024 && !before.contains(id))
    );
    assert_eq!(ids(&old), before);
    for x in (1..32).step_by(2).chain([40]) {
        world.unmount_fast_geo_page(IVec3::X * x, 0);
    }
    let empty = cache.extract(&world, &assets, test_input(4));
    let retired = cache.fast_geo_slot_stats();
    assert_eq!((retired.live, retired.free, retired.end), (0, 0, 0));
    assert_eq!(empty.scene.instance_count(), 0);
    assert!(cache.fast_geo_dependents.is_empty());
    assert_eq!(ids(&remounted), live);
    Ok(())
}
