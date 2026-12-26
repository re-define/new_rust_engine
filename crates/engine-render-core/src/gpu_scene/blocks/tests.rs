use super::*;
use engine_world::static_scene::StaticRow;
use engine_core::EntityId;
use glam::{Mat4, Vec3};

fn make_page(id: u32, size: usize) -> Arc<StaticPage> {
    let rows = (0..size)
        .map(|i| {
            let p = Vec3::new(
                ((id & !engine_world::static_scene::FAST_GEO_PAGE_BIT) * 100 + i as u32) as f32,
                0.,
                0.,
            );
            StaticRow {
                model: mat4_to_rows3(Mat4::from_translation(p)),
                bounds: p.extend(1.).to_array(),
                wind_offset: FOLIAGE_BONE_COUNT as u32,
                radius_floor: 1.,
            }
        })
        .collect();
    Arc::new(StaticPage {
        id,
        origin: DVec3::new(1e10, 0., -1e10),
        mesh: AssetId(1),
        material: AssetId(2),
        policy: Default::default(),
        tint: id,
        wind: true,
        cast_shadow: true,
        far_shadow: false,
        horizon: true,
        rows,
        sources: Box::default(),
        original_rows: size as u32,
        center: DVec3::ZERO,
        radius: 100.,
        max_scale: 1.,
        layer_type: Default::default(),
    })
}

fn prepare(
    cache: &mut instances::Instances,
    blocks: &[Block<'_>],
    prefix: usize,
    offset: f64,
    force: bool,
) -> StaticBlockStats {
    let cap = cache.blocks.capacity();
    cache
        .assign(
            (0..prefix).map(|i| EntityId {
                index: i as u32,
                generation: 1,
            }),
            cap,
        )
        .unwrap();
    let mut stats = StaticBlockStats::default();
    sync(
        cache,
        blocks,
        DVec3::new(1e10 + offset, 0., -1e10),
        force,
        &mut stats,
    );
    let mut seen = vec![false; cap];
    let mut dag = Vec::new();
    for b in blocks {
        let raw_id = (b.page.id & !engine_world::static_scene::FAST_GEO_PAGE_BIT) as usize;
        let index = if b.page.is_fast_geo() {
            cache.blocks.fast_geo_lookup[raw_id] as usize
        } else {
            cache.blocks.lookup[raw_id] as usize
        };
        let resident = &cache.blocks.current[index];
        assert!(Arc::ptr_eq(&resident.page, b.page));
        let slots = resident
            .ranges
            .iter()
            .cloned()
            .flatten()
            .collect::<Vec<_>>();
        assert_eq!(slots.len(), b.page.rows.len());
        for (i, slot) in slots.into_iter().enumerate() {
            assert!(
                slot >= cache.dyn_high_water
                    && slot >= cache.blocks.static_low_water()
                    && slot < cap
                    && !std::mem::replace(&mut seen[slot], true)
            );
            let v = &cache.previous[slot];
            assert_eq!(
                v.model_row0[3],
                (raw_id as u32 * 100 + i as u32) as f32 - offset as f32
            );
            assert_eq!(v.bounds_sphere[0], v.model_row0[3]);
            assert_eq!(v.tint_packed, b.page.id);
            assert_eq!(v.draw_group(), b.binding.group);
            if b.binding.dag {
                dag.push(slot as u32);
            }
        }
    }
    let mut actual = cache.dag.finish().to_vec();
    actual.sort_unstable();
    dag.sort_unstable();
    assert_eq!(actual, dag);
    // Every `dst_slot` in `cache.patches` must be strictly unique and match `cache.previous`
    // so parallel threads in `GpuSceneDirtyScatterPass` never race on the same 112-byte slot.
    let mut patched_slots = vec![false; cap];
    for p in &cache.patches {
        let s = p.dst_slot as usize;
        assert!(
            !std::mem::replace(&mut patched_slots[s], true),
            "duplicate GpuInstancePatch emitted for slot {s}"
        );
        assert_eq!(p.inst, cache.previous[s]);
    }
    stats
}

#[test]
fn block_slots_survive_rollback_reorder_prefix_growth_and_mixed_mesh_rebinding() {
    let mut cache = instances::Instances::with_capacity(2048);
    let mut seed = 18u32;
    let pages = (1..=50)
        .map(|i| make_page(i, 1 + (i % 12) as usize))
        .collect::<Vec<_>>();
    for frame in 0..150 {
        let mut blocks = Vec::new();
        for p in &pages {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if seed >> 29 != 0 {
                let dag = (p.id + frame / 11) % 2 == 1;
                let binding = Binding {
                    revision: 1 + frame / 30,
                    dag,
                    group: if dag { 0 } else { frame / 5 },
                    ..Default::default()
                };
                blocks.push(Block {
                    page: p,
                    binding,
                    resolved: None,
                });
            }
        }
        let prefix = (seed % 17) as usize;
        let offset = (frame / 32) as f64 * 1024.;
        let static_rows: usize = blocks.iter().map(|b| b.page.rows.len()).sum();
        prepare(&mut cache, &blocks, prefix, offset, frame % 32 == 0);
        blocks.reverse();
        prepare(&mut cache, &blocks, prefix, offset, false);
        // Changing dynamic prefix size must NEVER cause static rows to be patched or relocated!
        let bigger_prefix = prefix + 7;
        let stable = prepare(&mut cache, &blocks, bigger_prefix, offset, false);
        assert_eq!(stable.reused_rows as usize, static_rows);
        assert_eq!(stable.patched_rows, 0);
        // Restore prefix so next iteration's tombstone check stays clean.
        let shrunk = prepare(&mut cache, &blocks, prefix, offset, false);
        assert_eq!(shrunk.reused_rows as usize, static_rows);
        assert_eq!(shrunk.patched_rows, 0);
    }
    prepare(&mut cache, &[], 0, 0., false);
    assert!(cache.blocks.current.is_empty());
    assert_eq!(cache.blocks.static_low_water(), cache.blocks.capacity());
}

#[test]
fn entering_and_replaced_pages_invalidate_only_one_frame_and_keep_wind_history() {
    let mut cache = instances::Instances::with_capacity(256);
    let mut page = make_page(17, 3);
    for _ in 0..2 {
        let binding = Binding {
            dag: true,
            wind: Some((2, 400)),
            ..Default::default()
        };
        let blocks = [Block {
            page: &page,
            binding,
            resolved: None,
        }];
        prepare(&mut cache, &blocks, 1, 0., false);
        let slot = cache.blocks.current[cache.blocks.lookup[17] as usize].ranges[0].start;
        let inst = &cache.previous[slot];
        assert!(inst.motion_invalid());
        assert_eq!(inst.skin_offset, 2 + FOLIAGE_BONE_COUNT as u32);
        assert_eq!(inst.prev_skin_offset, 400 + FOLIAGE_BONE_COUNT as u32);
        assert_eq!(inst.flags_and_skin >> 16, FOLIAGE_BONE_COUNT as u32);
        prepare(&mut cache, &blocks, 1, 0., false);
        assert!(!cache.previous[slot].motion_invalid());
        let stable = prepare(&mut cache, &blocks, 1, 0., false);
        assert_eq!(stable.reused_rows, 3);
        assert!(cache.patches.is_empty());
        // Replace with a distinct Arc sharing the same numeric id.
        page = make_page(17, 3);
    }
}

#[test]
fn fast_geo_pages_share_persistent_blocks_without_colliding_with_hlod_ids() {
    let mut cache = instances::Instances::with_capacity(256);
    let hlod_page = make_page(0, 4);
    let fg_page = make_page(engine_world::static_scene::FAST_GEO_PAGE_BIT, 5);
    assert!(!hlod_page.is_fast_geo());
    assert!(fg_page.is_fast_geo());

    let binding = Binding {
        dag: true,
        ..Default::default()
    };
    let blocks = [
        Block {
            page: &hlod_page,
            binding,
            resolved: None,
        },
        Block {
            page: &fg_page,
            binding,
            resolved: None,
        },
    ];
    let first = prepare(&mut cache, &blocks, 2, 0., false);
    assert_eq!(first.patched_rows, 9);
    // Clear motion_invalid on frame 2, then frame 3 must reuse all 9 rows with zero patches.
    prepare(&mut cache, &blocks, 2, 0., false);
    // Even if dynamic entities jump from 2 to 20, both HLOD & FastGeo pages stay untouched!
    let steady = prepare(&mut cache, &blocks, 20, 0., false);
    assert_eq!(steady.reused_rows, 9);
    assert_eq!(steady.patched_rows, 0);
}
