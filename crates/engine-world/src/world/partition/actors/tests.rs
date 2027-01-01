use super::*;
use crate::{KeepResident, NameComponent, SpatialIndexed, StreamView, StreamingSource};

fn mobile(pos: DVec3, name: impl Into<String>) -> EntitySpawnDesc {
    EntitySpawnDesc {
        name: name.into(),
        world_position: pos,
        tags: EntityTags::SPATIALLY_LOADED | EntityTags::MOVABLE,
        ..Default::default()
    }
}

#[test]
fn budgeted_reversal_recycles_runtime_pages_and_sparse_rows_without_changing_the_population()
-> Result<()> {
    const COUNT: usize = BLOCK_ENTITY_CAPACITY * 2 + 19;
    const LIMIT: usize = 31;
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: LIMIT,
            max_transitions_per_frame: 1,
            ..Default::default()
        },
        1,
    )?;
    let free = w.arena().free_blocks_count();
    let near = StreamSources::camera(DVec3::ONE);
    let far = StreamSources::camera(DVec3::Z * 10_000.);
    for i in 0..COUNT {
        let id = w.spawn(mobile(DVec3::ONE, format!("prop-{i}")))?;
        w.insert_component(id, SpatialIndexed::new(0.25, 1));
    }
    let slots = w.registry.slots().len();
    let mut frame = 0;
    for pass in 0..5 {
        for (camera, toward) in [(far, false), (near, true), (far, false), (near, true)] {
            loop {
                frame += 1;
                assert!(frame < 50_000, "stationary camera stopped draining work");
                let s = w.stream_frame_view(camera, StreamView::default(), frame, Some(0.016))?;
                assert!(
                    s.committed_entities as usize <= LIMIT
                        && s.archived_this_frame as usize <= LIMIT
                );
                assert_eq!(s.committed_entities, s.restored_this_frame);
                assert_eq!(s.total_entities + s.dormant_entities, COUNT as u32);
                assert_eq!(w.spatial_grid().len(), s.total_entities as usize);
                assert_eq!(w.component_page_stats().rows, s.total_entities as usize);
                assert_eq!(w.registry.slots().len(), slots);
                assert_eq!(
                    w.arena().used_blocks_count() as usize,
                    (s.total_entities as usize).div_ceil(BLOCK_ENTITY_CAPACITY)
                );
                if s.deferred_transitions == 0 {
                    break;
                }
                assert!(s.archived_this_frame + s.restored_this_frame > 0);
                if pass == 0 && frame == 2 {
                    break;
                } // Reverse midway through an unload.
            }
            if toward {
                assert_eq!(w.persistence().chunk_count(), 0);
                let mut found = vec![false; COUNT];
                for (id, name) in w.query_activated::<NameComponent>() {
                    let n = name.0.strip_prefix("prop-").unwrap().parse::<usize>()?;
                    assert!(!std::mem::replace(&mut found[n], true));
                    assert_eq!(w.world_position(id), Some(DVec3::ONE));
                }
                assert!(found.iter().all(|&v| v));
            } else if frame != 2 {
                assert_eq!(w.arena().free_blocks_count(), free);
                assert_eq!(w.chunk_count(), 0);
                assert_eq!(
                    w.sparse_set::<SpatialIndexed>()
                        .unwrap()
                        .allocated_sparse_pages(),
                    0
                );
                assert_eq!(w.component_page_stats().page_slots, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn stationary_retention_extra_sources_and_released_owners_gate_sleep_and_wake() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            view_coverage: Some(crate::ViewCoverage {
                detail_ahead_m: 0.,
                hlod_ahead_m: 0.,
                prediction_limit_m: 0.,
                retention_s: 0.25,
            }),
            chunk_height_m: Some(16.),
            ..Default::default()
        },
        1,
    )?;
    let home = DVec3::Y * 3200.;
    let near = StreamSources::camera(home);
    let far = StreamSources::camera(DVec3::ZERO);
    let tick = |w: &mut World, src, frame| {
        w.stream_frame_view(src, StreamView::default(), frame, Some(0.1))
    };
    let mover = w.spawn(mobile(home, "mover"))?;
    let owned = w.spawn(mobile(home, "pinned"))?;
    w.insert_component(owned, KeepResident);
    tick(&mut w, near, 1)?;
    assert_eq!(tick(&mut w, near, 2)?.skipped_updates, 1);
    for frame in [3, 4] {
        assert_eq!(tick(&mut w, far, frame)?.archived_this_frame, 0);
    }
    let expiry = tick(&mut w, far, 5)?;
    assert_eq!(
        (expiry.archived_this_frame, expiry.retained_dynamic_entities),
        (1, 1)
    );
    assert!(!w.is_alive(mover) && w.is_alive(owned));
    assert_eq!(tick(&mut w, far, 6)?.skipped_updates, 1);
    w.remove_component::<KeepResident>(owned).unwrap();
    assert_eq!(tick(&mut w, far, 7)?.archived_this_frame, 1);
    w.set_streaming_sources(&[StreamingSource {
        position: home,
        target_state: ChunkResidency::Loaded,
        ..Default::default()
    }])?;
    assert_eq!(tick(&mut w, far, 8)?.total_entities, 0);
    w.set_streaming_sources(&[StreamingSource {
        position: home,
        ..Default::default()
    }])?;
    assert_eq!(tick(&mut w, far, 9)?.restored_this_frame, 2);
    w.set_streaming_sources(&[])?;
    w.set_simulation_origins(&[home])?;
    assert_eq!(w.stream_sync(far)?.total_entities, 2);
    w.set_simulation_origins(&[])?;
    assert_eq!(w.stream_sync(far)?.total_entities, 0);
    assert_eq!(
        w.stream_multi_view(
            &[(far, StreamView::default()), (near, StreamView::default())],
            None,
            None
        )?
        .restored_this_frame,
        2
    );
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct Health(u32);

#[test]
fn registered_state_and_gameplay_tags_survive_save_restore_and_missing_codec_retry() -> Result<()> {
    use crate::{EntityRef, EntityResolution::*};
    let far = DVec3::X * 4000.;
    let mut w = World::new(Default::default(), 1)?;
    let id = w.spawn(mobile(far, "unit"))?;
    assert_eq!(w.persistent_id(id), None);
    let identity = w.bind_actor_identity(id, 3, 19)?;
    assert_eq!(w.bind_actor_identity(id, 3, 19)?, identity);
    assert!(w.bind_actor_identity(id, 3, 20).is_err());
    let mut reference = EntityRef::from(identity);
    assert_eq!(reference.resolve(&w), Resident(id));
    w.add_gameplay_tag(id, "Quest.Gate.Key");
    w.insert_component(id, Health(17));
    w.insert_sparse(id, 99u64);
    let pinned = w.update_streaming(DVec3::ZERO)?;
    assert_eq!(pinned.retained_dynamic_entities, 1);
    assert!(w.is_alive(id));
    w.register_streamed_component::<Health>("test.hp.v1")?;
    w.register_streamed_component::<Health>("test.hp.v1")?;
    assert!(w.register_streamed_component::<u64>("test.hp.v1").is_err());
    w.register_streamed_component::<u64>("test.counter.v1")?;
    let snapshot = w.snapshot_persistence()?;
    assert_eq!(snapshot.dormant_count(), 1);
    assert_eq!(w.persistence().dormant_count(), 0);
    assert!(w.load_persistence(snapshot.clone()).is_err());
    assert_eq!(w.component::<Health>(id), Some(&Health(17)));
    let stats = w.update_streaming(DVec3::ZERO)?;
    assert_eq!(stats.archived_this_frame, 1);
    let dest = w.chunk_coord_for_pos(far);
    let recycled = w.spawn(mobile(DVec3::ZERO, "recycled"))?;
    assert_eq!(recycled.index, id.index);
    assert_ne!(recycled.generation, id.generation);
    assert!(w.bind_actor_identity(recycled, 3, 19).is_err());
    assert_eq!(reference.resolve(&w), Dormant(dest));
    w.persistence_mut().clear_chunk(dest)?;
    assert_eq!(reference.resolve(&w), Missing);
    assert_eq!(w.sparse_entry_count(), 0);
    let mut world = World::new(Default::default(), 1)?;
    let other = world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        ..Default::default()
    })?;
    world.add_gameplay_tag(other, "Other.Id");
    world.load_persistence(crate::WorldPersistenceStore::from_bytes(
        &snapshot.to_bytes()?,
    )?)?;
    world.register_streamed_component::<Health>("test.hp.v1")?;
    let blocks = world.arena().used_blocks_count();
    assert!(world.update_streaming(far).is_err());
    assert_eq!(world.arena().used_blocks_count(), blocks);
    assert_eq!(world.persistence().dormant_count(), 1);
    assert_eq!(reference.resolve(&world), Dormant(dest));
    world
        .register_component::<u64>()
        .storage(crate::StoragePolicy::Sparse);
    world.register_streamed_component::<u64>("test.counter.v1")?;
    assert_eq!(world.update_streaming(far)?.restored_this_frame, 1);
    let (restored, state) = world.query::<Health>().next().unwrap();
    assert_eq!(reference.resolve(&world), Resident(restored));
    let saved = postcard::to_stdvec(&reference)?;
    let mut decoded: EntityRef = postcard::from_bytes(&saved)?;
    assert_eq!(decoded.resolve(&world), Resident(restored));
    assert_eq!(state, &Health(17));
    assert!(world.has_gameplay_tag(restored, "Quest.Gate"));
    assert!(!world.has_gameplay_tag(restored, "Other"));
    assert_eq!(world.sparse::<u64>(restored), Some(&99));
    world.despawn(restored);
    assert_eq!(decoded.resolve(&world), Missing);
    world.update_streaming(DVec3::ZERO)?;
    assert_eq!(world.update_streaming(far)?.total_entities, 1);
    Ok(())
}

#[test]
fn full_arena_keeps_the_archive_intact_until_a_slot_is_available() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let remote = DVec3::Z * 5000.;
    let id = w.spawn(mobile(remote, "saved"))?;
    assert_eq!(w.update_streaming(DVec3::ZERO)?.archived_this_frame, 1);
    assert!(!w.is_alive(id));
    let mut fixed = Vec::new();
    for i in 0..w.arena().free_blocks_count() {
        fixed.push(w.spawn(EntitySpawnDesc {
            world_position: DVec3::X * (i as f64 * 200.),
            ..Default::default()
        })?);
    }
    let at = StreamSources::camera(remote);
    let s = w.stream_frame(at)?;
    assert_eq!((s.dormant_entities, s.deferred_transitions), (1, 1));
    assert!(w.stream_sync(at).is_err());
    assert_eq!(w.persistence().dormant_count(), 1);
    w.despawn(fixed.pop().unwrap());
    assert_eq!(w.stream_frame(at)?.restored_this_frame, 1);
    assert!(w.persistence().is_empty());
    assert_eq!(w.query::<NameComponent>().next().unwrap().1.0, "saved");
    Ok(())
}

#[test]
fn edited_source_rows_sleep_in_place_without_affecting_untouched_neighbors() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 1,
            ..Default::default()
        },
        1,
    )?;
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![
            mobile(DVec3::ONE, "crate"),
            mobile(DVec3::Z * 15., "neighbor"),
        ],
        ..Default::default()
    });
    w.persistence_mut()
        .add_runtime_entity(IVec3::ZERO, mobile(DVec3::ONE, "tool"), vec![33]);
    w.update_streaming(DVec3::ZERO)?;
    let mut actors = w
        .query::<NameComponent>()
        .filter_map(|(id, n)| (n.0 != "neighbor").then_some(id))
        .collect::<Vec<_>>();
    let pos = DVec3::new(50.5, 2., 40.);
    for id in actors.drain(..) {
        w.set_world_transform(id, pos, Quat::IDENTITY, None);
        w.add_gameplay_tag(id, "Route.Collected");
    }
    assert_eq!(w.migrate_dirty()?, 0);
    let away = StreamSources::camera(DVec3::Z * 3000.);
    let partial = w.stream_frame(away)?;
    assert_eq!(
        (partial.archived_this_frame, partial.deferred_transitions),
        (1, 1)
    );
    let complete = w.stream_frame(away)?;
    assert_eq!((complete.dormant_entities, complete.total_entities), (2, 0));
    assert_eq!(w.arena().used_blocks_count(), 0);
    let near = StreamSources::camera(DVec3::ONE);
    for _ in 0..1024 {
        let s = w.stream_frame(near)?;
        assert!(s.committed_entities <= 1);
        if s.deferred_transitions == 0 {
            break;
        }
        std::thread::yield_now();
    }
    let mut names = vec![];
    for (id, n) in w.query::<NameComponent>() {
        names.push(n.0.as_str());
        if n.0 == "neighbor" {
            assert_eq!(w.authored_cell(id), Some(IVec3::ZERO));
        } else {
            assert_eq!(w.world_position(id), Some(pos));
            assert!(w.has_gameplay_tag(id, "Route.Collected"));
            if n.0 == "tool" {
                assert_eq!(w.persisted_custom_state(id), Some([33].as_slice()));
            } else {
                assert_eq!(w.authored_slot_key(id).unwrap().1.index, 0);
            }
        }
    }
    names.sort_unstable();
    assert_eq!(names, ["crate", "neighbor", "tool"]);
    Ok(())
}

#[test]
fn saved_slots_detach_on_replacement_and_explicit_clears_cannot_resurrect_duplicates() -> Result<()>
{
    let mut w = World::new(Default::default(), 1)?;
    let origin = IVec3::ZERO;
    let away = DVec3::X * 5000.;
    let bp = ChunkBlueprint {
        detail_entities: vec![mobile(DVec3::ONE, "old")],
        ..Default::default()
    };
    w.register_chunk_blueprint(bp);
    w.update_streaming(DVec3::ZERO)?;
    let id = w.query::<NameComponent>().next().unwrap().0;
    let (_, slot) = w.authored_slot_key(id).unwrap();
    w.set_world_transform(id, away, Quat::IDENTITY, None);
    w.update_streaming(DVec3::ZERO)?;
    assert!(w.persistence().is_dormant_slot(origin, slot));
    let mut save = w.persistence().clone();
    save.mark_destroyed(origin, slot);
    assert!(save.is_destroyed(origin, slot));
    assert_eq!(save.dormant_count(), 0);
    for c in [origin, w.chunk_coord_for_pos(away)] {
        let mut copy = w.persistence().clone();
        copy.clear_chunk(c);
        assert!(copy.is_empty());
    }
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: vec![mobile(DVec3::ONE, "new")],
        ..Default::default()
    });
    assert!(!w.persistence().is_dormant_slot(origin, slot));
    assert_eq!(w.update_streaming(DVec3::ZERO)?.total_entities, 1);
    w.set_simulation_origins(&[DVec3::ZERO])?;
    assert_eq!(w.update_streaming(away)?.total_entities, 2);
    let old = w
        .query::<NameComponent>()
        .find(|(_, n)| n.0 == "old")
        .unwrap()
        .0;
    assert!(w.authored_slot_key(old).is_none());
    assert!(!w.record_authored_destroyed(old));
    assert!(!w.persistence().is_destroyed(origin, slot));
    Ok(())
}

#[test]
fn a_remote_crossing_can_retire_directly_when_the_source_cannot_lend_a_block() -> Result<()> {
    let mut w = World::new(
        StreamingConfig {
            max_spawns_per_frame: 1,
            ..Default::default()
        },
        1,
    )?;
    let id = w.spawn(mobile(DVec3::ONE, "traveler"))?;
    let other = w.spawn(mobile(DVec3::ONE, "later"))?;
    let mut fixed = Vec::new();
    for i in 0..=w.arena().free_blocks_count() {
        fixed.push(w.spawn(EntitySpawnDesc {
            world_position: DVec3::X * (i as f64 * 200.),
            ..Default::default()
        })?);
    }
    assert_eq!(w.arena().free_blocks_count(), 0);
    let destination = DVec3::Z * 5000.;
    w.set_world_transform(id, destination, Quat::IDENTITY, None);
    w.set_world_transform(other, -destination, Quat::IDENTITY, None);
    let here = StreamSources::camera(DVec3::ZERO);
    let s = w.stream_frame_view(here, StreamView::default(), 1, Some(0.016))?;
    assert_eq!((s.migrations_this_frame, s.archived_this_frame), (1, 1));
    assert!(s.deferred_migrations && w.is_alive(other));
    assert!(!w.is_alive(id) && fixed.iter().all(|&id| w.is_alive(id)));
    let next = w.stream_frame_view(here, StreamView::default(), 2, Some(0.016))?;
    assert_eq!(
        (next.migrations_this_frame, next.archived_this_frame),
        (1, 1)
    );
    assert!(!next.deferred_migrations && !w.is_alive(other));
    w.despawn(fixed.pop().unwrap());
    assert_eq!(w.update_streaming(destination)?.restored_this_frame, 1);
    let id = w.query::<NameComponent>().next().unwrap().0;
    assert_eq!(w.world_position(id), Some(destination));
    assert!(w.collect_migrations().is_empty());
    Ok(())
}
