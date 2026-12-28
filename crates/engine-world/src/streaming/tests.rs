use super::*;

#[test]
fn altitude_expands_only_hlod_horizon_not_cell_residency() -> Result<()> {
    let mut cfg = StreamingConfig {
        chunk_size_m: 128.0,
        loading_range_m: 128.0,
        preload_margin_m: 64.0,
        hlod_horizon_m: 384.0,
        ring_hysteresis_m: 16.0,
        elevated_horizon: Some(ElevatedHorizon {
            start_y_m: 500.0,
            extra_radius_per_m: 4.0,
            max_radius_m: 900.0,
        }),
        ..Default::default()
    };
    cfg.validate()?;
    let ground = StreamSources::camera(DVec3::Y * 500.0);
    let climbing = StreamSources {
        predicted: DVec3::Y * 540.0,
        ..ground
    };
    assert_eq!(cfg.hlod_horizon(ground), 384.0);
    assert_eq!(cfg.hlod_horizon(climbing), 544.0);
    assert_eq!(
        cfg.hlod_horizon(StreamSources::camera(DVec3::Y * 99999.0)),
        900.0
    );
    let mut world = crate::World::new(cfg, 2)?;
    for i in 0..16 {
        world.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::X * i,
            ..Default::default()
        });
    }
    let a = world.stream_sync(ground)?;
    let b = world.stream_sync(climbing)?;
    assert_eq!(
        (b.activated_chunks, b.loaded_chunks),
        (a.activated_chunks, a.loaded_chunks)
    );
    assert!(b.hlod_horizon_m > a.hlod_horizon_m);
    cfg.elevated_horizon.as_mut().unwrap().max_radius_m = 200.0;
    assert!(cfg.validate().is_err());
    Ok(())
}

#[test]
fn slow_streaming_guard_detects_warning_and_flushes_blocking_collision_cells() -> Result<()> {
    let mut cfg = StreamingConfig {
        chunk_size_m: 128.0,
        loading_range_m: 256.0,
        preload_margin_m: 128.0,
        hlod_horizon_m: 768.0,
        max_transitions_per_frame: 1,
        max_spawns_per_frame: 2,
        slow_streaming: SlowStreamingPolicy::default(),
        ..Default::default()
    };
    let mut w = crate::World::new(cfg, 2)?;
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![
            EntitySpawnDesc {
                tags: engine_core::EntityTags::STATIC_COLLIDER
                    | engine_core::EntityTags::PHYSICS_CAPABLE,
                ..Default::default()
            };
            8
        ],
        ..Default::default()
    });

    let stats = w.stream_frame(StreamSources::camera(DVec3::new(64.0, 0.0, 64.0)))?;
    assert_eq!(stats.slow_streaming_state, SlowStreamingState::Blocking);
    assert_eq!(stats.blocking_flushes, 0);
    assert_eq!(stats.activated_chunks, 0);

    cfg.slow_streaming = SlowStreamingPolicy::strict();
    w.set_slow_streaming_policy(cfg.slow_streaming)?;
    let flushed = w.stream_frame(StreamSources::camera(DVec3::new(64.0, 0.0, 64.0)))?;
    assert_eq!(flushed.slow_streaming_state, SlowStreamingState::Blocking);
    assert_eq!(flushed.blocking_flushes, 1);
    assert_eq!(flushed.activated_chunks, 1);
    assert_eq!(flushed.total_entities, 8);
    Ok(())
}

#[test]
fn weighted_streaming_sources_drive_three_state_residency_and_priority() -> Result<()> {
    let mut w = crate::World::new(StreamingConfig::default(), 2)?;
    for x in [0, 20, -20] {
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::X * x,
            detail_entities: vec![EntitySpawnDesc::default()],
            ..Default::default()
        });
    }
    w.set_streaming_sources(&[
        StreamingSource {
            position: DVec3::new(20.0 * 128.0 + 64.0, 0.0, 64.0),
            forward: DVec3::X,
            priority: 0,
            radius_override_m: 160.0,
            sector_half_angle_rad: std::f32::consts::PI,
            target_state: ChunkResidency::Activated,
        },
        StreamingSource {
            position: DVec3::new(-20.0 * 128.0 + 64.0, 0.0, 64.0),
            forward: -DVec3::X,
            priority: 240,
            radius_override_m: 160.0,
            sector_half_angle_rad: std::f32::consts::PI,
            target_state: ChunkResidency::Loaded,
        },
    ])?;

    let stats = w.stream_sync(StreamSources::camera(DVec3::Z * 10000.0))?;
    assert_eq!(stats.activated_chunks, 1);
    assert_eq!(stats.loaded_chunks, 1);
    assert_eq!(
        w.chunk(IVec3::X * 20).unwrap().residency,
        ChunkResidency::Activated
    );
    assert_eq!(
        w.chunk(IVec3::X * -20).unwrap().residency,
        ChunkResidency::Loaded
    );
    assert!(w.chunk(IVec3::ZERO).is_none());
    Ok(())
}

#[test]
fn vertical_3d_streaming_isolates_stacked_floors_by_altitude() -> Result<()> {
    let cfg = StreamingConfig {
        chunk_size_m: 128.0,
        chunk_height_m: Some(32.0),
        loading_range_m: 40.0,
        preload_margin_m: 32.0,
        hlod_horizon_m: 256.0,
        ring_hysteresis_m: 4.0,
        ..Default::default()
    };
    let mut w = crate::World::new(cfg, 2)?;
    assert_eq!(
        w.chunk_coord_for_pos(DVec3::new(10.0, 70.0, 10.0)),
        IVec3::new(0, 2, 0)
    );
    assert_eq!(
        w.chunk_origin(IVec3::new(0, 2, 0)),
        DVec3::new(0.0, 64.0, 0.0)
    );
    for floor in [0, 2, 8] {
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::new(0, floor, 0),
            detail_entities: vec![EntitySpawnDesc {
                world_position: DVec3::new(64.0, floor as f64 * 32.0 + 16.0, 64.0),
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    let stats = w.stream_sync(StreamSources::camera(DVec3::new(64.0, 16.0, 64.0)))?;
    assert_eq!(stats.activated_chunks, 1);
    assert_eq!(stats.loaded_chunks, 1);
    assert_eq!(
        w.chunk(IVec3::new(0, 0, 0)).unwrap().residency,
        ChunkResidency::Activated
    );
    assert_eq!(
        w.chunk(IVec3::new(0, 2, 0)).unwrap().residency,
        ChunkResidency::Loaded
    );
    assert!(w.chunk(IVec3::new(0, 8, 0)).is_none());

    let e = w.spawn(EntitySpawnDesc::default())?;
    w.add_gameplay_tag(e, "Faction.Merchant.Caravan");
    assert!(w.has_gameplay_tag(e, "Faction"));
    assert!(w.has_gameplay_tag(e, "Faction.Merchant"));
    assert!(!w.has_gameplay_tag(e, "Faction.Guard"));
    assert!(w.remove_gameplay_tag(e, "Faction.Merchant.Caravan"));
    assert!(!w.has_gameplay_tag(e, "Faction"));
    Ok(())
}
