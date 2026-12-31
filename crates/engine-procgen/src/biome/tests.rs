use super::*;

#[test]
fn sparse_chunks_size_the_grid_by_candidates_and_keep_cross_layer_order() {
    let trees = BiomeLayerRule {
        layer_id: 1,
        min_altitude: 0.0,
        max_altitude: 10.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 1.0,
        scale_range: [0.8, 1.2],
        candidates_per_chunk: 4,
    };
    let shrubs = BiomeLayerRule {
        layer_id: 2,
        competition_radius: 0.5,
        candidates_per_chunk: 36,
        ..trees.clone()
    };
    let rules = [trees, shrubs];
    let mut scratch = BiomeEvalScratch::default();
    for shared in [true, false, true] {
        let out = scratch.evaluate(
            &Grid,
            PcgChunk {
                origin: [-128.0, 128.0],
                size: 128.0,
                seed: 42,
            },
            &rules,
            BiomeEvaluationOptions {
                cross_layer_exclusion: shared,
                ..Default::default()
            },
            &SurfaceSamplers {
                height: |_, _| 5.0,
                normal: |_, _| Vec3::Y,
                shore_dist: |_, _| 10.0,
                exclude: |_, _| false,
            },
        );
        // The 2x2 trees coincide with four of the 6x6 shrubs. The other shrubs
        // keep their original indices even when a coarser grid shares buckets.
        let expected = (0..4).map(|k| (1, k)).chain(
            (0..36)
                .filter(|k| !shared || ![7, 10, 25, 28].contains(k))
                .map(|k| (2, k)),
        );
        assert!(out.iter().map(|p| (p.layer_id, p.variant)).eq(expected));
        let candidates = 9 * rules.iter().map(|r| r.candidates_per_chunk).sum::<usize>();
        assert!(
            scratch.grid.heads.len() <= 5 * candidates,
            "{} bucket heads for at most {candidates} candidates",
            scratch.grid.heads.len()
        );
    }
}

#[test]
fn patterns_keep_terrain_constraints_and_world_seed() {
    let rule = BiomeLayerRule {
        layer_id: 7,
        min_altitude: 0.0,
        max_altitude: 1.0,
        min_normal_y: 0.8,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 0.0,
        scale_range: [1.0, 1.0],
        candidates_per_chunk: 4,
    };
    let scatter = |pattern: &dyn PointPattern, seed| {
        evaluate_pcg_chunk(
            pattern,
            PcgChunk {
                origin: [-5., -5.],
                size: 10.,
                seed,
            },
            std::slice::from_ref(&rule),
            |_, _| 0.,
            |_, _| Vec3::Y,
            |_, _| 1.,
            |x, _| x < 0.,
        )
        .into_iter()
        .map(|p| p.position)
        .collect::<Vec<_>>()
    };
    assert_eq!(
        scatter(&Grid, 1),
        [Vec3::new(2.5, 0., -2.5), Vec3::new(2.5, 0., 2.5)]
    );
    assert_eq!(scatter(&Scatter, 5), scatter(&Scatter, 5));
    assert_ne!(scatter(&Scatter, 5), scatter(&Scatter, 6));
}

#[test]
fn halo_neighbor_sampling_eliminates_border_dead_zone_without_cross_seam_overlaps() {
    let rule = BiomeLayerRule {
        layer_id: 1,
        min_altitude: 0.0,
        max_altitude: 100.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 4.0,
        scale_range: [1.0, 1.0],
        candidates_per_chunk: 256,
    };
    let mut all = Vec::new();
    for cz in 0..2 {
        for cx in 0..2 {
            let chunk_pts = evaluate_pcg_chunk(
                &Scatter,
                PcgChunk {
                    origin: [cx as f32 * 32.0, cz as f32 * 32.0],
                    size: 32.0,
                    seed: 42,
                },
                std::slice::from_ref(&rule),
                |_, _| 10.0,
                |_, _| Vec3::Y,
                |_, _| 50.0,
                |_, _| false,
            );
            all.extend(chunk_pts);
        }
    }
    assert!(
        all.iter()
            .any(|p| (p.position.x - 32.0).abs() < 1.0 || (p.position.z - 32.0).abs() < 1.0),
        "expected seamless placements inside former 1.0 m chunk-border corridor"
    );
    for i in 0..all.len() {
        for j in (i + 1)..all.len() {
            let d2 = (all[i].position.x - all[j].position.x).powi(2)
                + (all[i].position.z - all[j].position.z).powi(2);
            assert!(
                d2 >= 4.0 * 4.0 - 1e-3,
                "cross-chunk seam Poisson overlap violated: dist = {}",
                d2.sqrt()
            );
        }
    }
}

#[test]
fn cross_layer_hash_exclusion_and_steepness_density_work() {
    let canopy = BiomeLayerRule {
        layer_id: 1,
        min_altitude: 0.0,
        max_altitude: 100.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 8.0,
        scale_range: [1.0, 1.0],
        candidates_per_chunk: 64,
    };
    let shrub = BiomeLayerRule {
        layer_id: 2,
        competition_radius: 2.0,
        candidates_per_chunk: 256,
        ..canopy.clone()
    };
    let out = evaluate_pcg_chunk_ex(
        &Scatter,
        PcgChunk {
            origin: [0.0, 0.0],
            size: 128.0,
            seed: 123,
        },
        &[canopy, shrub],
        BiomeEvaluationOptions {
            cross_layer_exclusion: true,
            steepness_falloff: 0.25,
        },
        &SurfaceSamplers {
            height: |_, _| 10.0,
            normal: |_, _| Vec3::new(0.0, 0.85, 0.5268).normalize(),
            shore_dist: |_, _| 50.0,
            exclude: |_, _| false,
        },
    );
    let trees: Vec<_> = out.iter().filter(|p| p.layer_id == 1).collect();
    let shrubs: Vec<_> = out.iter().filter(|p| p.layer_id == 2).collect();
    assert!(!trees.is_empty() && !shrubs.is_empty());
    for t in &trees {
        for s in &shrubs {
            let d2 = (t.position.x - s.position.x).powi(2) + (t.position.z - s.position.z).powi(2);
            assert!(
                d2 >= 8.0 * 8.0 - 1e-3,
                "cross-layer exclusion violated: dist = {}",
                d2.sqrt()
            );
        }
    }
}

#[test]
fn cross_layer_exclusion_respects_later_radius_even_if_first_is_zero() {
    let first = BiomeLayerRule {
        layer_id: 1,
        min_altitude: 0.0,
        max_altitude: 10.0,
        min_normal_y: 0.5,
        max_normal_y: 1.0,
        min_shore_dist: 0.0,
        competition_radius: 0.0,
        scale_range: [1.0, 1.0],
        candidates_per_chunk: 4,
    };
    let second = BiomeLayerRule {
        layer_id: 2,
        competition_radius: 2.0,
        ..first.clone()
    };
    let rules = [first, second];
    let evaluate = |cross_layer_exclusion| {
        evaluate_pcg_chunk_ex(
            &Grid,
            PcgChunk {
                origin: [0.0; 2],
                size: 32.0,
                seed: 123,
            },
            &rules,
            BiomeEvaluationOptions {
                cross_layer_exclusion,
                steepness_falloff: 0.0,
            },
            &SurfaceSamplers {
                height: |_, _| 5.0,
                normal: |_, _| Vec3::Y,
                shore_dist: |_, _| 10.0,
                exclude: |_, _| false,
            },
        )
    };
    assert_eq!(evaluate(false).len(), 8);
    let shared = evaluate(true);
    assert_eq!(shared.len(), 4);
    assert!(shared.iter().all(|p| p.layer_id == 1));
}
