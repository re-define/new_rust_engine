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
        w.advance_message_epoch();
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

#[test]
fn blocked_destination_retries_without_losing_the_source() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let id = mobile(&mut w, DVec3::ONE)?;
    let neighbor = mobile(&mut w, DVec3::ONE)?;
    let mut occupied = Vec::new();
    for i in 0..15 {
        occupied.push(mobile(&mut w, DVec3::X * (1024. + i as f64 * 256.))?);
    }
    assert_eq!(w.arena().free_blocks_count(), 0);
    w.set_world_transform(id, DVec3::X * 160., Quat::IDENTITY, None);
    assert!(w.migrate_dirty().is_err());
    assert!(w.chunk(IVec3::X).is_none());
    assert_eq!(w.location(id).unwrap().chunk_coord(), IVec3::ZERO);
    assert_eq!(w.world_position(neighbor), Some(DVec3::ONE));
    w.despawn(occupied.pop().unwrap());
    assert_eq!(w.migrate_dirty()?, 1);
    w.unload_chunk(IVec3::ZERO);
    assert!(w.is_alive(id));
    assert!(!w.is_alive(neighbor));
    assert_eq!(w.world_position(id), Some(DVec3::X * 160.));
    Ok(())
}

#[test]
fn full_arena_can_rehome_an_isolated_actor_and_hysteresis_avoids_ping_pong() -> Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let id = mobile(&mut w, DVec3::ONE)?;
    let addr = w.location(id).unwrap().archetype_row();
    for i in 0..15 {
        mobile(&mut w, DVec3::X * (1024. + i as f64 * 256.))?;
    }
    assert_eq!(w.arena().free_blocks_count(), 0);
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
    for i in 0..14 {
        mobile(&mut w, DVec3::X * (1024. + i as f64 * 256.))?;
    }
    assert_eq!(w.arena().free_blocks_count(), 0);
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
