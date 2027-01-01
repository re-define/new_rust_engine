use super::*;
use std::time::{Duration, Instant};

fn wait(
    w: &mut World,
    src: StreamSources,
    check: impl Fn(&StreamingStats) -> bool,
) -> Result<StreamingStats> {
    let start = Instant::now();
    loop {
        let stats = w.stream_frame(src)?;
        assert!(stats.committed_entities as usize <= w.config.max_spawns_per_frame);
        if check(&stats) {
            return Ok(stats);
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn promoted_runtime_delta_keeps_its_original_slot_across_sync_and_staged_reloads() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 1,
            ..Default::default()
        },
        2,
    )?;
    let near = StreamSources::camera(DVec3::ZERO);
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc::default(); 3],
        ..Default::default()
    });
    w.persistence_mut().add_runtime_entity(
        IVec3::ZERO,
        EntitySpawnDesc {
            name: "loot".into(),
            tags: EntityTags::MOVABLE,
            ..Default::default()
        },
        vec![17],
    );
    w.persistence_mut()
        .add_runtime_entity(IVec3::X, Default::default(), vec![88]);
    assert_eq!(
        wait(&mut w, near, |s| s.deferred_transitions == 0)?.total_entities,
        4
    );
    let id = w.query::<crate::NameComponent>().next().unwrap().0;
    let key = w.persistent_id(id).unwrap();
    let pos = DVec3::X * (f64::from(w.config.chunk_size_m) + 20.);
    w.set_world_transform(id, pos, Quat::IDENTITY, None);
    assert_eq!(w.migrate_dirty()?, 1);
    assert_eq!(w.persisted_custom_state(id), Some([17].as_slice()));
    assert!(w.authored_slot_key(id).is_none());
    for staged in [false, true] {
        w.unload_chunk(IVec3::ZERO);
        assert_eq!(w.name(id), Some("loot"));
        let s = if staged {
            wait(&mut w, near, |s| s.deferred_transitions == 0)?
        } else {
            w.stream_sync(near)?
        };
        assert_eq!(s.total_entities, 4);
        assert_eq!(w.query::<crate::NameComponent>().count(), 1);
        assert_eq!(w.world_position(id), Some(pos));
        assert_eq!(w.persisted_custom_state(id), Some([17].as_slice()));
        assert_eq!(
            w.resolve_persistent_id(key),
            crate::EntityResolution::Resident(id)
        );
    }
    w.despawn(id);
    w.unload_chunk(IVec3::ZERO);
    w.persistence_mut().clear_chunk(IVec3::ZERO)?;
    w.persistence_mut()
        .add_runtime_entity(IVec3::ZERO, EntitySpawnDesc::default(), vec![18]);
    w.stream_sync(near)?;
    assert_eq!(
        w.resolve_persistent_id(key),
        crate::EntityResolution::Missing
    );
    Ok(())
}

#[test]
fn changing_saved_slots_restarts_only_the_affected_staged_cell() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 1,
            ..Default::default()
        },
        1,
    )?;
    let coord = IVec3::ZERO;
    let near = StreamSources::camera(DVec3::ZERO);
    let key = |index| crate::AuthoredSlotKey {
        layer: crate::AuthoredLayerKind::Detail,
        index,
    };
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: ["A", "B", "C"]
            .map(|name| EntitySpawnDesc {
                name: name.into(),
                ..Default::default()
            })
            .into(),
        ..Default::default()
    });
    w.persistence_mut().mark_destroyed(coord, key(2))?;
    wait(&mut w, near, |s| s.staged_entities == 1)?;

    // A is staged. The new save also has two live rows, but now they are B and C.
    let mut save = crate::WorldPersistenceStore::default();
    save.mark_destroyed(coord, key(0));
    w.load_persistence(save)?;
    assert_eq!(w.stream_sync(near)?.total_entities, 2);
    let mut names: Vec<_> = w
        .query::<crate::NameComponent>()
        .map(|(_, n)| n.0.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["B", "C"]);

    // An in-place edit of an already staged row must also reach asynchronous publication.
    w.unload_chunk(coord);
    wait(&mut w, near, |s| s.staged_entities == 1)?;
    let pos = DVec3::X * 12.;
    w.persistence_mut().record_mutation(
        coord,
        key(1),
        crate::PersistedEntityState {
            world_position: pos,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            tags: None,
            custom_state: Vec::new(),
        },
    );
    let complete = wait(&mut w, near, |s| s.deferred_transitions == 0)?;
    assert_eq!(complete.total_entities, 2);
    let (id, _) = w
        .query::<crate::NameComponent>()
        .find(|(_, n)| n.0 == "B")
        .unwrap();
    assert_eq!(w.world_position(id), Some(pos));

    // A bad overlay arriving during construction must invalidate the hidden
    // rows before the replacement has any chance to publish.
    w.unload_chunk(coord);
    wait(&mut w, near, |s| s.staged_entities == 1)?;
    let mut state = w
        .persistence()
        .mutated_state(coord, key(1))
        .unwrap()
        .clone();
    state.tags = Some(EntityTags::PERSISTENT);
    w.persistence_mut().record_mutation(coord, key(1), state);
    let err = w.stream_sync(near).unwrap_err();
    assert!(err.to_string().contains("invalid saved transform or tags"));
    assert_eq!(w.arena().used_blocks_count(), 0);
    assert_eq!(w.query::<crate::NameComponent>().count(), 0);
    w.persistence_mut().clear_chunk(coord)?;
    assert_eq!(w.stream_sync(near)?.total_entities, 3);
    Ok(())
}

#[test]
fn oversized_cell_is_invisible_during_staging_and_cancel_reclaims_all_rows() -> Result<()> {
    let cfg = StreamingConfig {
        max_spawns_per_frame: 3,
        ..Default::default()
    };
    let mut w = World::new(cfg, 1)?;
    let mut row = EntitySpawnDesc {
        name: "hidden".into(),
        light: Some(LightComponent::point([1.; 3], 1., 1., 0.)),
        assembly: AssetId(7),
        ..Default::default()
    };
    row.tags.insert(EntityTags::PHYSICS_CAPABLE);
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![row; 10],
        ..Default::default()
    });
    let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
    let mut phys_cursor = crate::MessageCursor::<crate::PhysicsActivityEvent>::new();
    let away = StreamSources::camera(DVec3::X * 2000.);
    let near = StreamSources::camera(DVec3::ZERO);
    w.stream_sync(away)?;
    let stats = wait(&mut w, near, |s| s.pending_builds > 0)?;
    assert_eq!((stats.staged_entities, stats.total_entities), (3, 0));
    assert_eq!(w.query::<LightComponent>().count(), 0);
    assert_eq!(
        w.registry.slots().iter().filter(|l| l.is_alive()).count(),
        0
    );
    assert!(w.query::<crate::AssemblyComponent>().next().is_none());
    assert!(w.peek_messages(&res_cursor).next().is_none());
    // Moving away cancels the staged build and reclaims every arena block.
    assert_eq!(w.stream_frame(away)?.pending_builds, 0);
    assert_eq!(w.arena().used_blocks_count(), 0);

    let stats = wait(&mut w, near, |s| s.deferred_transitions == 0)?;
    assert_eq!((stats.total_entities, stats.activated_chunks), (10, 1));
    assert_eq!(w.query::<LightComponent>().count(), 10);
    assert_eq!(w.query::<crate::AssemblyComponent>().count(), 10);
    // Streaming emits ResidencyEvent, NEVER mutates PHYSICS_ACTIVE directly!
    assert_eq!(
        w.read_messages(&mut res_cursor)
            .filter(|e| e.activated)
            .count(),
        10
    );
    assert!(w.read_messages(&mut phys_cursor).next().is_none());
    for (id, _) in w.query::<LightComponent>() {
        assert_eq!(w.name(id), Some("hidden"));
        assert!(w.is_entity_activated(id));
        assert!(
            !w.get_row(id)
                .unwrap()
                .tags
                .contains(EntityTags::PHYSICS_ACTIVE)
        );
    }
    Ok(())
}

#[test]
fn loaded_to_activated_is_zero_io_toggle_preserving_entities_and_components() -> Result<()> {
    let cfg = StreamingConfig {
        chunk_size_m: 128.0,
        loading_range_m: 256.0,
        preload_margin_m: 128.0,
        hlod_horizon_m: 768.0,
        ring_hysteresis_m: 32.0,
        max_spawns_per_frame: 1,
        ..Default::default()
    };
    let mut w = World::new(cfg, 1)?;
    let solid = EntitySpawnDesc {
        name: "bridge".into(),
        assembly: AssetId(34),
        tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE | EntityTags::STATIC_COLLIDER,
        physics_proxy: AssetId(8),
        ..Default::default()
    };
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![solid, Default::default()],
        detail_entities: vec![EntitySpawnDesc::default(); 3],
        ..Default::default()
    });
    // Cell [0, 128]: edge at x = 128. Preload ring = [256, 384] from edge -> x = 440 (dist 312m -> Loaded).
    let preload = StreamSources::camera(DVec3::X * 440.0);
    let near = StreamSources::camera(DVec3::ZERO);
    let away = StreamSources::camera(DVec3::Z * 4000.0);

    wait(&mut w, preload, |s| s.pending_builds == 1)?;
    assert_eq!(w.stream_frame(away)?.pending_builds, 0);
    assert_eq!(w.arena().used_blocks_count(), 0);

    let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
    let mut phys_cursor = crate::MessageCursor::<crate::PhysicsActivityEvent>::new();

    // Stage into Loaded (hidden from simulation and rendering, zero ResidencyEvent).
    let s_loaded = wait(&mut w, preload, |s| s.deferred_transitions == 0)?;
    assert_eq!((s_loaded.total_entities, s_loaded.loaded_chunks), (5, 1));
    assert_eq!(s_loaded.activated_chunks, 0);
    assert!(w.read_messages(&mut res_cursor).next().is_none());

    let id = w.query::<crate::AssemblyComponent>().next().unwrap().0;
    let block = w.location(id).unwrap().block_id;
    assert!(!w.is_entity_activated(id));
    w.insert_component(id, 7_u32);
    // A late physics/animation update can still carry a valid handle after
    // demotion. A preload must stay inert until it is activated again.
    let active_tags = EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE;
    w.set_entity_sim_active(id, true);
    w.set_tags(id, w.get_row(id).unwrap().tags | active_tags);
    assert_eq!(w.query_active::<u32>().count(), 0);
    assert!(!w.get_row(id).unwrap().tags.intersects(active_tags));
    assert!(w.peek_messages(&phys_cursor).next().is_none());

    // Toggle Loaded -> Activated -> Loaded 3 times: zero entities committed, same EntityId & BlockId!
    for _ in 0..3 {
        let s_act = w.stream_frame(near)?;
        assert_eq!(s_act.activated_chunks, 1);
        assert_eq!(s_act.committed_entities, 0);
        assert!(w.is_entity_activated(id));
        assert_eq!(
            w.read_messages(&mut res_cursor)
                .filter(|e| e.activated)
                .count(),
            5
        );

        // Simulate physics module activating this entity, then cell deactivates back to Loaded.
        w.set_entity_domain_active(id, crate::SimulationDomain::Physics, true);
        assert!(
            w.get_row(id)
                .unwrap()
                .tags
                .contains(EntityTags::PHYSICS_ACTIVE)
        );
        assert_eq!(w.query_active::<u32>().count(), 1);
        let _ = w.read_messages(&mut phys_cursor).count();

        let s_deact = w.stream_sync(preload)?;
        assert_eq!(s_deact.loaded_chunks, 1);
        assert_eq!(s_deact.committed_entities, 0);
        assert!(!w.is_entity_activated(id));
        assert_eq!(w.component::<u32>(id), Some(&7));
        assert_eq!(w.location(id).unwrap().block_id, block);
        assert_eq!(w.name(id), Some("bridge"));
        assert_eq!(w.query_active::<u32>().count(), 0);
        assert_eq!(
            w.read_messages(&mut phys_cursor)
                .copied()
                .collect::<Vec<_>>(),
            vec![crate::PhysicsActivityEvent {
                entity: id,
                active: false
            }]
        );
        assert_eq!(
            w.read_messages(&mut res_cursor)
                .filter(|e| !e.activated)
                .count(),
            5
        );
    }

    // Unload frees every block cleanly.
    assert_eq!(w.stream_sync(away)?.total_entities, 0);
    assert!(!w.is_alive(id));
    assert_eq!(w.arena().used_blocks_count(), 0);
    assert_eq!(w.query::<u32>().count(), 0);
    Ok(())
}

#[test]
fn promoted_shared_actor_does_not_hide_detail_slot_with_the_same_index() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let actor = EntitySpawnDesc {
        assembly: AssetId(42),
        ..Default::default()
    };
    w.register_chunk_blueprint(ChunkBlueprint {
        shared_entities: vec![actor],
        detail_entities: vec![Default::default()],
        ..Default::default()
    });
    w.update_streaming(DVec3::ZERO)?;
    let id = w.query::<crate::AssemblyComponent>().next().unwrap().0;
    w.set_tags(id, w.get_row(id).unwrap().tags | EntityTags::MOVABLE);
    w.set_world_transform(id, DVec3::X * 155., Quat::IDENTITY, None);
    // Only the origin leaves. The destination is still within the preload band.
    assert_eq!(w.update_streaming(DVec3::X * 555.)?.total_entities, 1);
    assert_eq!(w.world_position(id), Some(DVec3::X * 155.));
    assert_eq!(w.chunk_residency(IVec3::ZERO), ChunkResidency::Unloaded);
    // Leaving both cells now releases the actor and remembers its shared slot.
    assert_eq!(w.update_streaming(DVec3::Z * 4000.)?.total_entities, 0);
    assert!(!w.is_alive(id));
    assert_eq!(w.update_streaming(DVec3::X * 440.)?.total_entities, 2);
    let restored = w.query::<crate::AssemblyComponent>().next().unwrap().0;
    assert_ne!(restored, id);
    let id = restored;
    for dst in [DVec3::X * 440., DVec3::ZERO, DVec3::X * 440.] {
        let s = w.update_streaming(dst)?;
        assert_eq!(s.total_entities, 2);
        assert_eq!(w.query::<crate::AssemblyComponent>().count(), 1);
        assert_eq!(w.world_position(id), Some(DVec3::X * 155.));
    }
    w.despawn(id);
    w.update_streaming(DVec3::Z * 4000.)?;
    assert_eq!(w.update_streaming(DVec3::ZERO)?.committed_entities, 2);
    Ok(())
}

#[test]
fn oversized_layers_toggle_and_retire_individually_without_splitting_visibility() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 2,
            ..Default::default()
        },
        2,
    )?;
    for x in [-1, 0] {
        let coord = IVec3::X * x;
        w.register_chunk_blueprint(ChunkBlueprint {
            coord,
            detail_entities: vec![
                EntitySpawnDesc {
                    world_position: w.chunk_origin(coord) + DVec3::ONE,
                    name: "entity".into(),
                    ..Default::default()
                };
                5
            ],
            ..Default::default()
        });
    }
    let near = StreamSources::camera(DVec3::ZERO);
    let warm = StreamSources::camera(DVec3::Z * 440.);
    let far = StreamSources::camera(DVec3::Z * 2000.);
    let loaded = w.stream_sync(warm)?;
    assert_eq!((loaded.published_entities, loaded.loaded_chunks), (10, 2));
    for remaining in [1, 0] {
        let s = w.stream_frame(near)?;
        assert_eq!((s.toggled_entities, s.deferred_transitions), (5, remaining));
        assert_eq!(
            w.query_activated::<crate::NameComponent>().count(),
            (10 - remaining * 5) as usize
        );
    }
    let ids = w
        .query::<crate::NameComponent>()
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    let exiting = w.stream_frame(far)?;
    assert_eq!(
        (exiting.loaded_chunks, exiting.deferred_transitions),
        (1, 2)
    );
    assert_eq!(w.stream_frame(near)?.toggled_entities, 5);
    assert!(ids.iter().all(|&id| w.is_entity_activated(id)));
    let mut retired = 0;
    for _ in 0..4 {
        let s = w.stream_frame(far)?;
        assert_eq!(s.retired_entities + s.toggled_entities, 5);
        retired += s.retired_entities;
        assert_eq!(s.total_entities, 10 - retired);
        assert_eq!(s.deferred_transitions, 2 - retired / 5);
    }
    assert_eq!(retired, 10);
    assert_eq!(w.arena().used_blocks_count(), 0);
    Ok(())
}

#[test]
fn staging_reclaims_unloaded_blocks_without_leaking_on_oom() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 1,
            ..Default::default()
        },
        1,
    )?;
    for i in 0..15 {
        w.spawn(EntitySpawnDesc {
            world_position: DVec3::Z * 1000. * (i + 1) as f64,
            ..Default::default()
        })?;
    }
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                world_position: DVec3::X * 9.,
                ..Default::default()
            };
            3
        ],
        ..Default::default()
    });
    assert_eq!(w.arena().free_blocks_count(), 1);
    let near = StreamSources::camera(DVec3::ZERO);
    wait(&mut w, near, |s| s.pending_builds == 1)?;
    wait(&mut w, near, |s| s.deferred_transitions == 0)?;
    let bid = w.chunk(IVec3::ZERO).unwrap().blocks[0];
    for &id in block_soa::ids(w.arena().block_bytes(bid)) {
        assert_eq!(w.world_position(id), Some(DVec3::X * 9.));
        assert_eq!(w.location(id).unwrap().block_id, bid);
    }
    assert_eq!(w.arena().header(bid).count, 3);
    assert_eq!(w.arena().free_blocks_count(), 0);
    Ok(())
}

#[test]
fn revisiting_and_cancelling_a_mixed_cell_reuses_slots_without_retaining_values() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 91,
            ..Default::default()
        },
        4,
    )?;
    let near = StreamSources::camera(DVec3::ZERO);
    let free = w.arena().free_blocks_count();
    let rows = (0..1024)
        .map(|i| EntitySpawnDesc {
            name: format!("actor-{i}"),
            mesh: AssetId(1),
            light: (i % 3 == 0).then(|| LightComponent::point([1.; 3], 1., 1., 0.)),
            ..Default::default()
        })
        .collect();
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: rows,
        ..Default::default()
    });
    let owner = std::sync::Arc::new(());
    let mut slots = 0;
    for pass in 0..8 {
        let tick = w.change_tick();
        let staging = wait(&mut w, near, |s| s.pending_builds == 1)?;
        assert_eq!(staging.total_entities, 0);
        assert!(w.query::<crate::NameComponent>().next().is_none());
        if pass % 2 == 0 {
            w.unload_chunk(IVec3::ZERO);
            assert_eq!(w.arena().free_blocks_count(), free);
            assert_eq!(
                w.stream_frame(StreamSources::camera(DVec3::X * 5000.))?
                    .ready_bytes,
                0
            );
            continue;
        }
        wait(&mut w, near, |s| s.deferred_transitions == 0)?;
        let ids: Vec<_> = w
            .query_activated::<crate::NameComponent>()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids.len(), 1024);
        assert!(
            w.query_added::<crate::NameComponent>(tick)
                .map(|(id, _)| id)
                .eq(ids.iter().copied())
        );
        for &id in &ids {
            w.insert_sparse(id, owner.clone());
        }
        w.set_page_fragment(ids[0], owner.clone());
        assert_eq!(w.query_activated::<LightComponent>().count(), 342);
        if slots == 0 {
            slots = w.registry.slots().len();
        }
        assert_eq!(w.registry.slots().len(), slots);
        w.unload_chunk(IVec3::ZERO);
        assert_eq!(w.arena().free_blocks_count(), free);
        assert_eq!(std::sync::Arc::strong_count(&owner), 1);
        assert_eq!(
            w.sparse_set::<std::sync::Arc<()>>()
                .unwrap()
                .allocated_sparse_pages(),
            0
        );
        assert!(ids.iter().all(|&id| !w.is_alive(id)));
        assert!(w.component_page_stats().cached_pages <= 16);
        assert_eq!(w.component_page_stats().page_slots, 0);
    }
    Ok(())
}

#[test]
fn relationship_retirement_interleaves_custom_actions_without_reordering_edges() -> Result<()> {
    use crate::{ChildOf, Children, MeshComponent, RelationshipTarget};
    let mut w = World::new(Default::default(), 1)?;
    let root = w.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    w.insert_resource(Vec::<(EntityId, usize)>::new());
    w.register_component::<ChildOf>()
        .on_remove(move |_, ctx, queue| {
            let child = ctx.entity;
            queue.enqueue(move |world| {
                let count = world
                    .component::<Children>(root)
                    .map_or(0, |children| children.sources().len());
                world
                    .resource_mut::<Vec<(EntityId, usize)>>()
                    .unwrap()
                    .push((child, count));
            });
        });
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            EntitySpawnDesc {
                mesh: engine_core::AssetId(17),
                ..Default::default()
            };
            4
        ],
        ..Default::default()
    });
    w.stream_sync(StreamSources::camera(DVec3::ZERO))?;
    let ids: Vec<_> = w.query::<MeshComponent>().map(|(id, _)| id).collect();
    assert_eq!(ids.len(), 4);
    for &id in &ids {
        assert!(w.attach(id, root));
    }
    w.unload_chunk(IVec3::ZERO);
    let history = w.resource::<Vec<(EntityId, usize)>>().unwrap();
    assert_eq!(
        *history,
        vec![(ids[0], 3), (ids[1], 2), (ids[2], 1), (ids[3], 0)]
    );
    assert!(w.component::<Children>(root).is_none());
    Ok(())
}
