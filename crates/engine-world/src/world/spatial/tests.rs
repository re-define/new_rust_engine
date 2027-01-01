use super::*;

fn mobile(w: &mut World, pos: DVec3) -> Result<EntityId> {
    w.spawn(EntitySpawnDesc {
        world_position: pos,
        mesh: AssetId(17),
        tags: EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED,
        ..Default::default()
    })
}

#[test]
fn repeated_crossings_pack_runtime_rows_without_changing_component_pages() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let mut actors = Vec::new();
    for i in 0..3 * BLOCK_ENTITY_CAPACITY {
        let id = mobile(&mut w, DVec3::ONE)?;
        w.insert_sparse(id, i);
        actors.push((id, w.location(id).unwrap().archetype_row()));
    }
    assert!(w.attach(actors[1].0, actors[0].0));
    for i in 0..12 {
        let returning = i % 2 == 1;
        let pos = if returning {
            DVec3::ONE
        } else {
            DVec3::new(140., 1., 1.)
        };
        for (n, &(id, _)) in actors.iter().enumerate().rev() {
            if !n.is_multiple_of(BLOCK_ENTITY_CAPACITY) {
                w.set_world_transform(id, pos + DVec3::X, Quat::IDENTITY, None);
                w.set_world_transform(id, pos, Quat::IDENTITY, None);
            }
        }
        let requests = w.collect_migrations();
        assert!(
            requests
                .windows(2)
                .all(|r| r[0].entity.index < r[1].entity.index)
        );
        assert_eq!(w.migrate_dirty()? as usize, actors.len() - 3);
        assert_eq!(w.arena().used_blocks_count(), if returning { 3 } else { 4 });
        assert_eq!(w.parent(actors[1].0), Some(actors[0].0));
        for (n, &(id, addr)) in actors.iter().enumerate() {
            assert_eq!(
                w.world_position(id),
                Some(if n.is_multiple_of(BLOCK_ENTITY_CAPACITY) {
                    DVec3::ONE
                } else {
                    pos
                })
            );
            assert_eq!(w.location(id).unwrap().archetype_row(), addr);
            assert_eq!(w.sparse::<usize>(id), Some(&n));
        }
        // The component page stays put while its rows acquire different
        // spatial origins. Both storage paths must follow the actual block.
        let mut seen = 0;
        for (id, &slot, sample) in w.query_activated_spatial::<usize>() {
            assert_eq!(actors[slot].0, id);
            assert_eq!(sample.position, w.world_position(id).unwrap());
            seen += 1;
        }
        assert_eq!(seen, actors.len());
        assert_eq!(
            w.query_activated_spatial::<crate::MeshComponent>()
                .filter(|(id, _, sample)| w.world_position(*id) == Some(sample.position))
                .count(),
            actors.len()
        );
        w.advance_message_epoch();
    }
    Ok(())
}

#[test]
fn mixed_runtime_routes_preserve_authored_neighbors_and_recycled_blocks() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let home = DVec3::ONE;
    let north = w.chunk_origin(IVec3::Z) + home;
    let a = mobile(&mut w, home)?;
    let b = mobile(&mut w, home)?;
    let recycled = w.location(a).unwrap().block_id;
    w.register_chunk_blueprint(ChunkBlueprint {
        detail_entities: ["promote", "stay"]
            .map(|name| EntitySpawnDesc {
                name: name.into(),
                world_position: home,
                tags: EntityTags::MOVABLE,
                ..Default::default()
            })
            .into(),
        ..Default::default()
    });
    w.update_streaming(home)?;
    let named = |name: &str| {
        w.query::<crate::NameComponent>()
            .find(|(_, n)| n.0 == name)
            .unwrap()
            .0
    };
    let promoted = named("promote");
    let neighbor = named("stay");

    // Switch ownership on the same route, then change just the source,
    // then just the target. The final pair can reuse the emptied home block.
    let moves = [
        (a, IVec3::X),
        (b, IVec3::X),
        (promoted, IVec3::X),
        (mobile(&mut w, home)?, IVec3::X),
        (mobile(&mut w, north)?, IVec3::X),
        (mobile(&mut w, north)?, IVec3::X),
        (mobile(&mut w, home)?, IVec3::X),
        (mobile(&mut w, home)?, IVec3::Z),
        (mobile(&mut w, home)?, IVec3::Z),
        (mobile(&mut w, north)?, -IVec3::X),
        (mobile(&mut w, north)?, -IVec3::X),
    ];
    for (i, (id, target)) in moves.iter().copied().enumerate() {
        let pos = w.chunk_origin(target) + home + DVec3::Y * i as f64;
        w.set_world_transform(id, pos, Quat::IDENTITY, None);
    }
    assert_eq!(w.migrate_dirty()? as usize, moves.len());
    assert_eq!(w.chunk(-IVec3::X).unwrap().blocks, [recycled]);
    assert_eq!(w.authored_cell(neighbor), Some(IVec3::ZERO));
    assert_eq!(w.name(neighbor), Some("stay"));
    assert_eq!(w.authored_slot_key(promoted).unwrap().1.index, 0);
    w.unload_chunk(IVec3::ZERO);
    assert!(!w.is_alive(neighbor));
    for (i, (id, target)) in moves.into_iter().enumerate() {
        let loc = w.location(id).unwrap();
        assert_eq!(loc.chunk_coord(), target);
        assert_eq!(w.get_row(id).unwrap().id, id);
        assert_eq!(
            w.arena().header(loc.block_id).chunk_slot,
            w.chunk(target).unwrap().slot_id
        );
        let pos = w.chunk_origin(target) + home + DVec3::Y * i as f64;
        assert_eq!(w.world_position(id), Some(pos));
    }
    Ok(())
}

#[test]
fn colliding_cells_reverse_runtime_roles_without_aliasing_their_tail_blocks() -> Result<()> {
    let mut world = World::new(Default::default(), 4)?;
    let step = TAIL_SLOTS as i32;
    // Each X+step maps to the same slot, including across negative coordinates.
    // Alternate A→B, B→A, C→D and D→C, then reverse the same handles.
    let cells = [0, 1, -step, step + 1];
    let mut actors = Vec::new();
    for i in 0..(BLOCK_ENTITY_CAPACITY + 3) * cells.len() {
        let lane = i % cells.len();
        let start = IVec3::X * cells[lane];
        let goal = IVec3::X * cells[lane ^ 1];
        let local = DVec3::ONE + DVec3::Y * (i % 10) as f64;
        let pos = world.chunk_origin(start) + local;
        let id = mobile(&mut world, pos)?;
        actors.push((
            id,
            start,
            goal,
            local,
            world.location(id).unwrap().archetype_row(),
        ));
    }
    for forward in [true, false, true] {
        for &(id, from, to, local, _) in actors.iter().rev() {
            let target = if forward { to } else { from };
            world.set_world_transform(id, world.chunk_origin(target) + local, Quat::IDENTITY, None);
        }
        assert_eq!(world.migrate_dirty()? as usize, actors.len());
        for &(id, from, to, local, page) in &actors {
            let target = if forward { to } else { from };
            let loc = world.location(id).unwrap();
            assert_eq!(loc.archetype_row(), page);
            assert_eq!(loc.chunk_coord(), target);
            assert_eq!(world.get_row(id).unwrap().id, id);
            assert_eq!(
                world.world_position(id),
                Some(world.chunk_origin(target) + local)
            );
            assert_eq!(
                world.arena().header(loc.block_id).chunk_slot,
                world.chunk(target).unwrap().slot_id
            );
        }
    }
    Ok(())
}

#[test]
fn a_stale_crossing_cannot_rewind_a_transform_or_move_a_reused_slot() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let id = mobile(&mut w, DVec3::ONE)?;
    w.set_world_transform(id, DVec3::X * 160., Quat::IDENTITY, None);
    let requests = w.collect_migrations();
    w.set_world_transform(id, DVec3::X * 161., Quat::IDENTITY, None);
    assert_eq!(w.flush_migrations(&requests)?, 0);
    assert_eq!(w.world_position(id), Some(DVec3::X * 161.));
    assert_eq!(w.migrate_dirty()?, 1);
    w.set_world_transform(id, DVec3::ONE, Quat::IDENTITY, None);
    w.despawn(id);
    let new = mobile(&mut w, DVec3::ONE)?;
    assert_eq!(new.index, id.index);
    assert_ne!(new.generation, id.generation);
    assert_eq!(w.flush_migrations(&requests)?, 0);
    assert_eq!(w.migrate_dirty()?, 0);
    Ok(())
}

// Reserve all remaining blocks in separate cells, away from the migration route.
// Removing the last occupant releases exactly one full block.
fn fill_other_cells(w: &mut World, route_blocks: u32) -> Result<EntityId> {
    assert_eq!(w.arena().used_blocks_count(), route_blocks);
    let mut last = None;
    for i in 0..w.arena().free_blocks_count() {
        last = Some(mobile(w, DVec3::X * (1024. + f64::from(i) * 256.))?);
    }
    assert_eq!(w.arena().free_blocks_count(), 0);
    Ok(last.expect("expected room for at least one unrelated cell"))
}

#[test]
fn blocked_destination_retries_without_losing_the_source() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let id = mobile(&mut w, DVec3::ONE)?;
    let neighbor = mobile(&mut w, DVec3::ONE)?;
    let releasable = fill_other_cells(&mut w, 1)?;
    w.set_world_transform(id, DVec3::X * 160., Quat::IDENTITY, None);
    assert!(w.migrate_dirty().is_err());
    assert!(w.chunk(IVec3::X).is_none());
    assert_eq!(w.location(id).unwrap().chunk_coord(), IVec3::ZERO);
    assert_eq!(w.world_position(neighbor), Some(DVec3::ONE));
    w.despawn(releasable);
    assert_eq!(w.migrate_dirty()?, 1);
    w.unload_chunk(IVec3::ZERO);
    assert!(w.is_alive(id));
    assert!(!w.is_alive(neighbor));
    assert_eq!(w.world_position(id), Some(DVec3::X * 160.));
    Ok(())
}

#[test]
fn partial_migration_invalidates_stationary_streaming_even_after_a_failed_retry() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let first = mobile(&mut w, DVec3::ONE)?;
    let second = mobile(&mut w, DVec3::ONE)?;
    let here = StreamSources::camera(DVec3::ONE);
    let tick = |w: &mut World, frame| {
        w.stream_frame_view(here, crate::StreamView::default(), frame, Some(0.016))
    };
    tick(&mut w, 1)?;
    assert_eq!(tick(&mut w, 2)?.skipped_updates, 1);

    let away = DVec3::Z * 5000.;
    let outside = w.chunk_origin(IVec3::X * (i16::MAX as i32 + 1));
    w.set_world_transform(first, away, Quat::IDENTITY, None);
    w.set_world_transform(second, outside, Quat::IDENTITY, None);
    assert!(w.migrate_dirty().is_err());
    assert_eq!(w.last_streaming_stats.migrations_this_frame, 1);
    assert_eq!(
        w.location(first).unwrap().chunk_coord(),
        w.chunk_coord_for_pos(away)
    );
    assert_eq!(w.location(second).unwrap().chunk_coord(), IVec3::ZERO);
    assert!(w.migrate_dirty().is_err());
    assert_eq!(w.last_streaming_stats.migrations_this_frame, 0);

    // No new crossing will invalidate the cached view after this correction.
    w.set_world_transform(second, DVec3::ONE, Quat::IDENTITY, None);
    let next = tick(&mut w, 3)?;
    assert_eq!(
        (next.migrations_this_frame, next.archived_this_frame),
        (0, 1)
    );
    assert!(!w.is_alive(first) && w.is_alive(second));
    assert_eq!(w.arena().used_blocks_count(), 1);
    assert_eq!(w.update_streaming(away)?.restored_this_frame, 1);
    assert!(!w.is_alive(first));
    let (restored, _) = w.query::<crate::MeshComponent>().next().unwrap();
    assert_eq!(w.world_position(restored), Some(away));
    Ok(())
}

#[test]
fn full_arena_can_rehome_an_isolated_actor_and_hysteresis_avoids_ping_pong() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let id = mobile(&mut w, DVec3::ONE)?;
    let addr = w.location(id).unwrap().archetype_row();
    fill_other_cells(&mut w, 1)?;
    for _ in 0..50 {
        for (x, count) in [(128.5, 0), (131., 1), (127.5, 0), (125., 1)] {
            w.set_world_transform(id, DVec3::X * x, Quat::IDENTITY, None);
            assert_eq!(w.migrate_dirty()?, count);
            assert_eq!(w.world_position(id), Some(DVec3::X * x));
            assert_eq!(w.location(id).unwrap().archetype_row(), addr);
            assert_eq!(w.arena().used_blocks_count(), 16);
        }
    }
    Ok(())
}

#[test]
fn runtime_slot_reuse_keeps_block_versions_fresh_and_never_uses_persistent_sentinel() -> Result<()>
{
    let mut w = World::new(Default::default(), 1)?;
    let anchor = mobile(&mut w, DVec3::ONE)?;
    let mut last = None;
    let fixed_slot = w.chunk(IVec3::ZERO).unwrap().slot_id;
    for i in 1..=2048 {
        let coord = IVec3::X * i;
        let id = mobile(&mut w, DVec3::ONE + DVec3::X * (128. * i as f64))?;
        let chunk = w.chunk(coord).unwrap();
        let block = chunk.blocks[0];
        let version = w.arena().header(block).version;
        assert_ne!(chunk.slot_id, fixed_slot);
        assert_ne!(chunk.slot_id, PERSISTENT_CHUNK_SLOT);
        assert_eq!(w.arena().header(block).chunk_slot, chunk.slot_id);
        if let Some((old_slot, old_block, old_version)) = last {
            assert_eq!(old_slot, chunk.slot_id);
            assert_eq!(old_block, block);
            assert_ne!(old_version, version);
        }
        last = Some((chunk.slot_id, block, version));
        if i % 2 == 0 {
            w.unload_chunk(coord);
        } else {
            w.despawn(id);
        }
        assert_eq!(w.arena().used_blocks_count(), 1);
        assert!(w.chunk(coord).is_none());
        w.advance_message_epoch();
    }
    assert_eq!(w.world_position(anchor), Some(DVec3::ONE));
    Ok(())
}

#[test]
fn full_runtime_blocks_exchange_rows_without_allocating_another_block() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let mut actors = Vec::new();
    for side in 0..2 {
        for n in 0..BLOCK_ENTITY_CAPACITY {
            let id = mobile(&mut w, DVec3::ONE + DVec3::X * (side as f64 * 128.))?;
            let tag = (side, n);
            w.insert_sparse(id, tag);
            actors.push((id, tag, w.location(id).unwrap().archetype_row()));
        }
    }
    fill_other_cells(&mut w, 2)?;
    for step in 0..12 {
        let pos = |side, n| DVec3::new(4. + 128. * ((side + step + 1) % 2) as f64, n as f64, 0.);
        for &(id, (side, n), _) in actors.iter().rev() {
            w.set_world_transform(id, pos(side, n), Quat::IDENTITY, None);
        }
        assert_eq!(w.migrate_dirty()? as usize, actors.len());
        for &(id, tag, addr) in &actors {
            let loc = w.location(id).unwrap();
            assert_eq!(w.world_position(id), Some(pos(tag.0, tag.1)));
            assert_eq!(w.sparse::<(i32, usize)>(id), Some(&tag));
            assert_eq!(loc.archetype_row(), addr);
            assert_eq!(
                block_soa::read_row(w.arena().block_bytes(loc.block_id), loc.row_index as usize).id,
                id
            );
        }
        w.advance_message_epoch();
    }
    // A held reverse request cannot authorize an exchange after a second move.
    let a = actors[0].0;
    let b = actors[BLOCK_ENTITY_CAPACITY].0;
    w.set_world_transform(a, DVec3::X * 144., Quat::IDENTITY, None);
    w.set_world_transform(b, DVec3::X * 32., Quat::IDENTITY, None);
    let held = w.collect_migrations();
    w.set_world_transform(b, DVec3::X * 157., Quat::IDENTITY, None);
    assert!(w.flush_migrations(&held).is_err());
    assert_eq!(w.location(a).unwrap().chunk_coord(), IVec3::ZERO);
    assert_eq!(w.world_position(b), Some(DVec3::X * 157.));
    w.set_world_transform(b, DVec3::X * 33., Quat::IDENTITY, None);
    assert_eq!(w.migrate_dirty()?, 2);
    assert_eq!(w.world_position(b), Some(DVec3::X * 33.));
    Ok(())
}

#[test]
fn saturated_three_way_rotation_and_chain_to_a_vacancy_preserve_rows() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let at = |cell: usize, n: usize| DVec3::new(128. * cell as f64 + 6., n as f64, 1.);
    let mut actors = Vec::new();
    for cell in 0..3 {
        for n in 0..BLOCK_ENTITY_CAPACITY {
            let id = mobile(&mut w, at(cell, n))?;
            actors.push((id, w.location(id).unwrap().archetype_row()));
        }
    }
    for cell in 3..16 {
        mobile(&mut w, at(cell, 0))?;
    }
    let capacity = BLOCK_ENTITY_CAPACITY;
    assert_eq!(w.arena().free_blocks_count(), 0);
    for step in 1..=6 {
        for (index, &(id, _)) in actors.iter().enumerate().rev() {
            w.set_world_transform(
                id,
                at((index / capacity + step) % 3, index % capacity),
                Quat::IDENTITY,
                None,
            );
        }
        assert_eq!(w.migrate_dirty()? as usize, actors.len());
        for (index, &(id, addr)) in actors.iter().enumerate() {
            let coord = (index / capacity + step) % 3;
            let location = w.location(id).unwrap();
            assert_eq!(location.chunk_coord(), IVec3::X * coord as i32);
            assert_eq!(location.archetype_row(), addr);
            assert_eq!(w.world_position(id), Some(at(coord, index % capacity)));
            assert_eq!(
                block_soa::read_row(
                    w.arena().block_bytes(location.block_id),
                    location.row_index as usize
                )
                .id,
                id
            );
        }
        assert_eq!(w.arena().free_blocks_count(), 0);
        w.advance_message_epoch();
    }
    let ids = [actors[0].0, actors[capacity].0, actors[capacity * 2].0];
    for (cell, &id) in ids.iter().enumerate() {
        w.set_world_transform(id, at(cell + 1, 7), Quat::IDENTITY, None);
    }
    let requests = w.collect_migrations();
    // A later pose invalidates the only exit from the path.
    w.set_world_transform(ids[2], at(3, 8), Quat::IDENTITY, None);
    assert!(w.flush_migrations(&requests).is_err());
    for (cell, &id) in ids.iter().enumerate() {
        assert_eq!(
            w.location(id).unwrap().chunk_coord(),
            IVec3::X * cell as i32
        );
    }
    assert_eq!(w.migrate_dirty()?, 3);
    assert_eq!(w.flush_migrations(&requests)?, 0);
    for (cell, &id) in ids.iter().enumerate() {
        assert_eq!(
            w.world_position(id),
            Some(at(cell + 1, if cell == 2 { 8 } else { 7 }))
        );
        assert_eq!(
            w.location(id).unwrap().chunk_coord(),
            IVec3::X * (cell + 1) as i32
        );
    }
    let counts: Vec<_> = (0..4)
        .map(|cell| {
            w.arena()
                .header(w.chunk(IVec3::X * cell).unwrap().blocks[0])
                .count as usize
        })
        .collect();
    assert_eq!(counts, [capacity - 1, capacity, capacity, 2]);
    Ok(())
}

#[test]
fn coordinates_outside_the_packed_location_range_never_publish_or_lose_a_row() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let far = IVec3::X * (i16::MAX as i32 + 1);
    let outside = w.chunk_origin(far) + DVec3::ONE * 5.;
    assert!(mobile(&mut w, outside).is_err());
    assert!(w.chunk(far).is_none());
    assert_eq!(w.arena().used_blocks_count(), 0);
    let inside = w.chunk_origin(far - IVec3::X) + DVec3::ONE;
    let actor = mobile(&mut w, inside)?;
    w.set_world_transform(actor, outside, Quat::IDENTITY, None);
    assert!(w.migrate_dirty().is_err());
    assert_eq!(w.location(actor).unwrap().chunk_coord(), far - IVec3::X);
    assert!(w.chunk(far).is_none());
    w.set_world_transform(actor, inside, Quat::IDENTITY, None);
    assert_eq!(w.migrate_dirty()?, 0);
    w.despawn(actor);
    let below = IVec3::Z * (i16::MIN as i32 - 1);
    let pos = w.chunk_origin(below) + DVec3::ONE;
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: below,
        detail_entities: vec![EntitySpawnDesc {
            world_position: pos,
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(w.stream_sync(StreamSources::camera(pos)).is_err());
    assert_eq!(w.arena().used_blocks_count(), 0);
    Ok(())
}
