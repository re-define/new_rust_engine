use super::*;
use glam::Mat4;

#[test]
fn despawn_or_reparent_clears_socket_without_reusing_parent() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let parent = w.spawn(Default::default())?;
    let other = w.spawn(Default::default())?;
    let child = w.spawn(Default::default())?;
    let socket = BoneSocketAttachment {
        parent,
        bone_index: 0,
        local_transform: Mat4::IDENTITY,
    };
    assert!(w.set_bone_attachment(child, Some(socket)));
    assert!(!w.attach(parent, child));
    assert!(w.attach(child, other));
    assert!(w.component::<BoneSocketAttachment>(child).is_none());
    assert!(w.set_bone_attachment(child, Some(socket)));
    w.despawn(parent);
    let new = w.spawn(Default::default())?;
    assert_eq!(new.index, parent.index);
    assert!(w.query::<BoneSocketAttachment>().next().is_none());
    assert!(w.parent(child).is_none());
    assert!(!w.attach(child, parent));
    Ok(())
}

#[test]
fn chunk_migration_and_zero_fragmentation_unload() {
    let mut world = World::new(StreamingConfig::default(), 4).unwrap();
    let initial_free = world.spatial.arena.free_blocks_count();

    // Spawn a movable character + movable point light inside chunk (0,0)
    let hero = world
        .spawn(EntitySpawnDesc {
            name: "Hero".into(),
            world_position: DVec3::new(10.0, 0.0, 10.0),
            tags: EntityTags::VISIBLE
                | EntityTags::MOVABLE
                | EntityTags::SPATIALLY_LOADED
                | EntityTags::HAS_SKELETON
                | EntityTags::PHYSICS_CAPABLE,
            ..Default::default()
        })
        .unwrap();

    let torch = world
        .spawn(EntitySpawnDesc {
            name: "Hero Torch".into(),
            world_position: DVec3::new(10.5, 1.5, 10.0),
            tags: EntityTags::VISIBLE | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
            light: Some(LightComponent::point([1.0, 0.7, 0.3], 25.0, 18.0, 0.2)),
            ..Default::default()
        })
        .unwrap();
    world.hierarchy.attach(torch, hero);

    assert_eq!(
        world.registry.locations[hero.index as usize].chunk_coord,
        IVec3::new(0, 0, 0)
    );

    // Move hero + torch across the chunk boundary beyond migration hysteresis into chunk (1,0)
    let cross_x = f64::from(world.config.chunk_size_m + world.config.migration_hysteresis_m + 2.0);
    world.set_world_transform(hero, DVec3::new(cross_x, 0.0, 10.0), Quat::IDENTITY, None);
    world.set_world_transform(
        torch,
        DVec3::new(cross_x + 0.5, 1.5, 10.0),
        Quat::IDENTITY,
        None,
    );

    let reqs = world.collect_migrations();
    assert_eq!(reqs.len(), 2);
    let moved = world.flush_migrations(&reqs).unwrap();
    assert_eq!(moved, 2);
    assert_eq!(
        world.spatial.arena.used_blocks_count(),
        1,
        "the empty origin block must be reusable"
    );
    assert_eq!(world.last_streaming_stats.migrations_this_frame, 2);
    assert_eq!(
        world
            .update_streaming(DVec3::ZERO)
            .unwrap()
            .migrations_this_frame,
        0
    );

    // Handles remain 100% valid, positions accurate, SceneGraph intact!
    assert_eq!(
        world.registry.locations[hero.index as usize].chunk_coord,
        IVec3::new(1, 0, 0)
    );
    assert_eq!(
        world.registry.locations[torch.index as usize].chunk_coord,
        IVec3::new(1, 0, 0)
    );
    assert!((world.world_position(hero).unwrap().x - cross_x).abs() < 1e-4);
    assert_eq!(world.hierarchy.parent(torch), Some(hero));

    // Unloading both chunks returns ALL 64 KiB blocks back to arena free-list!
    world.unload_chunk(IVec3::new(0, 0, 0));
    world.unload_chunk(IVec3::new(1, 0, 0));
    assert_eq!(world.spatial.arena.free_blocks_count(), initial_free);
}

#[test]
fn grid_summary_merges_residency_with_sparse_blueprints_in_row_order() -> Result<()> {
    let mut w = World::new(StreamingConfig::default(), 1)?;
    let far = IVec3::new(-80, 0, 100);
    let other = IVec3::new(60, 0, -100);
    for coord in [far, IVec3::ZERO, other] {
        w.register_chunk_blueprint(ChunkBlueprint {
            coord,
            shared_entities: vec![],
            detail_entities: vec![EntitySpawnDesc::default()],
            proxy_entities: vec![],
            fast_geo: None,
        });
    }
    w.stream_sync(StreamSources::camera(DVec3::ZERO))?;
    // An unregistered spatial entity must be visible alongside the blueprints.
    let position = DVec3::new(-0.5, 0., 0.);
    let coord = w.chunk_coord_for_pos(position);
    w.spawn(EntitySpawnDesc {
        world_position: position,
        tags: EntityTags::SPATIALLY_LOADED,
        ..Default::default()
    })?;
    let rows = w.chunk_grid_summary();
    assert_eq!(
        rows.iter().map(|r| r.0).collect::<Vec<_>>(),
        [other, coord, IVec3::ZERO, far]
    );
    assert_eq!(rows[0], (other, ChunkResidency::Unloaded, 0, 0));
    assert_eq!(rows[3], (far, ChunkResidency::Unloaded, 0, 0));
    assert_eq!((rows[1].2, rows[1].3), (1, 1));
    assert_eq!(rows[2], (IVec3::ZERO, ChunkResidency::ActiveSim, 1, 1));
    w.unload_chunk(IVec3::ZERO);
    assert_eq!(
        w.chunk_grid_summary()[2],
        (IVec3::ZERO, ChunkResidency::Unloaded, 0, 0)
    );
    Ok(())
}

#[test]
fn sync_streaming_separates_simulation_and_view() {
    let mut w = World::new(StreamingConfig::default(), 1).unwrap();
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![],
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default()],
        proxy_entities: vec![],
        fast_geo: None,
    });
    let stats = w
        .stream_sync(StreamSources {
            simulation: DVec3::X * 5000.,
            ..StreamSources::camera(DVec3::ZERO)
        })
        .unwrap();
    assert_eq!((stats.active_chunks, stats.dormant_chunks), (0, 1));
    assert_eq!(w.update_streaming(DVec3::ZERO).unwrap().active_chunks, 1);
}

#[test]
fn streamed_layers_never_own_runtime_actors_or_lose_precision() {
    let mut w = World::new(StreamingConfig::default(), 1).unwrap();
    let live = w
        .spawn(EntitySpawnDesc {
            tags: EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE,
            ..Default::default()
        })
        .unwrap();
    let remote = DVec3::new(1e10 + 0.125, 7.0, -1e10 + 0.725);
    let parent = w
        .spawn(EntitySpawnDesc {
            world_position: remote,
            tags: EntityTags::PERSISTENT,
            ..Default::default()
        })
        .unwrap();
    w.hierarchy.attach(live, parent);
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![],
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default()],
        proxy_entities: vec![EntitySpawnDesc::default()],
        fast_geo: None,
    });
    for (distance, count) in [(0., 3), (1000., 3), (2500., 2), (0., 3)] {
        let stats = w.update_streaming(DVec3::X * distance).unwrap();
        assert_eq!(stats.total_entities, count);
        assert!(w.is_alive(live));
        assert_eq!(w.hierarchy.parent(live), Some(parent));
        assert_eq!(w.world_position(parent), Some(remote));
    }
    w.set_world_transform(live, DVec3::X * 150., Quat::IDENTITY, None);
    assert_eq!(w.migrate_dirty().unwrap(), 1);
    assert_eq!(w.migrate_dirty().unwrap(), 0);
    w.update_streaming(DVec3::splat(5000.)).unwrap();
    assert!(w.is_alive(live));
    w.set_world_transform(parent, remote + DVec3::X, Quat::IDENTITY, None);
    assert_eq!(w.world_position(parent), Some(remote + DVec3::X));
}

#[test]
fn file_streaming_is_bounded_cancellable_and_keeps_proxy_until_ready() {
    let cfg = StreamingConfig {
        max_transitions_per_frame: 1,
        max_spawns_per_frame: 1,
        ..Default::default()
    };
    let mut w = World::new(cfg, 1).unwrap();
    let path = std::env::temp_dir().join(format!("new-engine-cell-{}.json", std::process::id()));
    let cell = ChunkBlueprint {
        shared_entities: vec![],
        coord: IVec3::ZERO,
        proxy_entities: vec![EntitySpawnDesc::default()],
        detail_entities: vec![EntitySpawnDesc::default(); 2],
        fast_geo: None,
    };
    std::fs::write(&path, serde_json::to_vec(&cell).unwrap()).unwrap();
    w.register_chunk_file(IVec3::ZERO, path.clone());
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::X,
        ..cell.clone()
    });
    let far = DVec3::new(1000., 0., 0.);
    assert_eq!(w.update_streaming(far).unwrap().proxy_chunks, 2);
    let near = StreamSources::camera(DVec3::ZERO);
    let first = w.stream_frame(near).unwrap();
    assert_eq!((first.proxy_chunks, first.deferred_transitions), (2, 2));
    assert_eq!(
        w.stream_frame(StreamSources::camera(far))
            .unwrap()
            .deferred_transitions,
        0
    );
    let sources = StreamSources {
        simulation: far,
        ..near
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let stats = w.stream_frame(sources).unwrap();
        assert!(stats.prepared_chunks <= 1 && stats.active_chunks == 0);
        assert_eq!(stats.dormant_chunks + stats.proxy_chunks, 2);
        if stats.deferred_transitions == 0 {
            assert_eq!((stats.total_entities, stats.dormant_chunks), (4, 2));
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    std::fs::remove_file(path).unwrap();
    assert_eq!(w.stream_frame(near).unwrap().active_chunks, 1);
    assert_eq!(w.stream_frame(near).unwrap().active_chunks, 2);
}

#[test]
fn synchronous_teleport_can_reuse_the_entire_arena() -> Result<()> {
    let mut w = World::new(StreamingConfig::default(), 1)?;
    // The destination sorts ahead of the source in the spatial index.
    for base in [-100, 100] {
        for x in -2..2 {
            for z in -2..2 {
                let coord = IVec3::new(x, 0, z + base);
                w.register_chunk_blueprint(ChunkBlueprint {
                    coord,
                    detail_entities: vec![EntitySpawnDesc {
                        world_position: w.chunk_origin(coord),
                        ..Default::default()
                    }],
                    ..Default::default()
                });
            }
        }
    }
    for z in [100, -100, 100] {
        let origin = w.chunk_origin(IVec3::new(0, 0, z));
        let stats = w.update_streaming(origin)?;
        assert_eq!(stats.active_chunks, 16);
        assert_eq!(stats.unloaded_blueprints, 16);
        assert_eq!(stats.total_entities, 16);
        assert_eq!(w.spatial.arena.free_blocks_count(), 0);
    }
    Ok(())
}

#[test]
fn insufficient_space_preserves_resident_proxy() {
    let mut w = World::new(StreamingConfig::default(), 1).unwrap();
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![],
        coord: IVec3::ZERO,
        proxy_entities: vec![EntitySpawnDesc::default()],
        detail_entities: vec![EntitySpawnDesc::default(); 16 * BLOCK_ENTITY_CAPACITY + 1],
        fast_geo: None,
    });
    w.update_streaming(DVec3::X * 1000.).unwrap();
    assert!(w.update_streaming(DVec3::ZERO).is_err());
    assert_eq!(
        w.spatial.chunks[&IVec3::ZERO].residency,
        ChunkResidency::ProxyOnly
    );
    assert_eq!(w.spatial.arena.used_blocks_count(), 1);
}

#[test]
fn four_state_streaming_transitions() {
    let cfg = StreamingConfig::default();
    let mut world = World::new(cfg, 4).unwrap();
    // Place blueprint well outside prefetch_radius_m (520m) so camera at origin sees ProxyOnly
    let gx = ((cfg.prefetch_radius_m + cfg.chunk_size_m) / cfg.chunk_size_m).ceil() as i32;
    let coord = IVec3::new(gx, 0, 0);
    let half = f64::from(cfg.chunk_size_m) * 0.5;
    let center = world.chunk_origin(coord) + DVec3::new(half, 0.0, half);
    world.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![],
        coord,
        proxy_entities: vec![EntitySpawnDesc {
            name: "HLOD Proxy".into(),
            world_position: center,
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW,
            ..Default::default()
        }],
        detail_entities: vec![EntitySpawnDesc {
            name: "Full Shrine".into(),
            world_position: center,
            tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE | EntityTags::HAS_SKELETON,
            ..Default::default()
        }],
        fast_geo: None,
    });

    // 1. Camera at origin (beyond prefetch_radius_m, inside proxy_radius_m -> ProxyOnly)
    let s1 = world.update_streaming(DVec3::ZERO).unwrap();
    assert_eq!(s1.proxy_chunks, 1);
    assert_eq!(s1.active_chunks, 0);

    // 2. Camera moves into mid prefetch ring (between active_radius_m and prefetch_radius_m -> LoadedDormant)
    let mid_dist = f64::from((cfg.active_radius_m + cfg.prefetch_radius_m) * 0.5);
    let s_mid = world
        .update_streaming(DVec3::new(center.x - mid_dist, 0.0, center.z))
        .unwrap();
    assert_eq!(s_mid.dormant_chunks, 1);
    assert_eq!(s_mid.active_chunks, 0);

    // 3. Camera moves within active_radius_m -> ActiveSim (activates PHYSICS_ACTIVE | UAF_ACTIVE)
    let near_dist = f64::from(cfg.active_radius_m * 0.5);
    let s2 = world
        .update_streaming(DVec3::new(center.x - near_dist, 0.0, center.z))
        .unwrap();
    assert_eq!(s2.active_chunks, 1);
    let mut found_active = false;
    world.for_each_entity(|_, _, _, row| {
        if row
            .tags
            .contains(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE)
        {
            found_active = true;
        }
    });
    assert!(found_active);

    // 4. Downgrade only after the hysteresis band. Don't leave active flags on dormant entities.
    let edge = f64::from(cfg.active_radius_m + cfg.ring_hysteresis_m);
    assert_eq!(
        world
            .update_streaming(center + DVec3::X * edge)
            .unwrap()
            .active_chunks,
        1
    );
    assert_eq!(
        world
            .update_streaming(center + DVec3::X * (edge + 1.0))
            .unwrap()
            .dormant_chunks,
        1
    );
    let (entered, exited) = world.take_streaming_physics_events();
    assert_eq!(entered.len(), 1);
    assert_eq!(entered, exited);
    let active = EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE;
    assert!(!world.get_row(entered[0]).unwrap().tags.intersects(active));

    // 5. Camera moves far beyond proxy_radius_m -> Unloaded, blocks returned
    let far_x = center.x - f64::from(cfg.proxy_radius_m + cfg.ring_hysteresis_m + 200.0);
    let s3 = world.update_streaming(DVec3::new(far_x, 0.0, 0.0)).unwrap();
    assert_eq!(s3.active_chunks, 0);
    assert_eq!(s3.dormant_chunks, 0);
    assert_eq!(s3.proxy_chunks, 0);
    assert_eq!(s3.unloaded_blueprints, 1);
    assert!(!world.is_alive(entered[0]));
    let replacement = ChunkBlueprint {
        coord,
        ..Default::default()
    };
    world.register_chunk_blueprint(replacement);
    assert_eq!(
        world
            .update_streaming(DVec3::splat(far_x))
            .unwrap()
            .unloaded_blueprints,
        1
    );
}

#[test]
fn hierarchy_propagates_deep_transforms_in_topological_depth_order() -> Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    let root = w.spawn(EntitySpawnDesc {
        world_position: DVec3::new(10.0, 0.0, 0.0),
        ..Default::default()
    })?;
    let mid = w.spawn(Default::default())?;
    let leaf = w.spawn(Default::default())?;

    assert!(w.attach_with_local_transform(
        mid,
        root,
        crate::LocalTransform {
            position: Vec3::new(2.0, 0.0, 0.0),
            rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            scale: Vec3::splat(2.0),
        },
    ));
    assert!(w.attach_with_local_transform(
        leaf,
        mid,
        crate::LocalTransform {
            position: Vec3::new(0.0, 0.0, 3.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    ));
    assert_eq!(w.hierarchy_depth(root), 0);
    assert_eq!(w.hierarchy_depth(mid), 1);
    assert_eq!(w.hierarchy_depth(leaf), 2);

    // Single pass updates mid then leaf deterministically.
    assert_eq!(w.propagate_hierarchy_transforms(), 2);
    // Second call with no dirty edits does zero work.
    assert_eq!(w.propagate_hierarchy_transforms(), 0);

    let mid_pos = w.world_position(mid).unwrap();
    assert!((mid_pos - DVec3::new(12.0, 0.0, 0.0)).length() < 1e-4);
    // mid rotated +90 deg around Y maps +Z (0,0,3) * scale 2 -> (+6, 0, 0), so leaf = (18, 0, 0).
    let leaf_pos = w.world_position(leaf).unwrap();
    assert!((leaf_pos - DVec3::new(18.0, 0.0, 0.0)).length() < 1e-4);

    // Moving root automatically dirties the entire subtree.
    w.set_world_transform(root, DVec3::new(20.0, 5.0, 0.0), Quat::IDENTITY, None);
    assert_eq!(w.propagate_hierarchy_transforms(), 2);
    let leaf_after = w.world_position(leaf).unwrap();
    assert!((leaf_after - DVec3::new(28.0, 5.0, 0.0)).length() < 1e-4);
    Ok(())
}
