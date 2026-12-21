use super::*;
use crate::static_scene::StaticRow;
use engine_core::EntityId;
use glam::{Mat4, Vec3};

fn make_page(id: u32, size: usize) -> Arc<StaticPage> {
    let rows = (0..size)
        .map(|i| {
            let p = Vec3::new(
                ((id & !crate::static_scene::FAST_GEO_PAGE_BIT) * 100 + i as u32) as f32,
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
    let n = prefix + blocks.iter().map(|b| b.page.rows.len()).sum::<usize>();
    cache
        .assign(
            (0..prefix).map(|i| EntityId {
                index: i as u32,
                generation: 1,
            }),
            n,
        )
        .unwrap();
    cache.previous.resize(n, Default::default());
    let mut stats = StaticBlockStats::default();
    sync(
        cache,
        blocks,
        DVec3::new(1e10 + offset, 0., -1e10),
        force,
        &mut stats,
    );
    let mut seen = vec![false; n];
    let mut dag = Vec::new();
    for b in blocks {
        let raw_id = (b.page.id & !crate::static_scene::FAST_GEO_PAGE_BIT) as usize;
        let index = if b.page.is_fast_geo() {
            cache.blocks.fast_geo_lookup[raw_id] as usize
        } else {
            cache.blocks.lookup[raw_id] as usize
        };
        let resident = &cache.blocks.current[index];
        assert!(Arc::ptr_eq(&resident.page, b.page));
        let ranges = &resident.ranges;
        let slots = ranges.iter().cloned().flatten().collect::<Vec<_>>();
        assert_eq!(slots.len(), b.page.rows.len());
        for (i, slot) in slots.into_iter().enumerate() {
            assert!(slot >= prefix && !std::mem::replace(&mut seen[slot], true));
            let v = &cache.previous[slot];
            assert_eq!(
                v.model_row0[3],
                (raw_id as u32 * 100 + i as u32) as f32 - offset as f32
            );
            assert_eq!(v.bounds_sphere[0], v.model_row0[3]);
            assert_eq!(v.tint_packed, b.page.id);
            assert_eq!(v.draw_group, b.binding.group);
            if b.binding.dag {
                dag.push(slot as u32);
            }
        }
    }
    assert!(seen[prefix..].iter().all(|&s| s));
    let mut actual = cache.dag.finish().to_vec();
    actual.sort_unstable();
    dag.sort_unstable();
    assert_eq!(actual, dag);
    stats
}

#[test]
fn block_slots_survive_rollback_reorder_prefix_growth_and_mixed_mesh_rebinding() {
    let mut cache = instances::Instances::default();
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
                blocks.push(Block { page: p, binding });
            }
        }
        let prefix = (seed % 17) as usize;
        let offset = (frame / 32) as f64 * 1024.;
        prepare(&mut cache, &blocks, prefix, offset, frame % 32 == 0);
        blocks.reverse();
        prepare(&mut cache, &blocks, prefix, offset, false);
        let stable = prepare(&mut cache, &blocks, prefix, offset, false);
        assert_eq!(stable.reused_rows as usize, cache.previous.len() - prefix);
        assert!(cache.patches.is_empty());
    }
    prepare(&mut cache, &[], 0, 0., false);
    assert!(cache.blocks.current.is_empty());
}

#[test]
fn entering_and_replaced_pages_invalidate_only_one_frame_and_keep_wind_history() {
    let mut cache = instances::Instances::default();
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
        }];
        prepare(&mut cache, &blocks, 1, 0., false);
        let inst = &cache.previous[1];
        assert_eq!(inst.motion_invalid, 1);
        assert_eq!(inst.skin_offset, 2 + FOLIAGE_BONE_COUNT as u32);
        assert_eq!(inst.prev_skin_offset, 400 + FOLIAGE_BONE_COUNT as u32);
        assert_eq!(inst.flags_and_skin >> 16, FOLIAGE_BONE_COUNT as u32);
        prepare(&mut cache, &blocks, 1, 0., false);
        assert_eq!(cache.previous[1].motion_invalid, 0);
        assert_eq!(prepare(&mut cache, &blocks, 1, 0., false).reused_rows, 3);
        let key = cache.previous[1].motion_key;
        prepare(&mut cache, &blocks, 3, 1024., true);
        assert_eq!(cache.previous[3].motion_key, key);
        assert_eq!(cache.previous[3].motion_invalid, 0);
        page = make_page(17, 3);
    }
}

#[test]
fn fast_geo_pages_share_persistent_blocks_without_colliding_with_hlod_ids() {
    let mut cache = instances::Instances::default();
    let hlod = make_page(0, 4);
    let fast_geo = make_page(crate::static_scene::FAST_GEO_PAGE_BIT, 6);
    let binding = Binding {
        dag: true,
        ..Default::default()
    };
    let blocks = [
        Block {
            page: &hlod,
            binding,
        },
        Block {
            page: &fast_geo,
            binding,
        },
    ];
    let first = prepare(&mut cache, &blocks, 2, 0., false);
    assert_eq!(first.patched_rows, 10);
    assert_eq!(first.reused_rows, 0);
    // Clear initial motion_invalid on frame 2, then steady frame 3 must reuse 100% with 0 patches!
    prepare(&mut cache, &blocks, 2, 0., false);
    let steady = prepare(&mut cache, &blocks, 2, 0., false);
    assert_eq!(steady.reused_rows, 10);
    assert_eq!(steady.patched_rows, 0);
    assert!(cache.patches.is_empty());
    // Unmounting FastGeo leaves HLOD intact in its existing slots with zero patches.
    let hlod_only = [Block {
        page: &hlod,
        binding,
    }];
    let after = prepare(&mut cache, &hlod_only, 2, 0., false);
    assert_eq!(after.reused_rows, 4);
    assert!(cache.patches.is_empty());
}

#[test]
fn complementary_static_coverage_keeps_reprojection_until_material_changes() {
    let mut cache = instances::Instances::default();
    let mut page = make_page(20, 1);
    Arc::get_mut(&mut page).unwrap().wind = false;
    for (material, mask, invalid) in [(1, 16, 0), (1, 20, 0), (2, 30, 1), (2, 0, 0)] {
        let binding = Binding {
            flags: mask << 24,
            paired: true,
            material,
            ..Default::default()
        };
        prepare(
            &mut cache,
            &[Block {
                page: &page,
                binding,
            }],
            0,
            0.,
            false,
        );
        let inst = &cache.previous[0];
        assert_eq!(inst.motion_invalid, invalid);
        assert_eq!(inst.flags_and_skin >> 24, mask);
    }
}
