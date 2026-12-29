use super::*;
use glam::DVec3;
use std::collections::HashSet;

#[test]
fn rvt_ancestor_fallback_dirty_invalidation_and_lru_eviction() {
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
        GpuRvtStamp::color_decal(
            vol,
            [0.0, 0.0],
            [1.0, 0.0],
            4.0,
            2.0,
            0.7,
            0.5,
            [0.35, 0.25, 0.14],
            0.9,
        ),
    );
    world.add_dynamic_stamp(
        vol,
        GpuRvtStamp::snow_footprint(vol, [1.5, 2.0], [0.0, 1.0], 0.38, 0.25, 0.30, 0.12, 0.62),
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
fn invalidate_world_rect_evicts_stale_tile_from_lru_cleanly() {
    let cfg = RvtConfig {
        world_origin_xz: [0.0, 0.0],
        world_size_m: 512.0,
        virtual_resolution: 512,
        physical_tiles_per_row: 2, // 4 slots total: 1 pinned root + 3 non-root
        max_bakes_per_frame: 4,
    };
    let mut rvt = RuntimeVirtualTexture::new(0, cfg);
    rvt.begin_frame_bakes(1, 0);
    // Install 3 fine tiles at frame 2 so pool is full.
    for tx in 0..3 {
        rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
    }
    rvt.begin_frame_bakes(2, 1);
    assert_eq!(rvt.stats().pages_resident, 4);

    // Advance well past RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES and invalidate tile (0,0,0) -> evicted!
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

    // Re-request a different tile at mip 0 -> must cleanly reuse the freed slot (plus rebake
    // the pinned root marked dirty by the rect) without leaving stale keys inside the LRU!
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
