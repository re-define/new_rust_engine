use super::*;
use glam::Mat4;

#[test]
fn cell_retire_runs_hooks_once_while_the_full_entity_is_still_readable() -> Result<()> {
    use crate::{NameComponent, SkinChildren, SkinComponent};
    let mut world = World::new(Default::default(), 1)?;
    let parent = world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    world.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                name: "socket".into(),
                world_position: DVec3::X * 21.,
                ..Default::default()
            };
            2
        ],
        ..Default::default()
    });
    world.update_streaming(DVec3::ZERO)?;
    let ids: Vec<_> = world.query::<NameComponent>().map(|(id, _)| id).collect();
    for &id in &ids {
        world.insert_component(
            id,
            SkinComponent {
                pose_source: parent,
            },
        );
        world.insert_sparse(id, 9u32);
    }
    assert!(world.component::<SkinChildren>(parent).is_some());
    let neighbors = [ids[0], ids[1]];
    world
        .register_component::<NameComponent>()
        .on_remove(move |w, ctx, queue| {
            assert_eq!(w.name(ctx.entity), Some("socket"));
            assert_eq!(w.sparse::<u32>(ctx.entity), Some(&9));
            assert_eq!(w.world_position(ctx.entity), Some(DVec3::X * 21.));
            assert!(w.is_entity_activated(ctx.entity));
            assert!(neighbors.iter().all(|&id| w.name(id) == Some("socket")));
            queue.enqueue(move |w| {
                assert!(neighbors.iter().all(|&id| !w.is_alive(id)));
                w.send_message((ctx.entity, false));
            });
        });
    world
        .register_component::<u32>()
        .on_remove(|w, ctx, queue| {
            assert_eq!(w.name(ctx.entity), Some("socket"));
            queue.send_message((ctx.entity, true));
        });
    world.unload_chunk(IVec3::ZERO);
    assert!(
        world
            .read_messages(&mut crate::MessageCursor::<(EntityId, bool)>::new())
            .copied()
            .eq(ids.iter().flat_map(|&id| [(id, false), (id, true)]))
    );
    assert!(world.component::<SkinChildren>(parent).is_none());
    Ok(())
}

#[test]
fn replacement_and_unload_select_sparse_and_promoted_rows_in_the_right_cell() -> Result<()> {
    use crate::{MeshComponent, NameComponent};
    let mut w = World::new(Default::default(), 2)?;
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                name: "traveler".into(),
                tags: EntityTags::MOVABLE,
                ..Default::default()
            };
            2
        ],
        ..Default::default()
    });
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::X,
        detail_entities: vec![EntitySpawnDesc {
            mesh: AssetId(11),
            world_position: w.chunk_origin(IVec3::X) + DVec3::ONE,
            ..Default::default()
        }],
        ..Default::default()
    });
    w.update_streaming(DVec3::ZERO)?;
    let actors: Vec<_> = w.query::<NameComponent>().map(|(id, _)| id).collect();
    let authored = w.query::<MeshComponent>().next().unwrap().0;
    w.insert_sparse(authored, 7u32);
    for (&id, cell) in actors.iter().zip([IVec3::X, IVec3::Z]) {
        let pos = w.chunk_origin(cell) + DVec3::splat(20.);
        w.set_world_transform(id, pos, Quat::IDENTITY, None);
    }
    assert_eq!(w.migrate_dirty()?, 2);
    // Register after both actors have moved to the same runtime page.
    w.register_component::<NameComponent>()
        .on_remove(|w, ctx, queue| {
            assert_eq!(w.name(ctx.entity), Some("traveler"));
            queue.send_message(ctx.entity);
        });
    w.register_component::<u32>().on_remove(|w, ctx, queue| {
        assert_eq!(w.sparse::<u32>(ctx.entity), Some(&7));
        queue.send_message(ctx.entity);
    });
    let mut cursor = crate::MessageCursor::<EntityId>::new();
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::X,
        ..Default::default()
    });
    assert!(w.read_messages(&mut cursor).copied().eq([authored]));
    assert!(w.is_alive(actors[0]));
    w.unload_chunk(IVec3::X);
    assert!(w.read_messages(&mut cursor).copied().eq([actors[0]]));
    assert!(w.is_alive(actors[1]));
    Ok(())
}

#[test]
fn retiring_a_wide_sibling_set_keeps_the_survivors_and_no_stale_inverse_edges() -> Result<()> {
    use crate::{Children, MeshComponent, RelationshipTarget};
    // Every ChildOf removal emits two deferred actions. Cross the former
    // 65,536-action boundary inside one real partition retirement.
    const COUNT: usize = 32_769;
    let mut w = World::new(Default::default(), 4)?;
    let persistent = || EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    };
    let root = w.spawn(persistent())?;
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                mesh: engine_core::AssetId(11),
                ..Default::default()
            };
            COUNT
        ],
        ..Default::default()
    });
    w.stream_sync(StreamSources::camera(DVec3::ZERO))?;
    let rows: Vec<_> = w.query::<MeshComponent>().map(|(id, _)| id).collect();
    assert_eq!(rows.len(), COUNT);
    let mut survivors = Vec::new();
    for (i, &child) in rows.iter().enumerate() {
        assert!(w.attach(child, root));
        if i % 800 == 0 {
            let other = w.spawn(persistent())?;
            survivors.push(other);
            assert!(w.attach(other, root));
        }
    }
    w.unload_chunk(IVec3::ZERO);
    // A single large retirement should not pin its command buffer forever.
    assert!(w.events.hook_queue.actions.capacity() <= 8192);
    assert!(w.children(root).eq(survivors.iter().rev().copied()));
    let mut remaining = w.component::<Children>(root).unwrap().sources().to_vec();
    remaining.sort_unstable();
    assert_eq!(remaining, survivors);

    let replacement = w.spawn(persistent())?;
    let stale = rows
        .iter()
        .find(|id| id.index == replacement.index)
        .unwrap();
    assert_ne!(stale.generation, replacement.generation);
    assert!(w.attach(replacement, root));
    assert!(w.attach(replacement, root));
    w.detach(*stale);
    assert_eq!(w.parent(replacement), Some(root));
    assert_eq!(
        w.component::<Children>(root).unwrap().sources().len(),
        survivors.len() + 1
    );
    for child in survivors {
        w.detach(child);
    }
    assert_eq!(
        w.component::<Children>(root).unwrap().sources(),
        &[replacement]
    );
    w.despawn(root);
    assert!(w.is_alive(replacement));
    assert_eq!(w.parent(replacement), None);
    Ok(())
}

#[test]
fn vertical_only_migration_respects_chunk_height_and_hysteresis() -> Result<()> {
    let cfg = StreamingConfig {
        chunk_height_m: Some(30.),
        migration_hysteresis_m: 2.,
        ..Default::default()
    };
    let mut world = World::new(cfg, 1)?;
    let id = world.spawn(EntitySpawnDesc {
        tags: EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
        ..Default::default()
    })?;
    world.set_world_transform(id, DVec3::Y * 31., Quat::IDENTITY, None);
    assert_eq!(world.migrate_dirty()?, 0);
    for (height, y) in [(33., 1), (-3., -1)] {
        let pos = DVec3::Y * height;
        world.set_world_transform(id, pos, Quat::IDENTITY, None);
        assert_eq!(world.migrate_dirty()?, 1);
        assert_eq!(world.location(id).unwrap().chunk_coord().y, y);
        assert_eq!(world.world_position(id), Some(pos));
    }
    Ok(())
}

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
        world.registry.locations[hero.index as usize].chunk_coord(),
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
        world.registry.locations[hero.index as usize].chunk_coord(),
        IVec3::new(1, 0, 0)
    );
    assert_eq!(
        world.registry.locations[torch.index as usize].chunk_coord(),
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
            detail_entities: vec![EntitySpawnDesc::default()],
            ..Default::default()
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
    assert_eq!(rows[2], (IVec3::ZERO, ChunkResidency::Activated, 1, 1));
    w.unload_chunk(IVec3::ZERO);
    assert_eq!(
        w.chunk_grid_summary()[2],
        (IVec3::ZERO, ChunkResidency::Unloaded, 0, 0)
    );
    Ok(())
}

#[test]
fn quantized_pose_hash_skips_redundant_streaming_scans() -> Result<()> {
    let mut w = World::new(StreamingConfig::default(), 2)?;
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default()],
        ..Default::default()
    });
    let view = crate::StreamView::new(DVec3::X, std::f32::consts::FRAC_PI_2, 16.0 / 9.0);
    // Initial sync loads & activates cell (0,0).
    let s0 = w.stream_sync_view(
        StreamSources::camera(DVec3::new(10.0, 0.0, 10.0)),
        view,
        None,
    )?;
    assert_eq!(s0.activated_chunks, 1);
    assert_eq!(s0.skipped_updates, 0);

    // Moving 0.5m (< 4.0m location quantization) & 1 deg (< 10 deg rotation quantization) skips!
    let s1 = w.stream_frame_view(
        StreamSources::camera(DVec3::new(10.5, 0.0, 10.2)),
        view,
        1,
        Some(0.016),
    )?;
    assert_eq!(s1.skipped_updates, 1);
    assert_eq!(s1.activated_chunks, 1);

    // Runtime-only cells change the count even when the streaming pose is unchanged.
    let runtime = w.spawn(EntitySpawnDesc {
        tags: EntityTags::SPATIALLY_LOADED,
        world_position: DVec3::X * 1_000.,
        ..Default::default()
    })?;
    let still = StreamSources::camera(DVec3::new(10.5, 0.0, 10.2));
    let during = w.stream_frame_view(still, view, 2, Some(0.016))?;
    assert_eq!((during.skipped_updates, during.activated_chunks), (1, 2));
    w.despawn(runtime);
    let after = w.stream_frame_view(still, view, 3, Some(0.016))?;
    assert_eq!((after.skipped_updates, after.activated_chunks), (1, 1));

    // Crossing the 4.0m bucket boundary re-runs the streaming policy!
    let s2 = w.stream_frame_view(
        StreamSources::camera(DVec3::new(16.0, 0.0, 10.0)),
        view,
        4,
        Some(0.016),
    )?;
    assert_eq!(s2.skipped_updates, 0);
    assert_eq!(s2.activated_chunks, 1);
    Ok(())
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
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default()],
        ..Default::default()
    });
    // 0m -> Activated (3), 440m -> Loaded (3), 2500m -> Unloaded (2), 0m -> Activated (3).
    for (distance, count) in [(0., 3), (440., 3), (2500., 2), (0., 3)] {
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
fn file_streaming_is_bounded_cancellable_and_toggles_loaded_to_activated_without_io() {
    let cfg = StreamingConfig {
        chunk_size_m: 128.0,
        loading_range_m: 256.0,
        preload_margin_m: 128.0,
        hlod_horizon_m: 768.0,
        ring_hysteresis_m: 32.0,
        max_transitions_per_frame: 1,
        max_spawns_per_frame: 2,
        ..Default::default()
    };
    let mut w = World::new(cfg, 1).unwrap();
    let path = std::env::temp_dir().join(format!("new-engine-cell-{}.json", std::process::id()));
    let cell = ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default(); 2],
        ..Default::default()
    };
    std::fs::write(&path, serde_json::to_vec(&cell).unwrap()).unwrap();
    w.register_chunk_file(IVec3::ZERO, path.clone(), None)
        .unwrap();
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::X,
        ..cell.clone()
    });
    // Preload ring for cell (0,0) and (1,0): x = 520 is ~392m from cell 0 edge (Unloaded) and ~264m from cell 1 edge (Loaded).
    // At z = 320, x = 128: edge distance to BOTH cell (0,0) and cell (1,0) is 320 - 128 = 192m -> wait, 192 < 256 (Activated).
    // At z = 440, x = 128: edge distance to BOTH cell (0,0) and cell (1,0) is 440 - 128 = 312m in (256, 384] -> BOTH Loaded!
    let preload = StreamSources::camera(DVec3::new(128.0, 0.0, 440.0));
    let away = StreamSources::camera(DVec3::new(128.0, 0.0, 2000.0));
    let first = w.stream_frame(preload).unwrap();
    assert_eq!(first.deferred_transitions, 2);
    // Moving away cancels pending reads immediately.
    assert_eq!(w.stream_frame(away).unwrap().deferred_transitions, 0);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let stats = w.stream_frame(preload).unwrap();
        assert!(stats.prepared_chunks <= 1 && stats.activated_chunks == 0);
        if stats.deferred_transitions == 0 {
            assert_eq!((stats.total_entities, stats.loaded_chunks), (4, 2));
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // Delete the file on disk! Loaded -> Activated MUST succeed without touching disk!
    std::fs::remove_file(path).unwrap();
    let near = StreamSources::camera(DVec3::new(128.0, 0.0, 64.0));
    assert_eq!(w.stream_frame(near).unwrap().activated_chunks, 1);
    assert_eq!(w.stream_frame(near).unwrap().activated_chunks, 2);
}

#[test]
fn arena_reuses_blocks_on_teleport_and_rejects_overflow_without_leaks() -> Result<()> {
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
        assert_eq!(stats.activated_chunks, 16);
        assert_eq!(stats.unloaded_blueprints, 16);
        assert_eq!(stats.total_entities, 16);
        assert_eq!(w.spatial.arena.free_blocks_count(), 0);
    }

    let mut w = World::new(StreamingConfig::default(), 1)?;
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default(); 16 * BLOCK_ENTITY_CAPACITY + 1],
        ..Default::default()
    });
    assert!(w.update_streaming(DVec3::ZERO).is_err());
    assert!(!w.spatial.chunks.contains_key(&IVec3::ZERO));
    assert_eq!(w.spatial.arena.used_blocks_count(), 0);
    Ok(())
}

#[test]
fn three_state_streaming_transitions_and_decoupled_simulation() {
    let cfg = StreamingConfig::default();
    let mut world = World::new(cfg, 4).unwrap();
    let coord = IVec3::new(0, 0, 0);
    let half = f64::from(cfg.chunk_size_m) * 0.5;
    let center = world.chunk_origin(coord) + DVec3::new(half, 0.0, half);
    world.register_chunk_blueprint(ChunkBlueprint {
        coord,
        detail_entities: vec![EntitySpawnDesc {
            name: "Full Shrine".into(),
            world_position: center,
            tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE | EntityTags::HAS_SKELETON,
            ..Default::default()
        }],
        ..Default::default()
    });

    // 1. Far beyond preload radius (loading_range + preload_margin = 384m from edge): Unloaded
    let far_x = f64::from(cfg.chunk_size_m + cfg.preload_radius_m() + 100.0);
    let s0 = world
        .update_streaming(DVec3::new(far_x, 0.0, half))
        .unwrap();
    assert_eq!(s0.activated_chunks, 0);
    assert_eq!(s0.loaded_chunks, 0);
    assert_eq!(s0.unloaded_blueprints, 1);

    let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
    let mut phys_cursor = crate::MessageCursor::<crate::PhysicsActivityEvent>::new();

    // 2. Inside preload band (between 256m and 384m from cell edge): Loaded (staged, hidden)
    let mid_x = f64::from(cfg.chunk_size_m + cfg.loading_range_m + cfg.preload_margin_m * 0.5);
    let s1 = world
        .update_streaming(DVec3::new(mid_x, 0.0, half))
        .unwrap();
    assert_eq!(s1.loaded_chunks, 1);
    assert_eq!(s1.activated_chunks, 0);
    assert!(world.read_messages(&mut res_cursor).next().is_none());

    // 3. Inside loading_range_m (<= 256m from cell edge): Activated (emits ResidencyEvent, NEVER sets PHYSICS_ACTIVE!)
    let near_x = f64::from(cfg.chunk_size_m + cfg.loading_range_m * 0.5);
    let s2 = world
        .update_streaming(DVec3::new(near_x, 0.0, half))
        .unwrap();
    assert_eq!(s2.activated_chunks, 1);
    assert_eq!(s2.loaded_chunks, 0);
    let res_events: Vec<_> = world.read_messages(&mut res_cursor).copied().collect();
    assert_eq!(res_events.len(), 1);
    assert!(res_events[0].activated);
    let shrine = res_events[0].entity;
    assert!(world.is_entity_activated(shrine));
    let tags = world.get_row(shrine).unwrap().tags;
    assert!(!tags.intersects(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE));

    // Independent module activates Physics only; UAF remains false.
    world.set_entity_domain_active(shrine, crate::SimulationDomain::Physics, true);
    assert!(
        world
            .get_row(shrine)
            .unwrap()
            .tags
            .contains(EntityTags::PHYSICS_ACTIVE)
    );
    assert!(
        !world
            .get_row(shrine)
            .unwrap()
            .tags
            .contains(EntityTags::UAF_ACTIVE)
    );
    let _ = world.read_messages(&mut phys_cursor).count();

    // 4. Downgrade Activated -> Loaded only after ring_hysteresis_m (32m).
    let edge_x = f64::from(cfg.chunk_size_m + cfg.loading_range_m + cfg.ring_hysteresis_m);
    assert_eq!(
        world
            .update_streaming(DVec3::new(edge_x, 0.0, half))
            .unwrap()
            .activated_chunks,
        1
    );
    assert_eq!(
        world
            .update_streaming(DVec3::new(edge_x + 1.0, 0.0, half))
            .unwrap()
            .loaded_chunks,
        1
    );
    assert!(!world.is_entity_activated(shrine));
    assert_eq!(
        world
            .read_messages(&mut res_cursor)
            .copied()
            .collect::<Vec<_>>(),
        vec![crate::ResidencyEvent {
            entity: shrine,
            activated: false
        }]
    );
    assert_eq!(
        world
            .read_messages(&mut phys_cursor)
            .copied()
            .collect::<Vec<_>>(),
        vec![crate::PhysicsActivityEvent {
            entity: shrine,
            active: false
        }]
    );
    assert!(
        !world
            .get_row(shrine)
            .unwrap()
            .tags
            .intersects(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE)
    );

    // 5. Move beyond preload_radius_m + ring_hysteresis_m -> Unloaded, arena blocks reclaimed.
    let unload_x =
        f64::from(cfg.chunk_size_m + cfg.preload_radius_m() + cfg.ring_hysteresis_m + 10.0);
    let s3 = world
        .update_streaming(DVec3::new(unload_x, 0.0, half))
        .unwrap();
    assert_eq!(s3.activated_chunks, 0);
    assert_eq!(s3.loaded_chunks, 0);
    assert_eq!(s3.unloaded_blueprints, 1);
    assert!(!world.is_alive(shrine));
}

#[test]
fn lh_grid_oversized_cell_promotes_and_streams_by_content_bounds() -> Result<()> {
    let mut w = World::new(StreamingConfig::default(), 2)?;
    // Cell (0,0) has a giant landmark spanning x in [0, 600] (well beyond 128m cell width!).
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![EntitySpawnDesc::default()],
        content_bounds: Some([DVec3::new(0.0, 0.0, 0.0), DVec3::new(600.0, 50.0, 128.0)]),
        ..Default::default()
    });
    // Camera at x = 800 is 672m away from cell (0,0)'s 128m box (would be Unloaded),
    // but only 200m away from the promoted landmark's content_bounds (<= 256m -> Activated!).
    let stats = w.update_streaming(DVec3::new(800.0, 0.0, 64.0))?;
    assert_eq!(stats.activated_chunks, 1);
    Ok(())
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
