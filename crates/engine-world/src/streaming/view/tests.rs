use super::*;
use ChunkResidency::*;

fn config() -> StreamingConfig {
    StreamingConfig {
        chunk_size_m: 128.,
        loading_range_m: 128.,
        preload_margin_m: 128.,
        hlod_horizon_m: 512.,
        ring_hysteresis_m: 16.,
        view_coverage: Some(ViewCoverage {
            detail_ahead_m: 128.,
            hlod_ahead_m: 128.,
            prediction_limit_m: 64.,
            retention_s: 0.4,
        }),
        ..Default::default()
    }
}

fn lens(direction: DVec3) -> StreamView {
    StreamView::new(direction, 54_f32.to_radians(), 16. / 9.)
}

#[test]
fn overhead_view_covers_all_azimuths_in_three_states() {
    let sources = StreamSources::camera(DVec3::new(64., 86., 64.));
    for axis in [DVec3::Y, -DVec3::Y, DVec3::new(0.01, -1., 0.)] {
        let plan = config().plan(sources, lens(axis));
        for dir in [IVec3::X, IVec3::NEG_X, IVec3::Z, IVec3::NEG_Z] {
            assert_eq!(plan.target(dir * 2, Unloaded, &[]), Activated);
            assert_eq!(plan.target(dir * 3, Unloaded, &[]), Loaded);
            assert_eq!(plan.target(dir * 4, Unloaded, &[]), Unloaded);
        }
    }
}

#[test]
fn pitching_over_a_visible_cell_never_drops_coverage_at_the_pole() {
    let mut previous = 0.;
    for i in 0..=900 {
        let (s, c) = (i as f64 * 0.1).to_radians().sin_cos();
        let view = lens(DVec3::new(c, -s, 0.));
        let gain = view.gain(-DVec2::X, DVec2::ZERO, 1.);
        assert!(gain >= previous && gain - previous < 0.02);
        previous = gain;
    }
    assert_eq!(previous, 1.);
}

#[test]
fn a_wide_parent_off_axis_cannot_reject_an_in_view_descendant() {
    let plan = config().plan(StreamSources::camera(DVec3::ZERO), lens(DVec3::X));
    let parent =
        plan.representation_reach(DVec2::new(560., 260.), DVec2::new(64., 260.), true, false);
    assert!(parent >= 0.);
    for z in [0., 50., 100., 260., 520.] {
        let child = plan.representation_reach(DVec2::new(550., z), DVec2::ZERO, true, false);
        assert!(parent >= child);
    }
}

#[test]
fn forward_cell_gets_higher_velocity_angle_priority_than_rear_cell() {
    let cfg = StreamingConfig::default();
    let src = StreamSources {
        authority: DVec3::ZERO,
        view: DVec3::ZERO,
        predicted: DVec3::X * 32.0,
    };
    let plan = cfg.plan(src, lens(DVec3::X));
    let front = plan.demand(IVec3::new(2, 0, 0), Unloaded, &[]);
    let rear = plan.demand(IVec3::new(-3, 0, 0), Unloaded, &[]);
    assert!(front.sort_priority < rear.sort_priority);
}

#[test]
fn stationary_stream_recomputes_after_lens_changes_and_unquantized_rotation() -> anyhow::Result<()>
{
    let cfg = StreamingConfig {
        rotation_quantization_deg: 0.,
        ..config()
    };
    let mut world = crate::World::new(cfg, 1)?;
    let src = StreamSources::camera(DVec3::ZERO);
    let first = lens(DVec3::X);
    world.stream_sync_view(src, first, None)?;
    let mut step = |view| world.stream_frame_view(src, view, 1, Some(0.016));
    assert_eq!(step(first)?.skipped_updates, 1);
    for view in [
        StreamView::new(DVec3::X, 54_f32.to_radians(), 1.0),
        StreamView::new(DVec3::X, 90_f32.to_radians(), 1.0),
        StreamView::new(DVec3::NEG_Z, 90_f32.to_radians(), 1.0),
    ] {
        assert_eq!(step(view)?.skipped_updates, 0);
        assert_eq!(step(view)?.skipped_updates, 1);
    }
    Ok(())
}

#[test]
fn turning_away_ticks_retention_until_a_stationary_view_can_skip() -> anyhow::Result<()> {
    let mut world = crate::World::new(config(), 1)?;
    let src = StreamSources::camera(DVec3::new(64., 0., 64.));
    for x in [-2, 2] {
        world.register_chunk_blueprint(crate::ChunkBlueprint {
            coord: IVec3::X * x,
            ..Default::default()
        });
    }
    let start = world.stream_sync_view(src, lens(DVec3::X), None)?;
    assert_eq!((start.activated_chunks, start.loaded_chunks), (1, 1));
    let mut step = |frame| world.stream_frame_view(src, lens(-DVec3::X), frame, Some(0.15));
    for frame in 1..=2 {
        let held = step(frame)?;
        assert_eq!((held.skipped_updates, held.activated_chunks), (0, 2));
    }
    let expired = step(3)?;
    assert_eq!(
        (
            expired.skipped_updates,
            expired.activated_chunks,
            expired.loaded_chunks
        ),
        (0, 1, 1)
    );
    assert_eq!(step(4)?.skipped_updates, 1);
    Ok(())
}

#[test]
fn quantized_hash_ignores_sub_threshold_jitter_and_detects_real_motion() {
    let cfg = StreamingConfig::default();
    let p0 = cfg.plan(
        StreamSources::camera(DVec3::new(1.0, 0.0, 1.0)),
        lens(DVec3::X),
    );
    let p1 = cfg.plan(
        StreamSources::camera(DVec3::new(2.5, 0.0, 2.5)),
        lens(DVec3::X),
    );
    let p2 = cfg.plan(
        StreamSources::camera(DVec3::new(6.0, 0.0, 1.0)),
        lens(DVec3::X),
    );
    assert_eq!(
        p0.quantized_hash(&[], &[], &[], 1),
        p1.quantized_hash(&[], &[], &[], 1)
    );
    assert_ne!(
        p0.quantized_hash(&[], &[], &[], 1),
        p2.quantized_hash(&[], &[], &[], 1)
    );

    let sector_east = StreamingSource {
        position: DVec3::ZERO,
        forward: DVec3::X,
        priority: 10,
        radius_override_m: 128.0,
        sector_half_angle_rad: std::f32::consts::FRAC_PI_4,
        target_state: Activated,
    };
    let sector_north = StreamingSource {
        forward: DVec3::Z,
        ..sector_east
    };
    let sector_wide = StreamingSource {
        sector_half_angle_rad: std::f32::consts::FRAC_PI_2,
        ..sector_east
    };
    assert_ne!(
        p0.quantized_hash(&[], &[sector_east], &[], 1),
        p0.quantized_hash(&[], &[sector_north], &[], 1),
        "rotating a sector streaming source in place must invalidate quantized_hash"
    );
    assert_ne!(
        p0.quantized_hash(&[], &[sector_east], &[], 1),
        p0.quantized_hash(&[], &[sector_wide], &[], 1),
        "changing sector_half_angle_rad must invalidate quantized_hash"
    );
    assert_eq!(
        p0.quantized_hash(&[], &[sector_east], &[sector_north], 1),
        p0.quantized_hash(&[], &[sector_east, sector_north], &[], 1),
    );
}
