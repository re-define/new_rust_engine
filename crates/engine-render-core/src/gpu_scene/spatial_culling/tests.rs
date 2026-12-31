use super::*;

#[test]
fn spatial_levels_and_block_masks_scale_by_radius() {
    let small = SpatialCellCoord::for_sphere(Vec3::new(3.0, 1.0, 5.0), 1.5, BASE_CELL_SIZE_M);
    assert_eq!(small.level, 0);
    assert_eq!(
        small.block_coord(),
        SpatialCellCoord {
            level: 0,
            x: 0,
            y: 0,
            z: 0
        }
    );
    assert_ne!(small.coarse_sub_cell_bit(), 0);

    // The diameter exactly at the base width still belongs to level zero.
    let half = BASE_CELL_SIZE_M * 0.5;
    let edge = Vec3::new(-BASE_CELL_SIZE_M, 0.0, BASE_CELL_SIZE_M);
    let at = SpatialCellCoord::for_sphere(edge, half, BASE_CELL_SIZE_M);
    let over = SpatialCellCoord::for_sphere(edge, half.next_up(), BASE_CELL_SIZE_M);
    assert_eq!((at.level, at.x, at.z), (0, -1, 1));
    assert_eq!((over.level, over.x, over.z), (1, -1, 0));

    let huge = SpatialCellCoord::for_sphere(Vec3::new(100.0, 0.0, -50.0), 40.0, BASE_CELL_SIZE_M);
    // 2*40 / 8 = 10 -> ceil(log2(10)) = 4
    assert_eq!(huge.level, 4);
}

#[test]
fn multi_view_culling_filters_chunks_and_tracks_relocations() {
    let mut index = SpatialHashSceneIndex::default();
    // Cluster A near origin (70 instances -> splits into 2 chunks of 64 + 6!)
    for i in 0..70u32 {
        index.upsert(i, Vec3::new(1.0 + (i % 4) as f32 * 0.5, 0.0, 2.0), 1.0);
    }
    // Cluster B far away at +500m
    for i in 100..110u32 {
        index.upsert(i, Vec3::new(500.0, 0.0, 500.0), 2.0);
    }
    assert_eq!(index.instance_count, 80);
    assert_eq!(index.packed_chunk_attributes().len(), 3);
    assert_eq!(index.blocks.len(), 2);

    // View 0 sees origin; View 1 sees +500m; View 2 sees both.
    let views = [
        CullViewFrustum::from_aabb(Vec3::splat(-32.0), Vec3::splat(32.0), 0),
        CullViewFrustum::from_aabb(
            Vec3::new(450.0, -50.0, 450.0),
            Vec3::new(550.0, 50.0, 550.0),
            1,
        ),
        CullViewFrustum::from_aabb(Vec3::splat(-600.0), Vec3::splat(600.0), 2),
    ];
    let work = index.cull_multi_view(&views);
    assert_eq!(work.len(), 3);
    let origin_items: Vec<_> = work
        .iter()
        .filter(|w| (w.active_view_mask & 1) != 0)
        .collect();
    let far_items: Vec<_> = work
        .iter()
        .filter(|w| (w.active_view_mask & 2) != 0)
        .collect();
    assert_eq!(origin_items.len(), 2);
    assert_eq!(
        origin_items.iter().map(|w| w.instance_count).sum::<u32>(),
        70
    );
    assert_eq!(far_items.len(), 1);
    assert_eq!(far_items[0].instance_count, 10);
    assert!(work.iter().all(|w| (w.active_view_mask & 4) != 0));

    // Relocate an instance from far cluster back to origin and verify removal/re-insertion.
    index.upsert(100, Vec3::new(0.0, 0.0, 0.0), 1.0);
    assert!(index.remove(101));
    assert_eq!(index.instance_count, 79);
    assert_eq!(index.packed_chunk_attributes().len(), 3);
}

#[test]
fn incremental_dirty_patch_updates_match_full_rebuild() {
    let mut inc = SpatialHashSceneIndex::default();
    let mut slots: Vec<[f32; 4]> = (0..128)
        .map(|i| {
            let x = (i % 16) as f32 * 5.0;
            let z = (i / 16) as f32 * 5.0;
            [x, 2.0, z, 1.5]
        })
        .collect();
    for (s, &bs) in slots.iter().enumerate() {
        inc.upsert(s as u32, Vec3::new(bs[0], bs[1], bs[2]), bs[3]);
    }
    // Apply moves + tombstone removals (`w = -1.0`) incrementally.
    for s in (0..128).step_by(3) {
        slots[s] = [0.0, 0.0, 0.0, -1.0];
        inc.remove(s as u32);
    }
    for s in (1..128).step_by(5) {
        slots[s] = [240.0 + s as f32, 8.0, -120.0, 6.0];
        let bs = slots[s];
        inc.upsert(s as u32, Vec3::new(bs[0], bs[1], bs[2]), bs[3]);
    }

    let mut fresh = SpatialHashSceneIndex::default();
    for (s, &bs) in slots.iter().enumerate() {
        if bs[3] >= 0.0 {
            fresh.upsert(s as u32, Vec3::new(bs[0], bs[1], bs[2]), bs[3]);
        }
    }

    assert_eq!(inc.instance_count, fresh.instance_count);
    let view = CullViewFrustum::from_aabb(
        Vec3::new(-10.0, -10.0, -10.0),
        Vec3::new(90.0, 20.0, 90.0),
        0,
    );
    let collect_visible = |idx: &SpatialHashSceneIndex| -> Vec<u32> {
        let mut ids = Vec::new();
        for item in idx.cull_multi_view(&[view]) {
            ids.extend_from_slice(&idx.chunk(item.chunk_id).unwrap().instances);
        }
        ids.sort_unstable();
        ids
    };
    assert_eq!(collect_visible(&inc), collect_visible(&fresh));
}
