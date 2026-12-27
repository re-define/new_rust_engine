use super::*;
use crate::{StreamSources, StreamView, StreamingConfig};
fn config() -> RepresentationConfig {
    RepresentationConfig {
        leaf_m: 35.,
        levels: 3,
        aggregate_m: 40.,
        hysteresis_m: 8.,
        prewarm_m: 20.,
        max_error_px: 2.,
        warmup_frames: 5,
    }
}
fn leaf(i: u32) -> RepresentationNode {
    RepresentationNode {
        min: DVec3::ZERO,
        max: DVec3::Y,
        level: 0,
        horizon: true,
        error_m: 0.,
        original: i..i + 1,
        aggregate: i + 1..i + 2,
        children: Vec::new(),
    }
}
fn select(index: &mut RepresentationIndex, x: f64, height: u32) -> &RepresentationSelection {
    let view = StreamView::new(-DVec3::X, std::f32::consts::FRAC_PI_2, 1.).with_height(height);
    let cfg = StreamingConfig {
        hlod_horizon_m: 400.,
        ..Default::default()
    };
    index.resolve(
        &cfg.plan(StreamSources::camera(DVec3::X * x), view),
        Some(0.016),
    );
    &index.selection
}

#[test]
fn exclusive_cut_warms_next_level_and_holds_the_previous_side_in_the_band() -> Result<()> {
    let mut parent = leaf(4);
    parent.original = 0..0;
    parent.aggregate = 4..5;
    parent.level = 1;
    parent.children = vec![0, 1];
    let mut index = RepresentationIndex::new(config(), vec![leaf(0), leaf(2), parent], 5)?;
    let near = select(&mut index, 37., 720);
    assert_eq!(near.visible, [0, 2]);
    assert_eq!(near.prewarm, [1, 3]);
    assert_eq!(select(&mut index, 46., 720).visible, [0, 2]);
    assert_eq!(select(&mut index, 49., 720).visible, [1, 3]);
    assert_eq!(select(&mut index, 41., 720).visible, [1, 3]);
    let mid = select(&mut index, 74., 720);
    assert_eq!(mid.visible, [1, 3]);
    assert_eq!(mid.prewarm, [4]);
    let far = select(&mut index, 90., 720);
    assert_eq!(far.visible, [4]);
    assert_eq!(far.prewarm, [1, 3]);
    assert_eq!(far.stats.switches, 1);
    assert_eq!(select(&mut index, 84., 720).visible, [4]);
    assert_eq!(select(&mut index, 39., 720).visible, [0, 2]);
    let outside = select(&mut index, 500., 720);
    assert!(outside.visible.is_empty() && outside.prewarm.is_empty());
    Ok(())
}
#[test]
fn sparse_forest_visits_local_roots_and_retires_previous_view_after_a_turn() -> Result<()> {
    let count = 65_536;
    let nodes = (0..count)
        .map(|i| {
            let mut l = leaf(i * 2);
            l.min.x = (f64::from(i) - 32_768.) * 100.;
            l.max.x = l.min.x;
            l
        })
        .collect();
    let mut index = RepresentationIndex::new(config(), nodes, count * 2)?;
    let cfg = StreamingConfig {
        loading_range_m: 32.,
        preload_margin_m: 16.,
        hlod_horizon_m: 82.,
        ring_hysteresis_m: 2.,
        view_coverage: Some(crate::ViewCoverage {
            detail_ahead_m: 0.,
            hlod_ahead_m: 0.,
            prediction_limit_m: 50.,
            retention_s: 0.4,
        }),
        ..Default::default()
    };
    let start = cfg.plan(StreamSources::camera(DVec3::ZERO), StreamView::default());
    index.resolve(&start, None);
    assert_eq!(index.selection.visible, [count]);
    assert_eq!(index.selection.prewarm, [count - 1, count + 3]);
    assert!(index.selection.stats.visited <= 32);
    let far = cfg.plan(
        StreamSources {
            predicted: DVec3::X * 50_030.,
            ..StreamSources::camera(DVec3::X * 50_000.)
        },
        StreamView::default(),
    );
    index.resolve(&far, Some(0.1));
    assert_eq!(index.selection.visible, [count, count + 1000, count + 1003]);
    assert!(index.selection.stats.visited <= 64);
    index.resolve(&far, Some(0.32));
    assert_eq!(index.selection.visible, [count + 1000, count + 1003]);
    index.resolve(&start, None);
    assert_eq!(index.selection.visible, [count]);
    assert!(index.selection.stats.visited <= 32);
    Ok(())
}

#[test]
fn a_split_prewarm_band_includes_the_retained_outer_child() -> Result<()> {
    let mut outer = leaf(2);
    outer.min.x = -70.;
    outer.max.x = -70.;
    let mut parent = leaf(4);
    parent.min.x = -70.;
    parent.level = 1;
    parent.original = 0..0;
    parent.aggregate = 4..5;
    parent.children = vec![0, 1];
    let mut index = RepresentationIndex::new(config(), vec![leaf(0), outer, parent], 5)?;
    let cfg = StreamingConfig {
        loading_range_m: 32.,
        preload_margin_m: 16.,
        hlod_horizon_m: 120.,
        ring_hysteresis_m: 2.,
        view_coverage: Some(crate::ViewCoverage {
            detail_ahead_m: 0.,
            hlod_ahead_m: 0.,
            prediction_limit_m: 50.,
            retention_s: 0.5,
        }),
        ..Default::default()
    };
    let plan = |x| cfg.plan(StreamSources::camera(DVec3::X * x), StreamView::default());
    index.resolve(&plan(110.), None);
    assert_eq!(index.selection.visible, [4]);
    // The parent splits at 80 m. Its second child is still 140 m away,
    // outside demand but just inside the 20 m prewarm band.
    index.resolve(&plan(70.), Some(0.016));
    assert_eq!(index.selection.visible, [1, 2]);
    assert_eq!(index.selection.prewarm, [4, 3]);
    index.resolve(&plan(50.), Some(0.016));
    assert_eq!(index.selection.visible, [1, 3]);
    Ok(())
}

#[test]
fn a_retiring_subtree_obeys_the_new_lens_without_dropping_its_leaves() -> Result<()> {
    let mut parent = leaf(4);
    parent.level = 1;
    parent.error_m = 0.25;
    parent.original = 0..0;
    parent.aggregate = 4..5;
    parent.children = vec![0, 1];
    let mut index = RepresentationIndex::new(config(), vec![leaf(0), leaf(2), parent], 5)?;
    let cfg = StreamingConfig {
        loading_range_m: 32.,
        preload_margin_m: 16.,
        hlod_horizon_m: 82.,
        ring_hysteresis_m: 2.,
        view_coverage: Some(crate::ViewCoverage {
            detail_ahead_m: 0.,
            hlod_ahead_m: 120.,
            prediction_limit_m: 50.,
            retention_s: 0.5,
        }),
        ..Default::default()
    };
    let plan = |dir, height| {
        cfg.plan(
            StreamSources::camera(DVec3::X * 110.),
            StreamView::new(dir, std::f32::consts::FRAC_PI_2, 1.).with_height(height),
        )
    };
    index.resolve(&plan(-DVec3::X, 720), None);
    assert_eq!(index.selection.visible, [4]);
    index.resolve(&plan(DVec3::X, 720), Some(0.125));
    assert_eq!(index.selection.visible, [4]);
    // At 2160p the same parent would project 2.45 pixels (>2).
    index.resolve(&plan(DVec3::X, 2160), Some(0.125));
    assert_eq!(index.selection.visible, [0, 2]);
    assert_eq!(index.selection.stats.switches, 1);
    for remaining in [true, false] {
        index.resolve(&plan(DVec3::X, 720), Some(0.125));
        assert_eq!(index.selection.visible.len(), if remaining { 2 } else { 0 });
    }
    Ok(())
}

#[test]
fn screen_error_can_override_distance_and_an_invalid_tree_cannot_publish() -> Result<()> {
    let mut l = leaf(0);
    l.error_m = 0.25;
    let mut index = RepresentationIndex::new(config(), vec![l.clone()], 2)?;
    assert_eq!(select(&mut index, 96., 720).visible, [1]);
    assert_eq!(select(&mut index, 96., 2160).visible, [0]);
    assert!(RepresentationIndex::new(config(), vec![l.clone(), l.clone()], 2).is_err());
    l.children = vec![0];
    l.original = 0..0;
    assert!(RepresentationIndex::new(config(), vec![l], 2).is_err());
    Ok(())
}

#[test]
fn residency_warmup_gate_holds_previous_cut_until_gpu_ready_or_warmup_expires() -> Result<()> {
    let mut cfg = config();
    cfg.warmup_frames = 3;
    let mut index = RepresentationIndex::new(cfg, vec![leaf(0)], 2)?;

    // Initial cut at near distance (page 0 visible); report page 0 resident, page 1 NOT yet resident.
    index.report_pages_resident(&[0]);
    let near_cfg = StreamingConfig {
        hlod_horizon_m: 400.,
        ..Default::default()
    };
    let view = StreamView::new(-DVec3::X, std::f32::consts::FRAC_PI_2, 1.).with_height(720);
    let plan = |x| near_cfg.plan(StreamSources::camera(DVec3::X * x), view);

    // Camera cut (dt = None) initializes immediately to original page 0.
    index.resolve(&plan(30.), None);
    assert_eq!(index.selection.visible, [0]);

    // Move past aggregate threshold (49 m): target page 1 is not resident -> held for warmup!
    index.resolve(&plan(49.), Some(0.016));
    assert_eq!(index.selection.visible, [0]);
    assert!(index.selection.prewarm.contains(&1));
    assert_eq!(index.selection.stats.warmup_held, 1);

    // Frame 2 still not resident -> still held on previous cut [0].
    index.resolve(&plan(49.), Some(0.016));
    assert_eq!(index.selection.visible, [0]);
    assert_eq!(index.selection.stats.warmup_held, 1);

    // GPU confirms page 1 resident -> switches cleanly on the very next frame!
    index.report_pages_resident(&[0, 1]);
    index.resolve(&plan(49.), Some(0.016));
    assert_eq!(index.selection.visible, [1]);
    assert_eq!(index.selection.stats.warmup_held, 0);
    assert_eq!(index.selection.stats.switches, 1);

    // Now move back close while page 0 is evicted: holds for exactly warmup_frames (3), then cuts over to prevent deadlock.
    index.report_pages_resident(&[1]);
    for _ in 0..3 {
        index.resolve(&plan(30.), Some(0.016));
        assert_eq!(index.selection.visible, [1]);
        assert_eq!(index.selection.stats.warmup_held, 1);
    }
    // 4th frame exceeds warmup_frames = 3 -> switches cleanly!
    index.resolve(&plan(30.), Some(0.016));
    assert_eq!(index.selection.visible, [0]);
    assert_eq!(index.selection.stats.switches, 1);

    // Camera cut (dt = None) ALWAYS bypasses warmup gate immediately.
    index.report_pages_resident(&[]);
    index.resolve(&plan(60.), None);
    assert_eq!(index.selection.visible, [1]);

    // Interruption auto-reset: interrupt warmup midway and verify the 3-frame countdown restarts,
    // and verify UE 5.10 screen-pixel & VT prewarm request sizing is emitted.
    index.report_pages_resident(&[1]);
    index.resolve(&plan(30.), Some(0.016)); // held #1
    assert_eq!(index.selection.visible, [1]);
    assert!(
        index
            .selection
            .prewarm_requests
            .iter()
            .any(|r| r.page_id == 0
                && r.screen_pixels > 0.0
                && r.vt_requested_pixels >= r.screen_pixels)
    );
    // Camera retreats back past threshold -> interrupts Detail warmup!
    index.resolve(&plan(60.), Some(0.016));
    assert_eq!(index.selection.visible, [1]);
    // Approaching again must get a full fresh 3-frame warmup countdown!
    for _ in 0..3 {
        index.resolve(&plan(30.), Some(0.016));
        assert_eq!(index.selection.visible, [1]);
    }
    index.resolve(&plan(30.), Some(0.016));
    assert_eq!(index.selection.visible, [0]);

    // World Partition 3-state coordination: if an overlapping detail cell is unready (Loaded/Unloaded),
    // HLOD stays visible even when camera approaches!
    index.report_pages_resident(&[0, 1]);
    index.resolve(&plan(60.), None);
    assert_eq!(index.selection.visible, [1]);
    index.resolve_with_cells(&plan(30.), Some(0.016), |_, _| true);
    assert_eq!(index.selection.visible, [1]);
    assert_eq!(index.selection.stats.warmup_held, 1);
    index.resolve_with_cells(&plan(30.), Some(0.016), |_, _| false);
    assert_eq!(index.selection.visible, [0]);
    Ok(())
}
