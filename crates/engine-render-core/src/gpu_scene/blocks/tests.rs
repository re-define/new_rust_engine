use super::*;
use engine_assets::{FAST_GEO_PAGE_BIT, StaticRow};
use engine_core::EntityId;
use glam::{Mat4, Vec3};

fn make_page(id: u32, size: usize) -> Arc<StaticPage> {
    let rows = (0..size)
        .map(|i| {
            let p = Vec3::new(((id & !FAST_GEO_PAGE_BIT) * 100 + i as u32) as f32, 0., 0.);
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
            blocks
                .iter()
                .map(|b| b.page.rows.len() + b.detail.as_ref().map_or(0, |d| d.rows.len()))
                .sum(),
        )
        .unwrap();
    let mut stats = StaticBlockStats::default();
    sync(
        cache,
        blocks,
        &vec![(false, GpuDrawInstance::default()); prefix],
        DVec3::new(1e10 + offset, 0., -1e10),
        force,
        &mut stats,
    );
    let mut seen = vec![false; cap];
    let mut dag = Vec::new();
    for b in blocks {
        let raw_id = (b.page.id & !FAST_GEO_PAGE_BIT) as usize;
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
    for slot in cache.blocks.detail_ranges.iter().cloned().flatten() {
        assert!(slot >= cache.dyn_high_water && slot >= cache.blocks.static_low_water());
        assert!(!std::mem::replace(&mut seen[slot], true));
        dag.push(slot as u32);
    }
    let mut actual = cache.dag.finish().to_vec();
    actual.sort_unstable();
    dag.sort_unstable();
    assert_eq!(actual, dag);
    // Every `dst_slot` in `cache.patches` must be strictly unique and match `cache.previous`
    // so parallel threads in `GpuSceneDirtyScatterPass` never race on the same 96-byte slot.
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
fn detail_cut_shares_wind_keeps_one_caster_and_releases_coverage_on_exit() {
    let page = make_page(FAST_GEO_PAGE_BIT, 3);
    let mut cache = instances::Instances::with_capacity(9);
    let binding = Binding {
        mesh: 1,
        dag: true,
        wind: Some((13, 49)),
        flags: INST_FLAG_CAST_SHADOW_NEAR,
        ..Default::default()
    };
    for (prefix, selection) in [
        (0, vec![]),
        (0, vec![(1, 51)]),
        (0, vec![(1, 128), (2, 79)]),
        (5, vec![(0, 128)]),
        (6, vec![]),
    ] {
        let b = Block {
            page: &page,
            binding,
            resolved: None,
            detail: (!selection.is_empty()).then(|| {
                Box::new(DetailRows {
                    binding: Binding {
                        mesh: 2,
                        flags: 0,
                        ..binding
                    },
                    rows: selection.clone(),
                })
            }),
        };
        prepare(&mut cache, &[b], prefix, 4., false);
        let owner = &cache.blocks.current[0];
        let base: Vec<_> = owner
            .ranges
            .iter()
            .cloned()
            .flatten()
            .map(|i| cache.previous[i])
            .collect();
        let near: Vec<_> = cache
            .blocks
            .detail_ranges
            .iter()
            .cloned()
            .flatten()
            .map(|i| cache.previous[i])
            .collect();
        assert_eq!(near.len(), selection.len());
        for (i, original) in base.iter().enumerate() {
            assert_ne!(original.flags_and_skin & INST_FLAG_CAST_SHADOW_NEAR, 0);
            let mask = original.flags_and_skin >> 24;
            let Some(pos) = selection.iter().position(|&(j, _)| i == j) else {
                assert_eq!(mask, 0);
                continue;
            };
            let close = near[pos];
            assert_eq!(close.flags_and_skin & INST_FLAG_CAST_SHADOW_NEAR, 0);
            assert_eq!(close.model_row0, original.model_row0);
            assert_eq!(close.skin_offset, original.skin_offset);
            assert_eq!(close.prev_skin_offset, original.prev_skin_offset);
            assert_eq!(mask, u32::from(selection[pos].1));
            let other = close.flags_and_skin >> 24;
            let covers = |m: u32, k: u32| m == 0 || (k < m & 127) == (m & 128 != 0);
            assert!((0..128).all(|rank| covers(mask, rank) != covers(other, rank)));
        }
    }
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
                    detail: None,
                });
            }
        }
        let prefix = (seed % 17) as usize;
        let offset = (frame / 32) as f64 * 1024.;
        let static_rows: usize = blocks.iter().map(|b| b.page.rows.len()).sum();
        prepare(&mut cache, &blocks, prefix, offset, frame % 32 == 0);
        blocks.reverse();
        prepare(&mut cache, &blocks, prefix, offset, false);
        // A prefix change below the static region must leave every static slot untouched.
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
        let rows = &mut Arc::get_mut(&mut page).unwrap().rows;
        // A tall tree shares the same persistent block as cached ground cover.
        rows[1].bounds[1] = 8.;
        rows[1].bounds[3] = 9.;
        let binding = Binding {
            flags: INST_FLAG_CAST_SHADOW_NEAR | INST_FLAG_VSM_STATIC_SKIN,
            dag: true,
            wind: Some((2, 400)),
            ..Default::default()
        };
        let blocks = [Block {
            page: &page,
            binding,
            resolved: None,
            detail: None,
        }];
        prepare(&mut cache, &blocks, 1, 0., false);
        let slot = cache.blocks.current[cache.blocks.lookup[17] as usize].ranges[0].start;
        let inst = &cache.previous[slot];
        assert!(inst.motion_invalid());
        assert_eq!(inst.skin_offset, 2 + FOLIAGE_BONE_COUNT as u32);
        assert_eq!(inst.prev_skin_offset, 400 + FOLIAGE_BONE_COUNT as u32);
        assert_eq!(inst.flags_and_skin >> 16, FOLIAGE_BONE_COUNT as u32);
        assert_ne!(inst.flags_and_skin & INST_FLAG_VSM_STATIC_SKIN, 0);
        let tree = &cache.previous[slot + 1];
        assert_eq!(tree.flags_and_skin & INST_FLAG_VSM_STATIC_SKIN, 0);
        assert_ne!(tree.flags_and_skin & INST_FLAG_CAST_SHADOW_NEAR, 0);
        assert_eq!(tree.skin_offset, inst.skin_offset);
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
    let fg_page = make_page(FAST_GEO_PAGE_BIT, 5);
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
            detail: None,
        },
        Block {
            page: &fg_page,
            binding,
            resolved: None,
            detail: None,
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

#[test]
fn dynamic_claim_of_retiring_static_slot_keeps_live_instance() -> Result<()> {
    let mut cache = instances::Instances::with_capacity(4);
    let old = make_page(17, 2);
    let block = Block {
        page: &old,
        binding: Binding::default(),
        resolved: None,
        detail: None,
    };
    prepare(&mut cache, &[block], 0, 0., false);
    assert_eq!(cache.blocks.static_low_water(), 2);
    let live = GpuDrawInstance {
        bounds_sphere: [1., 2., 3., 4.],
        ..Default::default()
    };
    cache.assign((0..3).map(|i| EntityId::new(i, 1)), 0)?;
    sync(
        &mut cache,
        &[],
        &[(false, live); 3],
        DVec3::ZERO,
        false,
        &mut Default::default(),
    );
    assert_eq!(cache.previous[2], live);
    assert_eq!(cache.previous[3], TOMBSTONE_INSTANCE);
    let mut writes = cache.patches.iter().filter(|p| p.dst_slot == 2);
    assert_eq!(writes.next().unwrap().inst, live);
    assert!(writes.next().is_none());
    Ok(())
}

#[test]
fn static_growth_reclaims_fragmented_dynamic_tail_at_exact_capacity() -> Result<()> {
    let mut cache = instances::Instances::with_capacity(4);
    cache.assign((0..4).map(|i| EntityId::new(i, 1)), 0)?;
    let keep = [EntityId::new(1, 1), EntityId::new(3, 1)];
    let page = make_page(23, 2);
    cache.assign(keep.into_iter(), page.rows.len())?;
    let block = Block {
        page: &page,
        binding: Binding::default(),
        resolved: None,
        detail: None,
    };
    sync(
        &mut cache,
        &[block],
        &[(false, GpuDrawInstance::default()); 2],
        DVec3::ZERO,
        false,
        &mut Default::default(),
    );
    assert_eq!(cache.slots, [1, 0]);
    assert_eq!(cache.blocks.static_low_water(), 2);
    cache.assign(keep.into_iter(), page.rows.len())?;
    assert_eq!(cache.slots, [1, 0]);
    cache.assign((0..4).map(|i| EntityId::new(i, 1)), 0)?;
    assert_eq!(cache.slots, [2, 1, 3, 0]);
    Ok(())
}

#[test]
fn mixed_churn_preserves_live_rows_history_and_scatter_at_capacity() -> Result<()> {
    const CAP: usize = 31;
    let pages = [
        make_page(9, 8),
        make_page(FAST_GEO_PAGE_BIT | 9, 14),
        make_page(12, 9),
    ];
    let mut cache = instances::Instances::with_capacity(CAP);
    let mut gpu = [TOMBSTONE_INSTANCE; CAP];
    let mut old_slots = [None; 41];
    for frame in 0usize..96 {
        let blocks = pages
            .iter()
            .enumerate()
            .filter(|(i, _)| frame & (1 << *i) != 0)
            .map(|(_, page)| Block {
                page,
                binding: Binding {
                    dag: true,
                    ..Default::default()
                },
                resolved: None,
                detail: None,
            })
            .collect::<Vec<_>>();
        let static_rows = blocks.iter().map(|b| b.page.rows.len()).sum::<usize>();
        let limit = CAP - static_rows;
        let n = limit.saturating_sub(frame % 3);
        let ids = (0..n).map(|row| EntityId::new(((row + frame * 5) % 41) as u32, 1));
        let rows = ids
            .clone()
            .enumerate()
            .map(|(row, id)| {
                let inst = GpuDrawInstance {
                    bounds_sphere: [id.index as f32, 0., frame as f32, 1.],
                    prev_model_and_group: GpuDrawInstance::pack_prev_model_and_group(row as u32, 0),
                    prev_skin_offset: id.index + 40,
                    skin_offset: id.index,
                    motion_key: instances::history_key(id, 1),
                    ..Default::default()
                };
                (true, inst)
            })
            .collect::<Vec<_>>();

        // Actual overflow must fail before retiring any previous occupant.
        let too_many = (0..limit + 1).map(|row| EntityId::new(row as u32, 1));
        assert!(cache.assign(too_many, static_rows).is_err());
        if frame > 0 {
            assert_eq!(cache.previous, gpu);
        }
        cache.assign(ids.clone(), static_rows)?;
        sync(
            &mut cache,
            &blocks,
            &rows,
            DVec3::ZERO,
            false,
            &mut Default::default(),
        );
        let mut written = [false; CAP];
        for patch in &cache.patches {
            let dst = patch.dst_slot as usize;
            assert!(!std::mem::replace(&mut written[dst], true));
            gpu[dst] = patch.inst;
        }
        assert_eq!(cache.previous, gpu);
        let mut new_slots = [None; 41];
        for ((id, &slot), &(_, expected)) in ids.zip(&cache.slots).zip(&rows) {
            let key = id.index as usize;
            if let Some(before) = old_slots[key]
                && before < limit as u32
            {
                assert_eq!(slot, before);
            }
            new_slots[key] = Some(slot);
            assert!(slot < limit as u32);
            assert_eq!(gpu[slot as usize], expected);
        }
        old_slots = new_slots;
        let expected = gpu
            .iter()
            .enumerate()
            .filter(|(_, inst)| inst.bounds_sphere[3] >= 0.0)
            .map(|(slot, _)| slot as u32)
            .collect::<Vec<_>>();
        assert_eq!(expected.len(), n + static_rows);
        let mut dag = cache.dag.finish().to_vec();
        dag.sort_unstable();
        assert_eq!(dag, expected);
    }
    Ok(())
}
