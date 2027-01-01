use super::*;
use crate::{ChunkBlueprint, EntityRef, EntityResolution, EntitySpawnDesc, StreamSources, World};

#[test]
fn promoted_authored_state_cannot_target_a_replaced_blueprint() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let bp = ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc {
            name: "crate".into(),
            tags: EntityTags::MOVABLE,
            ..Default::default()
        }],
        ..Default::default()
    };
    w.register_chunk_blueprint(bp.clone());
    w.update_streaming(DVec3::ZERO)?;
    let id = w.query::<crate::NameComponent>().next().unwrap().0;
    let key = w.authored_slot_key(id).unwrap();
    let mut reference = EntityRef::from(w.persistent_id(id).unwrap());
    assert_eq!(reference.resolve(&w), EntityResolution::Resident(id));
    let pos = DVec3::X * (f64::from(w.config().chunk_size_m) + 30.);
    w.set_world_transform(id, pos, Quat::IDENTITY, None);
    assert_eq!(w.migrate_dirty()?, 1);
    assert_eq!(w.authored_cell(id), None);
    assert_eq!(w.authored_slot_key(id), Some(key));
    assert_eq!(reference.resolve(&w), EntityResolution::Resident(id));
    assert!(w.record_authored_state(id, vec![12]));
    assert_eq!(w.persisted_custom_state(id), Some([12].as_slice()));
    let mut replacement_save = w.persistence().clone();
    replacement_save.mark_destroyed(key.0, key.1);
    assert!(w.load_persistence(replacement_save).is_err());
    assert!(w.persistence_mut().mark_destroyed(key.0, key.1).is_err());
    assert_eq!(w.persisted_custom_state(id), Some([12].as_slice()));
    WorldPersistenceStore::from_bytes(&w.snapshot_persistence()?.to_bytes()?)?;
    w.register_chunk_blueprint(bp.clone());
    assert!(w.is_alive(id));
    assert_eq!(w.authored_slot_key(id), None);
    w.update_streaming(DVec3::ZERO)?;
    assert_eq!(reference.resolve(&w), EntityResolution::Missing);
    assert!(!w.record_authored_destroyed(id));
    assert!(!w.persistence().is_destroyed(key.0, key.1));
    let replacement = w
        .query::<crate::NameComponent>()
        .find(|(other, _)| *other != id)
        .unwrap()
        .0;
    let replacement_key = w.persistent_id(replacement).unwrap();
    let mut fresh = World::new(Default::default(), 1)?;
    fresh.load_persistence(WorldPersistenceStore::from_bytes(
        &w.persistence().to_bytes()?,
    )?)?;
    fresh.register_chunk_blueprint(bp.clone());
    assert_eq!(
        fresh.resolve_persistent_id(replacement_key),
        EntityResolution::Unloaded
    );
    fresh.update_streaming(DVec3::ZERO)?;
    assert_eq!(reference.resolve(&fresh), EntityResolution::Missing);
    assert!(matches!(
        fresh.resolve_persistent_id(replacement_key),
        EntityResolution::Resident(_)
    ));
    fresh
        .register_component::<crate::NameComponent>()
        .on_remove(move |w, ctx, queue| {
            let old = w.persistent_id(ctx.entity).unwrap();
            assert_eq!(old, replacement_key);
            queue.enqueue(move |world| {
                assert_eq!(world.resolve_persistent_id(old), EntityResolution::Missing);
                world.insert_resource(old);
            });
        });
    fresh.register_chunk_blueprint(bp);
    assert_eq!(
        fresh.resource::<crate::PersistentEntityId>(),
        Some(&replacement_key)
    );
    fresh.update_streaming(DVec3::ZERO)?;
    assert_eq!(
        fresh.resolve_persistent_id(replacement_key),
        EntityResolution::Missing
    );
    Ok(())
}

#[test]
fn runtime_overlay_retains_its_identity_until_all_live_owners_retire() -> Result<()> {
    let coord = IVec3::ZERO;
    let mut w = World::new(Default::default(), 2)?;
    w.register_chunk_blueprint(ChunkBlueprint::default());
    let actor = EntitySpawnDesc {
        name: "runtime".into(),
        tags: EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE,
        ..Default::default()
    };
    w.persistence_mut()
        .add_runtime_entity(coord, actor.clone(), vec![1]);
    w.update_streaming(DVec3::ZERO)?;
    let id = w.query::<crate::NameComponent>().next().unwrap().0;
    let key = w.persistent_id(id).unwrap();
    let mut other = WorldPersistenceStore::default();
    other.add_runtime_entity(coord, actor.clone(), vec![2]);
    assert!(w.load_persistence(other).is_err());
    assert!(w.persistence_mut().clear_chunk(coord).is_err());
    assert!(w.bind_actor_identity(id, 3, 19).is_err());
    assert_eq!(w.persisted_custom_state(id), Some([1].as_slice()));
    w.set_world_transform(
        id,
        DVec3::X * (f64::from(w.config().chunk_size_m) + 30.),
        Quat::IDENTITY,
        None,
    );
    assert_eq!(w.migrate_dirty()?, 1);
    w.unload_chunk(coord);
    w.persistence_mut()
        .add_runtime_entity(IVec3::Z, actor.clone(), vec![4]);
    assert!(w.persistence_mut().clear_all().is_err());
    assert!(w.persistence().chunk_delta(IVec3::Z).is_some());
    assert_eq!(w.persistent_id(id), Some(key));
    let saved = WorldPersistenceStore::from_bytes(&w.snapshot_persistence()?.to_bytes()?)?;
    assert_eq!(saved.dormant_count(), 1);
    w.despawn(id);
    w.persistence_mut().clear_chunk(coord)?;
    w.persistence_mut()
        .add_runtime_entity(coord, actor.clone(), vec![3]);
    w.update_streaming(DVec3::ZERO)?;
    assert_eq!(w.resolve_persistent_id(key), EntityResolution::Missing);
    let direct = w.spawn(actor)?;
    w.bind_actor_identity(direct, 3, 19)?;
    Ok(())
}

#[test]
fn persisted_render_flags_follow_live_components_instead_of_spatial_tags() -> Result<()> {
    use crate::{ClusterGeometryComponent, GeometryMode, MeshComponent, ShadowComponent};
    let mut w = World::new(Default::default(), 1)?;
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![EntitySpawnDesc {
            mesh: engine_core::AssetId(23),
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD,
            ..Default::default()
        }],
        ..Default::default()
    });
    w.update_streaming(DVec3::ZERO)?;
    for visible in [true, false] {
        let id = w.query::<MeshComponent>().next().unwrap().0;
        assert!(w.set_visible(id, visible));
        w.component_mut::<ShadowComponent>(id).unwrap().cast = visible;
        let mode = if visible {
            GeometryMode::ClusterLod
        } else {
            GeometryMode::Traditional
        };
        w.component_mut::<ClusterGeometryComponent>(id)
            .unwrap()
            .mode = mode;
        assert!(w.record_authored_state(id, vec![1]));
        w.unload_chunk(IVec3::ZERO);
        w.update_streaming(DVec3::ZERO)?;
        let id = w.query::<MeshComponent>().next().unwrap().0;
        assert_eq!(w.is_visible(id), visible);
        assert_eq!(w.component::<ShadowComponent>(id).unwrap().cast, visible);
        assert_eq!(
            w.component::<ClusterGeometryComponent>(id).unwrap().mode,
            mode
        );
    }
    Ok(())
}

#[test]
fn persistence_deltas_survive_chunk_unload_reload_and_savegame_roundtrip() -> Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let blueprint = ChunkBlueprint {
        coord: IVec3::ZERO,
        detail_entities: vec![
            EntitySpawnDesc {
                name: "CrateA".into(),
                world_position: DVec3::new(10.0, 0.0, 10.0),
                tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
                ..Default::default()
            },
            EntitySpawnDesc {
                name: "ChestB".into(),
                world_position: DVec3::new(20.0, 0.0, 10.0),
                tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    world.register_chunk_blueprint(blueprint.clone());

    let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
    // 1. Load chunk (0,0)
    world.stream_sync(StreamSources::camera(DVec3::ZERO))?;
    let ids: Vec<_> = world
        .read_messages(&mut res_cursor)
        .filter(|e| e.activated)
        .map(|e| e.entity)
        .collect();
    assert_eq!(ids.len(), 2);
    let crate_a = ids
        .iter()
        .copied()
        .find(|&id| world.name(id) == Some("CrateA"))
        .unwrap();
    let chest_b = ids
        .iter()
        .copied()
        .find(|&id| world.name(id) == Some("ChestB"))
        .unwrap();

    // 2. Destroy CrateA permanently, move ChestB and attach custom "opened" byte payload.
    assert!(world.record_authored_destroyed(crate_a));
    assert!(!world.is_alive(crate_a));
    let new_pos = DVec3::new(24.5, 1.25, 13.0);
    let new_rot = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    world.set_world_transform(chest_b, new_pos, new_rot, Some(Vec3::splat(1.5)));
    assert!(world.record_authored_state(chest_b, b"looted=1".to_vec()));

    // 3. Serialize SaveGame binary bytes, unload chunk, create a brand-new World with the saved deltas!
    let save_bytes = world.persistence().to_bytes()?;
    world.unload_chunk(IVec3::ZERO);

    let restored_store = WorldPersistenceStore::from_bytes(&save_bytes)?;
    let mut world2 = World::new(Default::default(), 2)?;
    world2.load_persistence(restored_store)?;
    world2.register_chunk_blueprint(blueprint);

    let mut res_cursor2 = crate::MessageCursor::<crate::ResidencyEvent>::new();
    let stats = world2.stream_sync(StreamSources::camera(DVec3::ZERO))?;
    assert_eq!(stats.total_entities, 1, "destroyed CrateA must stay gone");
    let reloaded: Vec<_> = world2
        .read_messages(&mut res_cursor2)
        .filter(|e| e.activated)
        .map(|e| e.entity)
        .collect();
    assert_eq!(reloaded.len(), 1);
    let reloaded_chest = reloaded[0];
    assert_eq!(world2.name(reloaded_chest), Some("ChestB"));
    let pos = world2.world_position(reloaded_chest).unwrap();
    assert!((pos - new_pos).length() < 1e-4);
    assert_eq!(
        world2.persisted_custom_state(reloaded_chest),
        Some(b"looted=1".as_slice())
    );
    Ok(())
}

#[test]
fn runtime_entities_in_chunk_delta_restore_on_sync_and_staged_reload() -> Result<()> {
    for max_spawns in [256usize, 1usize] {
        let mut world = World::new(
            crate::StreamingConfig {
                max_spawns_per_frame: max_spawns,
                ..Default::default()
            },
            2,
        )?;
        world.persistence_mut().add_runtime_entity(
            IVec3::ZERO,
            EntitySpawnDesc {
                name: "DroppedSword".into(),
                world_position: DVec3::new(14.0, 1.5, 9.0),
                tags: EntityTags::VISIBLE,
                ..Default::default()
            },
            b"durability=77".to_vec(),
        );
        let save_bytes = world.persistence().to_bytes()?;
        let restored = WorldPersistenceStore::from_bytes(&save_bytes)?;

        let mut world2 = World::new(
            crate::StreamingConfig {
                max_spawns_per_frame: max_spawns,
                ..Default::default()
            },
            2,
        )?;
        world2.load_persistence(restored)?;
        world2.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![EntitySpawnDesc {
                name: "AuthoredRock".into(),
                world_position: DVec3::new(5.0, 0.0, 5.0),
                tags: EntityTags::VISIBLE,
                ..Default::default()
            }],
            shared_entities: vec![EntitySpawnDesc {
                name: "SharedLamp".into(),
                world_position: DVec3::new(8.0, 2.0, 8.0),
                tags: EntityTags::VISIBLE,
                ..Default::default()
            }],
            ..Default::default()
        });

        if max_spawns == 256 {
            world2.stream_sync(StreamSources::camera(DVec3::ZERO))?;
        } else {
            loop {
                let s = world2.stream_frame(StreamSources::camera(DVec3::ZERO))?;
                if s.deferred_transitions == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        assert_eq!(world2.last_streaming_stats.total_entities, 3);
        let mut found_sword = None;
        world2.for_each_entity(|_, _, _, row| {
            if world2.name(row.id) == Some("DroppedSword") {
                found_sword = Some(row.id);
            }
        });
        let sword_id = found_sword.expect("persisted runtime entity must be spawned");
        assert!(
            (world2.world_position(sword_id).unwrap() - DVec3::new(14.0, 1.5, 9.0)).length() < 1e-4
        );
        assert_eq!(
            world2.persisted_custom_state(sword_id),
            Some(b"durability=77".as_slice())
        );
        // Must NOT collide with authored slot 0 when record_authored_destroyed is called.
        assert!(!world2.record_authored_destroyed(sword_id));
        assert!(world2.is_alive(sword_id));

        // Unload and reload must cleanly retire and restore exactly once (no duplication).
        world2.stream_sync(StreamSources::camera(DVec3::X * 5000.0))?;
        assert_eq!(world2.last_streaming_stats.total_entities, 0);
        world2.stream_sync(StreamSources::camera(DVec3::ZERO))?;
        assert_eq!(world2.last_streaming_stats.total_entities, 3);
    }
    Ok(())
}

#[test]
fn distant_runtime_rows_retire_and_restore_without_a_blueprint() -> Result<()> {
    use crate::{MeshComponent, NameComponent, ShadowComponent, TintComponent};
    let mut w = World::new(Default::default(), 1)?;
    let pos = DVec3::new(-3125.5, 7.25, 2300.);
    let coord = w.chunk_coord_for_pos(pos);
    let tags = EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE;
    let old = w.spawn(EntitySpawnDesc {
        name: "torch".into(),
        world_position: pos,
        tags: tags | EntityTags::VISIBLE | EntityTags::CAST_SHADOW,
        mesh: engine_core::AssetId(14),
        bounds_radius: 0.75,
        ..Default::default()
    })?;
    w.set_visible(old, false);
    w.component_mut::<TintComponent>(old).unwrap().0 = [0.25; 4];
    let pinned = w.spawn(EntitySpawnDesc {
        world_position: pos,
        tags: tags | EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    let mut events = crate::MessageCursor::<crate::ResidencyEvent>::new();
    let far = w.update_streaming(DVec3::ZERO)?;
    assert!(
        !w.is_alive(old),
        "out-of-range runtime entity is still alive"
    );
    assert_eq!(far.total_entities, 1);
    assert!(w.is_alive(pinned));
    assert!(w.chunk(coord).is_none());
    assert_eq!(w.arena().used_blocks_count(), 1);
    assert!(w.query::<NameComponent>().next().is_none());
    assert!(
        w.read_messages(&mut events)
            .any(|e| e.entity == old && !e.activated)
    );

    let bytes = w.persistence().to_bytes()?;
    let mut restored = World::new(Default::default(), 1)?;
    restored.load_persistence(WorldPersistenceStore::from_bytes(&bytes)?)?;
    for world in [&mut w, &mut restored] {
        for _ in 0..6 {
            world.update_streaming(pos)?;
            let mut ids = world.query::<MeshComponent>();
            let (id, mesh) = ids.next().unwrap();
            assert!(ids.next().is_none());
            assert_eq!(mesh.0, engine_core::AssetId(14));
            assert_eq!(world.name(id), Some("torch"));
            assert!(!world.is_visible(id));
            assert!(world.component::<ShadowComponent>(id).unwrap().cast);
            assert_eq!(world.component::<TintComponent>(id).unwrap().0, [0.25; 4]);
            assert_eq!(world.world_position(id), Some(pos));
            assert_eq!(world.spatial_sample(id).unwrap().radius, 0.75);
            drop(ids);
            world.update_streaming(DVec3::ZERO)?;
            assert!(!world.is_alive(id));
            assert!(world.chunk(coord).is_none());
        }
    }
    Ok(())
}

#[test]
fn distant_promotions_suppress_only_their_source_slots_and_follow_the_last_destination()
-> Result<()> {
    use crate::NameComponent;
    let mut w = World::new(Default::default(), 1)?;
    let actor = |name: &str| EntitySpawnDesc {
        name: name.into(),
        tags: EntityTags::MOVABLE,
        ..Default::default()
    };
    let bp = ChunkBlueprint {
        detail_entities: vec![actor("detail"), actor("stays")],
        shared_entities: vec![EntitySpawnDesc {
            mesh: engine_core::AssetId(14),
            tags: EntityTags::VISIBLE,
            ..actor("shared")
        }],
        ..Default::default()
    };
    w.register_chunk_blueprint(bp.clone());
    w.persistence_mut()
        .add_runtime_entity(IVec3::ZERO, actor("loot"), vec![42]);
    w.update_streaming(DVec3::ZERO)?;
    let ids = w
        .query::<NameComponent>()
        .filter_map(|(id, n)| (n.0 != "stays").then_some(id))
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 3);
    let bindings = ids
        .iter()
        .map(|&id| (w.persistent_id(id).unwrap(), w.name(id).unwrap().to_owned()))
        .collect::<Vec<_>>();
    let pos = DVec3::X * 1800. + DVec3::ONE;
    for &id in &ids {
        w.set_tags(id, w.get_row(id).unwrap().tags | EntityTags::MOVABLE);
        w.set_world_transform(id, pos, Quat::from_rotation_x(0.7), Some(Vec3::splat(2.)));
        if w.authored_slot_key(id).is_some() {
            assert!(w.record_authored_state(id, vec![17]));
        }
    }
    // Stream only the original area. Migration and retirement must happen in the same tick.
    assert_eq!(w.update_streaming(DVec3::ZERO)?.total_entities, 1);
    assert!(ids.iter().all(|&id| !w.is_alive(id)));
    let mut fresh = World::new(Default::default(), 1)?;
    fresh.load_persistence(WorldPersistenceStore::from_bytes(
        &w.persistence().to_bytes()?,
    )?)?;
    fresh.register_chunk_blueprint(bp);
    for world in [&mut w, &mut fresh] {
        assert_eq!(world.update_streaming(-pos)?.total_entities, 0);
        assert_eq!(world.arena().used_blocks_count(), 0);
        assert_eq!(world.update_streaming(DVec3::ZERO)?.total_entities, 1);
        assert_eq!(world.query::<NameComponent>().next().unwrap().1.0, "stays");
        assert_eq!(world.update_streaming(pos)?.total_entities, 3);
        for (key, name) in &bindings {
            let EntityResolution::Resident(id) = world.resolve_persistent_id(*key) else {
                panic!("failed to restore {name}");
            };
            assert_eq!(world.name(id), Some(name.as_str()));
        }
        let actors: Vec<_> = world.query::<NameComponent>().map(|(id, _)| id).collect();
        for id in actors {
            let bytes = if world.name(id) == Some("loot") {
                42
            } else {
                17
            };
            assert_eq!(world.persisted_custom_state(id), Some([bytes].as_slice()));
            assert_eq!(world.world_position(id), Some(pos));
            assert_eq!(world.get_row(id).unwrap().transform.scl(), Vec3::splat(2.));
            world.set_world_transform(id, -pos, Quat::IDENTITY, None);
        }
        assert_eq!(world.update_streaming(pos)?.total_entities, 0);
        assert_eq!(world.update_streaming(-pos)?.total_entities, 3);
        let target = world
            .query::<NameComponent>()
            .find(|(_, n)| n.0 == "shared")
            .unwrap()
            .0;
        let key = world.persistent_id(target).unwrap();
        assert!(world.record_authored_destroyed(target));
        assert_eq!(
            world.resolve_persistent_id(key),
            EntityResolution::Destroyed
        );
        assert_eq!(world.update_streaming(DVec3::ZERO)?.total_entities, 1);
        assert_eq!(world.update_streaming(-pos)?.total_entities, 2);
    }
    Ok(())
}

#[test]
fn legacy_overlay_and_new_optional_tags_round_trip_but_bad_versions_and_truncation_fail()
-> Result<()> {
    let coord = IVec3::Z;
    let mut original = WorldPersistenceStore::default();
    original.add_runtime_entity(coord, EntitySpawnDesc::default(), vec![7, 3]);
    let legacy = postcard::to_stdvec(&original.chunks)?;
    let mut v1 = WorldPersistenceStore::MAGIC.to_vec();
    v1.push(1);
    v1.extend(postcard::to_stdvec(&(&original.chunks, &original.dormant))?);
    assert_eq!(
        WorldPersistenceStore::from_bytes(&v1)?
            .chunk_delta(coord)
            .unwrap()
            .runtime_entities[0]
            .custom_state,
        [7, 3]
    );
    let mut loaded = WorldPersistenceStore::from_bytes(&legacy)?;
    assert_eq!(
        loaded.chunk_delta(coord).unwrap().runtime_entities[0].custom_state,
        [7, 3]
    );
    let slot = AuthoredSlotKey {
        layer: AuthoredLayerKind::Detail,
        index: 4,
    };
    loaded.record_mutation(
        coord,
        slot,
        PersistedEntityState {
            world_position: DVec3::ONE,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            tags: None,
            custom_state: vec![9, 5],
        },
    );
    let mut bytes = loaded.to_bytes()?;
    let decoded = WorldPersistenceStore::from_bytes(&bytes)?;
    assert_eq!(
        decoded.mutated_state(coord, slot),
        loaded.mutated_state(coord, slot)
    );
    assert!(WorldPersistenceStore::from_bytes(&bytes[..bytes.len() - 1]).is_err());
    bytes.push(1);
    assert!(WorldPersistenceStore::from_bytes(&bytes).is_err());
    bytes.pop();
    bytes[WorldPersistenceStore::MAGIC.len()] = 0xff;
    assert!(WorldPersistenceStore::from_bytes(&bytes).is_err());
    Ok(())
}
