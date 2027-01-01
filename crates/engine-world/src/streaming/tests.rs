use super::*;

#[test]
fn every_view_keeps_authority_prediction_and_lens_demand() -> Result<()> {
    let config = StreamingConfig {
        loading_range_m: 64.,
        preload_margin_m: 0.,
        ring_hysteresis_m: 0.,
        view_coverage: Some(ViewCoverage {
            detail_ahead_m: 128.,
            hlod_ahead_m: 128.,
            prediction_limit_m: 256.,
            retention_s: 0.,
        }),
        ..Default::default()
    };
    let mut world = crate::World::new(config, 2)?;
    let center = |i| config.chunk_origin(IVec3::X * i) + DVec3::new(64., 0., 64.);
    for i in [0, 10, 12, 20, 30] {
        world.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::X * i,
            ..Default::default()
        });
    }
    let a = (StreamSources::camera(center(0)), StreamView::default());
    let b = (
        StreamSources {
            view: center(10),
            predicted: center(20),
            authority: center(30),
        },
        StreamView::new(DVec3::X, 1., 1.),
    );
    for views in [[a, b], [b, a]] {
        let stats = world.stream_multi_view(&views, None, None)?;
        assert_eq!(stats.activated_chunks, 5);
        world.stream_sync(StreamSources::camera(center(-80)))?;
    }
    // The secondary player's physical authority may be far from both views.
    // Strict collision policy must see it even before the IO ticket is ready.
    world.set_slow_streaming_policy(SlowStreamingPolicy::strict())?;
    world.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::X * 30,
        detail_entities: vec![EntitySpawnDesc {
            world_position: center(30),
            tags: engine_core::EntityTags::STATIC_COLLIDER
                | engine_core::EntityTags::PHYSICS_CAPABLE,
            ..Default::default()
        }],
        ..Default::default()
    });
    let s = world.stream_multi_view(&[a, b], Some(1), None)?;
    assert_eq!((s.blocking_flushes, s.published_entities), (1, 1));
    assert_eq!(
        world.chunk_residency(IVec3::X * 30),
        ChunkResidency::Activated
    );
    Ok(())
}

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

#[test]
fn failed_queue_admission_does_not_keep_unrequested_cells_on_retry() -> Result<()> {
    let mut world = crate::World::new(
        StreamingConfig {
            slow_streaming: SlowStreamingPolicy::strict(),
            ..Default::default()
        },
        1,
    )?;
    let pool = engine_jobs::io::IoPool::new(1, Default::default())?;
    world.set_io_pool(&pool);
    for x in [-1, 2] {
        let coord = IVec3::X * x;
        world.register_chunk_blueprint(ChunkBlueprint {
            coord,
            detail_entities: vec![EntitySpawnDesc {
                world_position: world.chunk_origin(coord) + DVec3::ONE,
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    // Both activation requests precede this oversized preload. Its directory
    // entry must be rejected before opening or allocating the payload.
    world.register_chunk_file(
        IVec3::X * 3,
        "oversized.wcell".into(),
        Some(CellFileInfo {
            file_bytes: 1,
            decoded_bytes: u64::MAX,
            content_bounds: None,
        }),
    )?;
    let err = world
        .stream_frame(StreamSources::camera(DVec3::X * 64.))
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("exceeds the streaming queue budget")
    );
    assert_eq!(pool.stats()[0].1.submitted, 2);

    // Keep only the western cell. The other ticket may still be pending
    // or already decoded, but neither case may consume the next view's quota.
    let retry = world.stream_frame(StreamSources::camera(DVec3::X * -160.))?;
    assert_eq!((retry.activated_chunks, retry.total_entities), (1, 1));
    assert_eq!(world.chunk_residency(-IVec3::X), ChunkResidency::Activated);
    assert_eq!(pool.stats()[0].1.submitted, 2);
    assert_eq!(retry.pending_read_bytes + retry.ready_bytes, 0);
    Ok(())
}

#[test]
fn failed_teleport_cannot_reuse_the_cached_view_of_an_unloaded_cell() -> Result<()> {
    let mut w = crate::World::new(
        StreamingConfig {
            slow_streaming: SlowStreamingPolicy::strict(),
            ..Default::default()
        },
        1,
    )?;
    let away = IVec3::X * 40;
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc {
            name: "home".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: away,
        detail_entities: vec![EntitySpawnDesc {
            world_position: w.chunk_origin(away),
            tags: engine_core::EntityTags::PERSISTENT,
            ..Default::default()
        }],
        ..Default::default()
    });
    let home = StreamSources::camera(DVec3::ONE);
    let tick = |w: &mut crate::World, frame| {
        w.stream_frame_view(home, StreamView::default(), frame, Some(0.016))
    };
    assert_eq!(w.stream_sync(home)?.total_entities, 1);
    let old = w.query::<crate::NameComponent>().next().unwrap().0;
    assert_eq!(tick(&mut w, 1)?.skipped_updates, 1);

    // Sync loads release obsolete cells before reading the new destination.
    let error = w.update_streaming(w.chunk_origin(away)).unwrap_err();
    assert!(error.to_string().contains("invalid spatial entity"));
    assert!(!w.is_alive(old));
    assert_eq!(w.arena().used_blocks_count(), 0);

    let retry = tick(&mut w, 2)?;
    assert_eq!((retry.activated_chunks, retry.total_entities), (1, 1));
    assert_eq!((retry.pending_read_bytes, retry.ready_bytes), (0, 0));
    let (id, name) = w.query_activated::<crate::NameComponent>().next().unwrap();
    assert_ne!(id, old);
    assert_eq!(name.0, "home");
    assert_eq!(tick(&mut w, 3)?.skipped_updates, 1);
    Ok(())
}

#[test]
fn strict_stream_reuses_partial_build_and_propagates_bad_payloads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.wcell");
    let blueprint = ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                name: "object".repeat(2048),
                ..Default::default()
            };
            9
        ],
        ..Default::default()
    };
    let info = blueprint.write_binary(std::fs::File::create_new(&path)?)?;
    let mut world = crate::World::new(
        StreamingConfig {
            max_spawns_per_frame: 2,
            ..Default::default()
        },
        1,
    )?;
    world.register_chunk_file(IVec3::ZERO, path.clone(), Some(info))?;
    let near = StreamSources::camera(DVec3::ZERO);
    let initial = world.stream_frame(near)?;
    assert_eq!(
        initial.pending_read_bytes,
        info.decoded_bytes.max(info.file_bytes)
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let s = world.stream_frame(near)?;
        assert!(s.committed_entities <= 2 && s.total_entities == 0);
        if s.pending_builds == 1 {
            assert_eq!(
                s.ready_bytes, info.decoded_bytes,
                "a staged cell still owns its payload"
            );
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    // Updating a different save cell must not trigger another read of this file.
    world
        .persistence_mut()
        .add_runtime_entity(IVec3::X, EntitySpawnDesc::default(), Vec::new());
    std::fs::remove_file(&path)?;
    world.set_slow_streaming_policy(SlowStreamingPolicy::strict())?;
    let complete = world.stream_frame(near)?;
    assert_eq!((complete.blocking_flushes, complete.total_entities), (1, 9));
    assert_eq!((complete.pending_read_bytes, complete.ready_bytes), (0, 0));
    world.unload_chunk(IVec3::ZERO);
    std::fs::write(&path, b"invalid!")?;
    let error = world
        .stream_frame(near)
        .expect_err("strict collision demand cannot silently skip an invalid archive");
    assert!(format!("{error:#}").contains("cell length"));
    assert_eq!(world.chunk_residency(IVec3::ZERO), ChunkResidency::Unloaded);
    Ok(())
}

#[test]
fn persisted_only_cells_obey_the_spawn_budget() -> Result<()> {
    let mut world = crate::World::new(
        StreamingConfig {
            max_spawns_per_frame: 2,
            ..Default::default()
        },
        1,
    )?;
    world.register_chunk_blueprint(ChunkBlueprint::default());
    for _ in 0..7 {
        world
            .persistence_mut()
            .add_runtime_entity(IVec3::ZERO, EntitySpawnDesc::default(), vec![]);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let s = world.stream_frame(StreamSources::camera(DVec3::ZERO))?;
        assert!(s.committed_entities <= 2);
        if s.deferred_transitions == 0 {
            assert_eq!(s.total_entities, 7);
            return Ok(());
        }
        assert_eq!(
            s.total_entities, 0,
            "no partially assembled cell can be observed"
        );
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn primary_cell_must_not_claim_overlay_tags() -> Result<()> {
    let mut overlay = crate::FastGeoPage::new(IVec3::ZERO, 7);
    overlay.instances.push(crate::FastGeoInstance {
        mesh: engine_core::AssetId(5),
        ..Default::default()
    });
    let page = Arc::new(overlay);
    let bp = ChunkBlueprint {
        fast_geo: Some(page.clone()),
        ..Default::default()
    };
    assert!(bp.write_binary(Vec::new()).is_err());
    let mut w = crate::World::new(Default::default(), 1)?;
    w.register_chunk_blueprint(bp);
    assert!(w.update_streaming(DVec3::ZERO).is_err());
    assert_eq!(w.fast_geo_page_count(), 0);
    w.mount_fast_geo_page(page);
    assert_eq!(w.fast_geo_instance_count(), 1);
    w.unload_chunk(IVec3::ZERO);
    assert_eq!(
        w.fast_geo_page_count(),
        1,
        "independent overlay stays owned by its producer"
    );
    Ok(())
}

#[test]
fn residency_queries_skip_staged_pages_without_filtering_simulation_inactive_lights() -> Result<()>
{
    use crate::{LightComponent, World};
    use engine_core::EntityTags;
    let mut world = World::new(
        StreamingConfig {
            loading_range_m: 64.,
            preload_margin_m: 200.,
            ..Default::default()
        },
        2,
    )?;
    let point = LightComponent::point([1.; 3], 1., 4., 0.1);
    let light = EntitySpawnDesc {
        light: Some(point),
        ..Default::default()
    };
    let persistent = world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
        world_position: DVec3::splat(1e12 + 0.25),
        ..light.clone()
    })?;
    world.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![light; 550],
        ..Default::default()
    });
    let far = DVec3::new(320., 0., 0.);
    world.update_streaming(far)?;
    let all: Vec<_> = world.query::<LightComponent>().map(|(id, _)| id).collect();
    assert_eq!(all.len(), 551);
    for id in all {
        world.insert_sparse(id, 42u32);
    }
    assert_eq!(
        world.query_activated::<LightComponent>().next().unwrap().0,
        persistent
    );
    assert_eq!(world.query_activated::<LightComponent>().count(), 1);
    assert_eq!(world.query_activated::<u32>().count(), 1);
    assert_eq!(
        world.spatial_sample(persistent).unwrap().position,
        DVec3::splat(1e12 + 0.25)
    );
    world.update_streaming(DVec3::ZERO)?;
    assert_eq!(world.query_activated::<LightComponent>().count(), 551);
    assert_eq!(world.query_activated::<u32>().count(), 551);
    assert_eq!(world.query_active::<LightComponent>().count(), 1);
    world.update_streaming(far)?;
    assert_eq!(world.query_activated::<LightComponent>().count(), 1);
    assert_eq!(world.query_activated::<u32>().count(), 1);
    Ok(())
}

#[test]
fn a_bad_saved_row_never_leaves_a_partial_cell_or_a_persistent_orphan() -> Result<()> {
    for staged in [false, true] {
        for (coord, bad) in [
            (
                IVec3::ZERO,
                EntitySpawnDesc {
                    world_position: DVec3::NAN,
                    ..Default::default()
                },
            ),
            (
                IVec3::ZERO,
                EntitySpawnDesc {
                    tags: engine_core::EntityTags::PERSISTENT,
                    ..Default::default()
                },
            ),
            (IVec3::X * 32768, EntitySpawnDesc::default()),
        ] {
            let mut world = crate::World::new(
                StreamingConfig {
                    max_spawns_per_frame: 1,
                    ..Default::default()
                },
                1,
            )?;
            world.register_chunk_blueprint(ChunkBlueprint {
                coord,
                ..Default::default()
            });
            for desc in [EntitySpawnDesc::default(), bad] {
                world
                    .persistence_mut()
                    .add_runtime_entity(coord, desc, vec![]);
            }
            let near = StreamSources::camera(world.chunk_origin(coord) + DVec3::ONE);
            let error = if staged {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    let stats = match world.stream_frame(near) {
                        Err(err) => break err,
                        Ok(stats) => stats,
                    };
                    assert_eq!(stats.total_entities, 0);
                    assert!(stats.deferred_transitions > 0 && std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                }
            } else {
                world.stream_sync(near).unwrap_err()
            };
            assert!(error.to_string().contains("saved"), "{error:#}");
            assert_eq!(world.arena().used_blocks_count(), 0);
            assert_eq!(world.chunk_residency(coord), ChunkResidency::Unloaded);
            world.persistence_mut().clear_chunk(coord)?;
            let s = world.stream_sync(near)?;
            assert_eq!(
                (s.total_entities, s.pending_builds, s.ready_bytes),
                (0, 0, 0)
            );
        }
    }
    Ok(())
}
