use super::*;

#[test]
fn out_of_domain_camera_cleans_cells_and_revisits_without_wrapping() {
    let mut sched = HiGenScheduler::new(HiGenConfig {
        tiers: vec![HiGenTier {
            grid_size_m: 32.0,
            generation_radius_m: 32.0,
            cleanup_radius_m: 48.0,
            max_cells_per_frame: 1,
            rules: vec![BiomeLayerRule {
                layer_id: 1,
                min_altitude: 0.0,
                max_altitude: 10.0,
                min_normal_y: 0.5,
                max_normal_y: 1.0,
                min_shore_dist: 0.0,
                competition_radius: 1.0,
                scale_range: [0.8, 1.2],
                candidates_per_chunk: 4,
            }],
            options: BiomeEvaluationOptions::default(),
        }],
        max_budget_ms: f32::MAX,
        ..Default::default()
    });
    let mut visit = |x| {
        sched.tick(
            DVec3::new(x, 0.0, 16.0),
            Vec3::X,
            |_, _| 5.0,
            |_, _| Vec3::Y,
            |_, _| 10.0,
            |_, _| false,
        )
    };
    let first = visit(16.0);
    let [HiGenDelta::Generated(initial)] = first.as_slice() else {
        panic!("expected one initial publication");
    };
    assert!(!initial.placements.is_empty());
    for sign in [-1.0, 1.0] {
        let far = visit(sign * 1.0e12);
        assert!(matches!(far.as_slice(), [HiGenDelta::Cleaned { key, .. }] if *key == initial.key));
        // A representable edge cell still evaluates its in-domain halo.
        let edge = visit(sign * 32.0 * 2_147_483_648.0);
        let [HiGenDelta::Generated(batch)] = edge.as_slice() else {
            panic!("expected an edge cell");
        };
        assert_eq!(batch.key.coord[0].signum(), sign as i32);
        let home = visit(16.0);
        let [
            HiGenDelta::Cleaned { key, .. },
            HiGenDelta::Generated(rebuilt),
        ] = home.as_slice()
        else {
            panic!("expected retirement before republishing the original cell");
        };
        assert_eq!(*key, batch.key);
        assert_eq!(rebuilt.key, initial.key);
        assert_eq!(rebuilt.page_tag, initial.page_tag);
        assert!(
            rebuilt
                .placements
                .iter()
                .zip(&initial.placements)
                .all(|(a, b)| {
                    a.position == b.position
                        && a.variant == b.variant
                        && a.yaw == b.yaw
                        && a.scale == b.scale
                })
        );
        assert_eq!(rebuilt.placements.len(), initial.placements.len());
    }
}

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

#[test]
fn reused_scratch_matches_fresh_chunk_evaluation_across_heterogeneous_tiers() {
    let base_rule = BiomeLayerRule {
        layer_id: 1,
        min_altitude: 0.0,
        max_altitude: 100.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 6.0,
        scale_range: [0.8, 1.3],
        candidates_per_chunk: 32,
    };
    let config = HiGenConfig {
        world_seed: 0xBEEF_CAFE,
        tiers: vec![
            HiGenTier {
                grid_size_m: 64.0,
                generation_radius_m: 64.0,
                cleanup_radius_m: 96.0,
                max_cells_per_frame: 4,
                rules: vec![
                    base_rule.clone(),
                    BiomeLayerRule {
                        layer_id: 2,
                        competition_radius: 2.0,
                        candidates_per_chunk: 48,
                        ..base_rule.clone()
                    },
                ],
                options: BiomeEvaluationOptions {
                    cross_layer_exclusion: true,
                    steepness_falloff: 0.2,
                },
            },
            HiGenTier {
                grid_size_m: 32.0,
                generation_radius_m: 32.0,
                cleanup_radius_m: 64.0,
                max_cells_per_frame: 4,
                rules: vec![
                    BiomeLayerRule {
                        layer_id: 3,
                        competition_radius: 0.0,
                        candidates_per_chunk: 16,
                        ..base_rule.clone()
                    },
                    BiomeLayerRule {
                        layer_id: 4,
                        competition_radius: 3.0,
                        candidates_per_chunk: 36,
                        ..base_rule
                    },
                ],
                options: BiomeEvaluationOptions {
                    cross_layer_exclusion: false,
                    steepness_falloff: 0.0,
                },
            },
        ],
        direction_weight: 0.5,
        max_budget_ms: f32::MAX,
    };
    let height = |x: f32, z: f32| 10.0 + (x * 0.05).sin() + (z * 0.05).cos();
    let normal = |_: f32, _: f32| Vec3::new(0.2, 0.9, 0.3).normalize();
    let shore = |_: f32, _: f32| 25.0;
    let exclude = |_: f32, _: f32| false;

    let samplers = SurfaceSamplers {
        height,
        normal,
        shore_dist: shore,
        exclude,
    };
    let mut sched = HiGenScheduler::new(config.clone());
    let deltas = sched.tick(
        DVec3::new(16.0, 0.0, 16.0),
        Vec3::X,
        height,
        normal,
        shore,
        exclude,
    );
    let mut seen_tiers = [false; 2];
    let mut total_placements = 0usize;
    for delta in deltas {
        let HiGenDelta::Generated(batch) = delta else {
            continue;
        };
        let tier_idx = batch.key.tier as usize;
        seen_tiers[tier_idx] = true;
        let tier = &config.tiers[tier_idx];
        let expected = crate::biome::evaluate_pcg_chunk_ex(
            &Scatter,
            PcgChunk {
                origin: batch.world_origin_xz,
                size: batch.grid_size_m,
                seed: tier_seed(config.world_seed, tier_idx),
            },
            &tier.rules,
            tier.options,
            &samplers,
        );
        assert_eq!(batch.placements.len(), expected.len());
        total_placements += expected.len();
        for (actual, expected) in batch.placements.iter().zip(&expected) {
            assert_eq!(actual.layer_id, expected.layer_id);
            assert_eq!(actual.variant, expected.variant);
            assert_eq!(actual.position.x.to_bits(), expected.position.x.to_bits());
            assert_eq!(actual.position.y.to_bits(), expected.position.y.to_bits());
            assert_eq!(actual.position.z.to_bits(), expected.position.z.to_bits());
            assert_eq!(actual.yaw.to_bits(), expected.yaw.to_bits());
            assert_eq!(actual.scale.to_bits(), expected.scale.to_bits());
        }
    }
    assert_eq!(seen_tiers, [true, true]);
    assert!(total_placements > 0);
}
