use super::*;
use crate::{ChunkBlueprint, EntitySpawnDesc, StreamSources, World};
use std::sync::Arc;

#[test]
fn fast_geo_streams_without_entities_or_arena_blocks_and_toggles_loaded_activated() -> Result<()> {
    let mut world = World::new(Default::default(), 1)?;
    let mut page = FastGeoPage::new(IVec3::ZERO, 0);
    for i in 0..128u32 {
        page.instances.push(FastGeoInstance {
            world_position: DVec3::new(i as f64, 0.0, 0.0),
            mesh: AssetId(10),
            material: AssetId(20),
            ..Default::default()
        });
        page.colliders.push(FastGeoCollider::new(
            IVec3::ZERO,
            0,
            i,
            DVec3::new(i as f64, 0.0, 0.0),
            Quat::IDENTITY,
            Vec3::ONE,
            FastGeoShape::Sphere { radius: 1.0 },
        ));
    }
    page.compact_clusters(128.0, FastGeoTransformMode::Auto);
    assert_eq!(page.clusters.len(), 1);
    assert!(page.clusters[0].is_compressed());
    assert!(page.instances.is_empty());

    world.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::ZERO,
        fast_geo: Some(Arc::new(page)),
        ..Default::default()
    });

    let mut fg_cursor = crate::MessageCursor::<FastGeoDelta>::new();

    // Cold enter into Loaded (preload ring): FastGeo stays staged in memory, NOT mounted yet!
    let preload = StreamSources::camera(DVec3::X * 440.0);
    let stats_loaded = world.stream_sync(preload)?;
    assert_eq!(stats_loaded.total_entities, 0);
    assert_eq!(stats_loaded.loaded_chunks, 1);
    assert_eq!(stats_loaded.activated_chunks, 0);
    assert_eq!(world.arena().used_blocks_count(), 0);
    assert_eq!(stats_loaded.fast_geo_pages, 0);
    assert!(world.read_messages(&mut fg_cursor).next().is_none());

    // O(1) toggle Loaded -> Activated: mounts staged FastGeo with 0 entities & 0 arena blocks!
    let near = StreamSources::camera(DVec3::ZERO);
    let stats_near = world.stream_sync(near)?;
    assert_eq!(stats_near.activated_chunks, 1);
    assert_eq!(stats_near.fast_geo_pages, 1);
    assert_eq!(stats_near.fast_geo_clusters, 1);
    assert_eq!(stats_near.fast_geo_instances, 128);
    assert_eq!(stats_near.fast_geo_colliders, 128);
    let deltas: Vec<_> = world.read_messages(&mut fg_cursor).cloned().collect();
    assert_eq!(deltas.len(), 1);
    assert!(matches!(deltas[0], FastGeoDelta::Mounted { .. }));

    // O(1) toggle Activated -> Loaded: unmounts live FastGeo but keeps staged page cached!
    let stats_back = world.stream_sync(preload)?;
    assert_eq!(stats_back.loaded_chunks, 1);
    assert_eq!(stats_back.fast_geo_pages, 0);
    let deltas: Vec<_> = world.read_messages(&mut fg_cursor).cloned().collect();
    assert_eq!(deltas.len(), 1);
    assert!(matches!(deltas[0], FastGeoDelta::Unmounted { .. }));

    // Re-activate Loaded -> Activated: re-mounts cached FastGeo in O(1) without I/O!
    let stats_again = world.stream_sync(near)?;
    assert_eq!(stats_again.fast_geo_pages, 1);
    assert_eq!(world.read_messages(&mut fg_cursor).count(), 1);

    // Move away -> Unloaded: FastGeo unmounts cleanly.
    let away = StreamSources::camera(DVec3::X * 5000.0);
    let stats_away = world.stream_sync(away)?;
    assert_eq!(stats_away.fast_geo_pages, 0);
    assert_eq!(stats_away.fast_geo_clusters, 0);
    assert_eq!(stats_away.fast_geo_instances, 0);
    assert_eq!(stats_away.fast_geo_colliders, 0);
    let deltas: Vec<_> = world.read_messages(&mut fg_cursor).cloned().collect();
    assert_eq!(deltas.len(), 1);
    assert!(matches!(deltas[0], FastGeoDelta::Unmounted { .. }));
    Ok(())
}

#[test]
fn fast_geo_cell_transformer_batches_clusters_and_auto_falls_back_to_fp64_far_from_origin()
-> Result<()> {
    let mut bp = ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![
            EntitySpawnDesc {
                world_position: DVec3::new(12.25, 0.0, 24.5),
                mesh: AssetId(1),
                material: AssetId(2),
                physics_proxy: AssetId(3),
                tags: EntityTags::SPATIALLY_LOADED
                    | EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::STATIC_COLLIDER
                    | EntityTags::PHYSICS_CAPABLE,
                ..Default::default()
            },
            EntitySpawnDesc {
                world_position: DVec3::new(50.75, 1.0, 90.0),
                mesh: AssetId(1),
                material: AssetId(2),
                physics_proxy: AssetId(3),
                tags: EntityTags::SPATIALLY_LOADED
                    | EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::STATIC_COLLIDER
                    | EntityTags::PHYSICS_CAPABLE,
                ..Default::default()
            },
            EntitySpawnDesc {
                world_position: DVec3::new(1e8 + 0.37, 0.0, 10.0),
                mesh: AssetId(99),
                material: AssetId(2),
                tags: EntityTags::SPATIALLY_LOADED | EntityTags::VISIBLE,
                ..Default::default()
            },
            EntitySpawnDesc {
                name: "DoorLever".into(),
                world_position: DVec3::new(15.0, 0.0, 15.0),
                mesh: AssetId(1),
                material: AssetId(2),
                tags: EntityTags::SPATIALLY_LOADED | EntityTags::VISIBLE,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let xform = FastGeoCellTransformer::default();
    let stats = xform.transform_blueprint(&mut bp);
    assert_eq!(stats.transformed_visuals, 3);
    assert_eq!(stats.transformed_colliders, 2);
    assert_eq!(stats.clusters_created, 2);
    assert_eq!(stats.compressed_clusters, 1);
    assert_eq!(bp.detail_entities.len(), 1);
    assert_eq!(bp.detail_entities[0].name, "DoorLever");

    let fg = bp.fast_geo.expect("FastGeoPage created");
    fg.validate()?;
    assert_eq!(fg.clusters.len(), 2);
    assert_eq!(fg.colliders.len(), 2);
    let c_local = fg.clusters.iter().find(|c| c.mesh == AssetId(1)).unwrap();
    let c_far = fg.clusters.iter().find(|c| c.mesh == AssetId(99)).unwrap();
    assert!(c_local.is_compressed());
    assert!(!c_far.is_compressed());
    let mut recovered_far = DVec3::ZERO;
    c_far
        .transforms
        .for_each_world(|_, p, _, _, _| recovered_far = p);
    assert!((recovered_far.x - (1e8 + 0.37)).abs() < 1e-9);
    Ok(())
}
