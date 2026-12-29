use super::*;

#[test]
fn higen_prioritizes_forward_cells_respects_budget_and_cleans_up_with_hysteresis() {
    let rule = BiomeLayerRule {
        layer_id: 1,
        min_altitude: -10.0,
        max_altitude: 100.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 4.0,
        scale_range: [0.9, 1.1],
        candidates_per_chunk: 36,
    };
    let mut sched = HiGenScheduler::new(HiGenConfig {
        world_seed: 42,
        tiers: vec![HiGenTier {
            grid_size_m: 64.0,
            generation_radius_m: 128.0,
            cleanup_radius_m: 192.0,
            max_cells_per_frame: 2,
            rules: vec![rule],
            options: BiomeEvaluationOptions::default(),
        }],
        direction_weight: 0.7,
        max_budget_ms: f32::MAX,
    });

    // Tick 1 facing +X: generates at most max_cells_per_frame (2) cells, prioritizing +X forward cells.
    let d1 = sched.tick(
        DVec3::new(32.0, 0.0, 32.0),
        Vec3::X,
        |_, _| 5.0,
        |_, _| Vec3::Y,
        |_, _| 20.0,
        |_, _| false,
    );
    assert_eq!(d1.len(), 2);
    let generated_coords: Vec<[i32; 2]> = d1
        .iter()
        .filter_map(|d| match d {
            HiGenDelta::Generated(b) => Some(b.key.coord),
            _ => None,
        })
        .collect();
    assert!(generated_coords.contains(&[0, 0]));
    assert!(
        generated_coords.contains(&[1, 0]),
        "forward +X cell [1,0] must outrank backward cell [-1,0]: got {generated_coords:?}"
    );

    // The original center is now 173 m away, beyond the 160 m generation band but still resident.
    let d_hyst = sched.tick(
        DVec3::new(205.0, 0.0, 32.0),
        Vec3::X,
        |_, _| 5.0,
        |_, _| Vec3::Y,
        |_, _| 20.0,
        |_, _| false,
    );
    assert!(
        d_hyst
            .iter()
            .all(|d| !matches!(d, HiGenDelta::Cleaned { .. })),
        "cells within cleanup hysteresis radius must not be cleaned"
    );

    // Teleport 2 km away: old cells are cleanly removed.
    let d_far = sched.tick(
        DVec3::new(2000.0, 0.0, 2000.0),
        Vec3::X,
        |_, _| 5.0,
        |_, _| Vec3::Y,
        |_, _| 20.0,
        |_, _| false,
    );
    let mut previous: Vec<_> = d1
        .iter()
        .chain(&d_hyst)
        .map(|delta| match delta {
            HiGenDelta::Generated(batch) => batch.key,
            HiGenDelta::Cleaned { .. } => unreachable!(),
        })
        .collect();
    previous.sort_unstable();
    assert_eq!(
        sched.last_stats().cleaned_this_frame as usize,
        previous.len()
    );
    for (delta, expected) in d_far.iter().zip(previous) {
        let HiGenDelta::Cleaned { key, page_tag } = delta else {
            panic!("old cells must be cleaned before replacements are mounted");
        };
        assert_eq!(*key, expected);
        assert_eq!(*page_tag, key.fast_geo_page_tag());
    }
}

#[test]
fn adjacent_higen_cells_preserve_cross_seam_poisson_spacing() {
    let radius = 4.5f32;
    let rule = BiomeLayerRule {
        layer_id: 1,
        min_altitude: 0.0,
        max_altitude: 100.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        scale_range: [1.0, 1.0],
        competition_radius: radius,
        candidates_per_chunk: 48,
    };
    let mut sched = HiGenScheduler::new(HiGenConfig {
        world_seed: 0x1234_5678,
        tiers: vec![HiGenTier {
            grid_size_m: 32.0,
            generation_radius_m: 64.0,
            cleanup_radius_m: 96.0,
            max_cells_per_frame: 16,
            rules: vec![rule],
            options: BiomeEvaluationOptions::default(),
        }],
        direction_weight: 0.0,
        max_budget_ms: f32::MAX,
    });
    let deltas = sched.tick(
        DVec3::new(16.0, 0.0, 16.0),
        Vec3::X,
        |_, _| 5.0,
        |_, _| Vec3::Y,
        |_, _| 20.0,
        |_, _| false,
    );
    let pts: Vec<Vec3> = deltas
        .into_iter()
        .filter_map(|d| match d {
            HiGenDelta::Generated(b) => Some(b.placements),
            HiGenDelta::Cleaned { .. } => None,
        })
        .flatten()
        .map(|p| p.position)
        .collect();
    assert!(pts.len() >= 20);
    let min_d2 = (radius - 1e-3).powi(2);
    for i in 0..pts.len() {
        for j in (i + 1)..pts.len() {
            let d2 = (pts[i].x - pts[j].x).powi(2) + (pts[i].z - pts[j].z).powi(2);
            assert!(
                d2 >= min_d2,
                "cross-seam Poisson violation: dist={} < {}",
                d2.sqrt(),
                radius
            );
        }
    }
}

#[test]
#[should_panic(expected = "at most 16 tiers")]
fn rejects_tier_aliasing_before_mounting_any_pages() {
    let tier = HiGenTier {
        grid_size_m: 32.0,
        generation_radius_m: 64.0,
        cleanup_radius_m: 96.0,
        max_cells_per_frame: 1,
        rules: Vec::new(),
        options: BiomeEvaluationOptions::default(),
    };
    HiGenScheduler::new(HiGenConfig {
        tiers: vec![tier; 17],
        ..HiGenConfig::default()
    });
}
