use super::*;
use glam::DVec3;
use std::collections::HashSet;

#[test]
fn rvt_batch_keeps_slots_unique_and_retries_unallocated_pages() {
    let cfg = RvtConfig {
        virtual_resolution: 512,
        physical_tiles_per_row: 2,
        max_bakes_per_frame: 4,
        ..Default::default()
    };
    let mut rvt = RuntimeVirtualTexture::new(0, cfg);
    // A reused device may already report completion beyond a restarted scene clock.
    // Even at zero, a newly assigned tile must never be recycled in this batch.
    for tx in 0..4 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 1, 0);
    }
    let first = rvt.begin_frame_bakes(0, 80);
    assert_eq!(first.len(), 4); // Root and three detail slots.
    assert_eq!(
        first
            .iter()
            .map(|j| j.physical_slot)
            .collect::<HashSet<_>>()
            .len(),
        4
    );
    assert_eq!(first[0].key.mip, 2);
    let protected = rvt.resolve_page_entry(0, 0, 0);

    // The next batch must not evict an earlier job or a page touched by feedback.
    rvt.request_page(RvtPageKey::new(0, 0, 0, 0), 1, 1);
    for tx in 0..3 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 1), 2, 1);
    }
    let second = rvt.begin_frame_bakes(1, 80);
    assert_eq!(second.len(), 2);
    assert_ne!(second[0].physical_slot, second[1].physical_slot);
    assert_eq!(rvt.resolve_page_entry(0, 0, 0), protected);
    assert!(rvt.begin_frame_bakes(2, 0).is_empty());
    let retry = rvt.begin_frame_bakes(3, 1);
    assert_eq!(
        retry.iter().map(|j| j.key).collect::<Vec<_>>(),
        [RvtPageKey::new(0, 0, 2, 1), RvtPageKey::new(0, 0, 3, 0),]
    );
    assert!(rvt.begin_frame_bakes(4, 3).is_empty());
}

#[test]
fn rvt_oversized_budget_preserves_the_ordered_backlog() {
    let mut rvt = RuntimeVirtualTexture::new(
        0,
        RvtConfig {
            max_bakes_per_frame: usize::MAX,
            ..Default::default()
        },
    );
    rvt.begin_frame_bakes(1, 0);
    for tx in 0..40 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), u32::from(tx / 2) + 1, 2);
    }
    let first = rvt.begin_frame_bakes(2, 1);
    assert_eq!(first.len(), 32);
    let next = rvt.begin_frame_bakes(3, 2);
    assert_eq!(next.len(), 8);
    assert_eq!(
        first
            .iter()
            .chain(&next)
            .map(|job| job.key.tx)
            .collect::<Vec<_>>(),
        (0..20)
            .rev()
            .flat_map(|i| [i * 2, i * 2 + 1])
            .collect::<Vec<u16>>()
    );
    assert_eq!(rvt.stats().pages_resident, 41);
}

#[test]
fn rvt_table_matches_the_finest_resident_ancestor_and_tracks_detail_changes() {
    use crate::vt::pack_svt_page_entry;

    let cfg = RvtConfig {
        virtual_resolution: 1024,
        physical_tiles_per_row: u32::MAX,
        ..Default::default()
    };
    let mut rvt = RuntimeVirtualTexture::new(1, cfg);
    assert_eq!(rvt.stats().physical_capacity, 256 * 256);
    let coarse = RvtPageKey::new(1, 2, 1, 0);
    let mid = RvtPageKey::new(1, 1, 2, 1);
    let fine = RvtPageKey::new(1, 0, 5, 2);
    for key in [fine, mid, coarse] {
        rvt.request_page(key, 1, 1);
    }
    let jobs = rvt.begin_frame_bakes(1, 0);
    assert_eq!(jobs.len(), 4);
    assert!(rvt.take_page_table_dirty());
    rvt.update_baked_height_details(&[(coarse, true), (fine, true)]);
    assert!(rvt.take_page_table_dirty());
    for mip in 0..cfg.mip_count() {
        let width = cfg.tiles_at_mip(mip) as u16;
        for y in 0..width {
            for x in 0..width {
                let ancestor = jobs
                    .iter()
                    .filter(|job| {
                        let key = job.key;
                        key.mip >= mip
                            && key.tx == x >> (key.mip - mip)
                            && key.ty == y >> (key.mip - mip)
                    })
                    .min_by_key(|job| job.key.mip)
                    .unwrap();
                let mut expected = pack_svt_page_entry(
                    u32::from(ancestor.phys_tx),
                    u32::from(ancestor.phys_ty),
                    u32::from(ancestor.key.mip),
                );
                if [coarse, fine].contains(&ancestor.key) {
                    expected |= RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL;
                }
                assert_eq!(
                    rvt.resolve_page_entry(mip, x, y),
                    expected,
                    "({mip}, {x}, {y})"
                );
            }
        }
    }
    rvt.invalidate_all(2);
    assert_eq!(rvt.begin_frame_bakes(2, 1).len(), 4);
    // Baking into unchanged slots cannot force a redundant page-table upload.
    assert!(!rvt.take_page_table_dirty());
    rvt.update_baked_height_details(&[(coarse, false)]);
    assert!(rvt.take_page_table_dirty());
    assert_eq!(
        rvt.resolve_page_entry(0, 7, 0) & RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL,
        0
    );
    assert_ne!(
        rvt.resolve_page_entry(0, 5, 2) & RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL,
        0
    );
}

#[test]
fn rvt_invalidated_slots_wait_for_their_last_use_before_reassignment() {
    let mut rvt = RuntimeVirtualTexture::new(
        0,
        RvtConfig {
            world_origin_xz: [0.0; 2],
            world_size_m: 512.0,
            virtual_resolution: 512,
            physical_tiles_per_row: 2,
            max_bakes_per_frame: 4,
        },
    );
    for tx in 0..3 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 1, 10);
    }
    let first = rvt.begin_frame_bakes(10, 9);
    assert_eq!(first.len(), 4);
    let frame = 11 + RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES;
    rvt.invalidate_world_rect(RvtDirtyRect::from_center_radius([16.0; 2], 1.0), frame);
    let new_page = RvtPageKey::new(0, 0, 3, 0);
    rvt.request_page(new_page, 1, frame);
    let delayed = rvt.begin_frame_bakes(frame, 9);
    assert_eq!(delayed.len(), 1);
    assert_eq!(delayed[0].key.mip, 2);
    assert_eq!(rvt.stats().pages_resident, 3);
    let next = rvt.begin_frame_bakes(frame + 1, 10);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].key, new_page);
    assert_eq!(next[0].physical_slot, first[1].physical_slot);
    assert_eq!(rvt.stats().pages_evicted_this_frame, 0);
}

#[test]
fn rvt_ancestor_fallback_dirty_invalidation_and_stale_lru_eviction() {
    let cfg = RvtConfig {
        world_origin_xz: [0.0, 0.0],
        world_size_m: 1024.0,
        virtual_resolution: 512,   // 4x4 mip0 tiles -> 3 mips (4, 2, 1)
        physical_tiles_per_row: 2, // 4 physical slots total (1 pinned root + 3 LRU)
        max_bakes_per_frame: 4,
    };
    assert_eq!(cfg.mip0_tiles(), 4);
    assert_eq!(cfg.mip_count(), 3);

    let mut rvt = RuntimeVirtualTexture::new(0, cfg);
    // Frame 1: bake pinned root (mip 2).
    let root_jobs = rvt.begin_frame_bakes(1, 0);
    assert_eq!(root_jobs.len(), 1);
    assert_eq!(root_jobs[0].key.mip, 2);

    // Unbaked mip 0 tile resolves smoothly to resident root ancestor (mip 2).
    let fallback_entry = rvt.resolve_page_entry(0, 1, 1);
    assert_ne!(fallback_entry & (1 << 20), 0);
    assert_eq!((fallback_entry >> 16) & 0xF, 2);

    // Request 3 fine tiles at mip 0 and bake them.
    for tx in 0..3 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
    }
    let jobs = rvt.begin_frame_bakes(2, 1);
    assert_eq!(jobs.len(), 3);
    assert_eq!(rvt.stats().pages_resident, 4);
    let fine_entry = rvt.resolve_page_entry(0, 0, 0);
    assert_eq!((fine_entry >> 16) & 0xF, 0);

    // Invalidate world region covering tile (0, 0) at mip 0 (0..256m) within 8-frame window -> kept mapped & rebaked!
    let invalidated = rvt.invalidate_world_rect(
        RvtDirtyRect {
            min_world_xz: [10.0, 10.0],
            max_world_xz: [60.0, 60.0],
        },
        3,
    );
    assert!(invalidated >= 2);
    assert_eq!(rvt.stats().pages_resident, 4);
    let rebakes = rvt.begin_frame_bakes(3, 2);
    assert!(rebakes.iter().all(|j| j.dirty_rebake));
    assert_eq!(rebakes[0].key.mip, 2); // Coarser dirty mip baked first!

    // Requesting a 5th tile triggers LRU eviction once timeline passes frame 2.
    rvt.request_page(RvtPageKey::new(0, 0, 3, 3), 50, 20);
    let evict_jobs = rvt.begin_frame_bakes(20, 20);
    assert_eq!(evict_jobs.len(), 1);
    assert_eq!(rvt.stats().pages_evicted_this_frame, 1);

    // Past RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES, invalidation evicts stale tiles cleanly from LRU.
    let mut rvt = RuntimeVirtualTexture::new(
        0,
        RvtConfig {
            world_size_m: 512.0,
            ..cfg
        },
    );
    rvt.begin_frame_bakes(1, 0);
    for tx in 0..3 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
    }
    rvt.begin_frame_bakes(2, 1);
    assert_eq!(rvt.stats().pages_resident, 4);
    let later = 2 + RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES + 10;
    let count = rvt.invalidate_world_rect(
        RvtDirtyRect {
            min_world_xz: [1.0, 1.0],
            max_world_xz: [10.0, 10.0],
        },
        later,
    );
    assert!(count >= 1);
    assert_eq!(rvt.stats().pages_resident, 3);
    rvt.request_page(RvtPageKey::new(0, 0, 3, 0), 10, later + 1);
    let jobs = rvt.begin_frame_bakes(later + 1, later);
    assert!(
        jobs.iter().any(|j| j.key == RvtPageKey::new(0, 0, 3, 0)),
        "requested mip-0 tile must bake into freed slot"
    );
    assert_eq!(rvt.stats().pages_resident, 4);
    assert_eq!(
        rvt.lru.len(),
        3,
        "LRU must match exact live non-root page count"
    );
}

#[test]
fn rvt_world_stamps_generate_dirty_rects_and_bounded_frame_packets() {
    let mut world = RvtWorld::new();
    let vol = world.register_volume(RvtVolumeDesc {
        name: "MeadowRvt".into(),
        material_type: RvtMaterialType::SurfaceAndHeight,
        config: RvtConfig {
            world_origin_xz: [-128.0, -128.0],
            world_size_m: 256.0,
            virtual_resolution: 8192,
            physical_tiles_per_row: 16,
            max_bakes_per_frame: 8,
        },
        height_bounds_y: [-20.0, 60.0],
        surface_blend_height_m: 0.38,
    });
    world.add_static_stamp(
        vol,
        GpuRvtStamp::color_decal(ColorDecalDesc {
            vol,
            center_xz: [0.0, 0.0],
            dir_xz: [1.0, 0.0],
            half_length_m: 4.0,
            half_width_m: 2.0,
            blend: 0.7,
            softness: 0.5,
            color_rgb: [0.35, 0.25, 0.14],
            roughness: 0.9,
        }),
    );
    world.add_dynamic_stamp(
        vol,
        GpuRvtStamp::snow_footprint(SnowFootprintDesc {
            vol,
            center_xz: [1.5, 2.0],
            dir_xz: [0.0, 1.0],
            half_length_m: 0.38,
            half_width_m: 0.25,
            pit_depth_m: 0.30,
            rim_height_m: 0.12,
            cavity_ao: 0.62,
        }),
    );
    let pkt = world.drain_frame_packet(DVec3::new(0.0, 2.0, 8.0));
    assert_eq!(pkt.volumes.len(), 1);
    assert_eq!(pkt.stamps.len(), 2);
    assert_eq!(pkt.dirty_rects.len(), 2);
    assert!(!pkt.preloads.is_empty());
    assert_eq!(pkt.full_invalidations, vec![vol]);

    // Clearing dynamic stamps keeps static stamps intact and emits dirty rect for cleared footprint.
    world.clear_dynamic_stamps(vol);
    let pkt2 = world.drain_frame_packet(DVec3::new(0.0, 2.0, 8.0));
    assert_eq!(pkt2.stamps.len(), 1);
    assert_eq!(pkt2.dirty_rects.len(), 1);
}

#[test]
fn rvt_repeated_invalidate_all_rotates_all_tiles_without_starvation() {
    let cfg = RvtConfig {
        world_origin_xz: [0.0, 0.0],
        world_size_m: 512.0,
        virtual_resolution: 512,
        physical_tiles_per_row: 3, // 9 slots
        max_bakes_per_frame: 2,
    };
    let mut rvt = RuntimeVirtualTexture::new(0, cfg);
    rvt.begin_frame_bakes(1, 0);
    for tx in 0..4 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
    }
    rvt.begin_frame_bakes(2, 1);
    rvt.begin_frame_bakes(3, 2);
    assert_eq!(rvt.stats().pages_resident, 5);

    // Even when `invalidate_all` fires on every frame, oldest dirty_frame ages to front so
    // every resident tile gets rebaked within 2 frames (zero mip-0 starvation!).
    let mut seen = HashSet::new();
    for f in 4..=6 {
        rvt.invalidate_all(f);
        for job in rvt.begin_frame_bakes(f, f - 1) {
            seen.insert(job.key);
        }
    }
    assert_eq!(
        seen.len(),
        5,
        "all 5 resident tiles must rebake without starving fine mips"
    );
}

#[test]
fn static_addition_evicts_oldest_dynamic_stamp_and_preserves_other_volume_masks() {
    use crate::layout::rvt::MAX_STAMPS;

    let mut world = RvtWorld::new();
    let a = world.register_volume(RvtVolumeDesc::default());
    let b = world.register_volume(RvtVolumeDesc::default());
    let make = |x: u32| GpuRvtStamp::grass_trample(a, [x as f32, 0.0], [0.0, 1.0], 1.0, 0.5);
    for x in 0..MAX_STAMPS {
        world.add_dynamic_stamp(a, make(x));
    }
    world.drain_frame_packet(DVec3::ZERO);

    let mut shared = make(MAX_STAMPS);
    shared.meta[1] = 3.0;
    world.add_static_stamp(a, shared);
    let packet = world.drain_frame_packet(DVec3::ZERO);
    assert_eq!(packet.stamps.len(), MAX_STAMPS as usize);
    assert_eq!(packet.stamps[1], make(1));
    assert_eq!(packet.stamps.last(), Some(&make(MAX_STAMPS - 1)));
    assert_eq!(
        packet.dirty_rects,
        [
            (a, make(0).world_dirty_rect()),
            (a, shared.world_dirty_rect()),
            (b, shared.world_dirty_rect()),
        ]
    );

    world.clear_static_stamps(a);
    let packet = world.drain_frame_packet(DVec3::ZERO);
    assert_eq!(packet.dirty_rects, [(a, shared.world_dirty_rect())]);
    shared.meta[1] = 2.0;
    assert_eq!(packet.stamps[0], shared);
    world.clear_static_stamps(b);
    let packet = world.drain_frame_packet(DVec3::ZERO);
    assert_eq!(packet.stamps[0], make(1));
    assert_eq!(packet.dirty_rects, [(b, shared.world_dirty_rect())]);
}
