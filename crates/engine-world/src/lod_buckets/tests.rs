use super::*;

#[test]
fn bucket_scheduler_enforces_strict_tier_caps_and_visible_priority() {
    let cfg = LodBucketConfig {
        base_visible_dist: [0.0, 50.0, 120.0, 250.0],
        base_off_frustum_dist: [0.0, 50.0, 120.0, 250.0],
        lod_max_count: [16, 32, 64, u32::MAX],
        buffer_hysteresis_pct: 10.0,
        ..Default::default()
    };
    let mut sched = LodBucketScheduler::new(cfg);
    let viewer = LodViewer::from_fov(DVec3::ZERO, Vec3::Z, 45_f32.to_radians());

    let mut inputs = Vec::new();
    for i in 0..40u32 {
        inputs.push(LodEntityInput {
            entity: EntityId::new(i, 1),
            position: DVec3::new(0.0, 0.0, 5.0 + i as f64),
            radius: 0.5,
        });
        inputs.push(LodEntityInput {
            entity: EntityId::new(100 + i, 1),
            position: DVec3::new(0.0, 0.0, -(5.0 + i as f64)),
            radius: 0.5,
        });
    }

    let stats = sched.update(&[viewer], &inputs, 1.0 / 60.0);
    assert_eq!(stats.total_entities, 80);
    assert!(stats.counts[LodTier::High.index()] <= 16);
    assert!(stats.counts[LodTier::Medium.index()] <= 32);
    assert!(stats.effective_visible_dist[1] < 50.0);

    assert_eq!(
        sched.state(EntityId::new(0, 1)).unwrap().tier,
        LodTier::High
    );
    assert_ne!(
        sched.state(EntityId::new(100, 1)).unwrap().tier,
        LodTier::High
    );
}

#[test]
fn hysteresis_prevents_boundary_oscillation_and_staggering_spreads_ticks() {
    let cfg = LodBucketConfig {
        base_visible_dist: [0.0, 40.0, 100.0, 200.0],
        lod_max_count: [100, 100, 100, u32::MAX],
        buffer_hysteresis_pct: 10.0,
        tick_intervals_s: [0.0, 0.1, 0.2, 0.5],
        tick_jitter_fraction: 0.10,
        ..Default::default()
    };
    let mut sched = LodBucketScheduler::new(cfg);
    let viewer = LodViewer::omnidirectional(DVec3::ZERO);
    let e = EntityId::new(1, 1);

    sched.update(
        &[viewer],
        &[LodEntityInput {
            entity: e,
            position: DVec3::Z * 45.0,
            radius: 0.5,
        }],
        0.016,
    );
    assert_eq!(sched.state(e).unwrap().tier, LodTier::Medium);

    sched.update(
        &[viewer],
        &[LodEntityInput {
            entity: e,
            position: DVec3::Z * 38.0,
            radius: 0.5,
        }],
        0.016,
    );
    assert_eq!(sched.state(e).unwrap().tier, LodTier::Medium);

    sched.update(
        &[viewer],
        &[LodEntityInput {
            entity: e,
            position: DVec3::Z * 35.0,
            radius: 0.5,
        }],
        0.016,
    );
    assert_eq!(sched.state(e).unwrap().tier, LodTier::High);

    let crowd: Vec<_> = (0..100u32)
        .map(|i| LodEntityInput {
            entity: EntityId::new(500 + i, 1),
            position: DVec3::new(60.0, 0.0, i as f64 * 0.1),
            radius: 0.5,
        })
        .collect();
    let mut max_frame_ticks = 0u32;
    let mut total_ticks = 0u32;
    for _ in 0..30 {
        let s = sched.update(&[viewer], &crowd, 1.0 / 60.0);
        max_frame_ticks = max_frame_ticks.max(s.ticked_this_frame);
        total_ticks += s.ticked_this_frame;
    }
    assert!(
        max_frame_ticks < 45,
        "staggering should prevent all 100 entities ticking on one frame (max={max_frame_ticks})"
    );
    assert!(
        total_ticks >= 350,
        "expected ~500 ticks over 0.5s at 10Hz, got {total_ticks}"
    );
}
