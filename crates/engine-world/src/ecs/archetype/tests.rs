use super::*;

#[test]
fn wide_pages_share_one_directory_and_preserve_columns_across_transitions() -> anyhow::Result<()> {
    #[derive(Debug, PartialEq)]
    struct Field<const I: usize>(usize);

    let mut world = World::new(Default::default(), 2)?;
    let ids = world.spawn_batch((0..400).map(|i| {
        (
            EntitySpawnDesc::default(),
            (
                Field::<0>(i),
                Field::<1>(i),
                Field::<2>(i),
                Field::<3>(i),
                Field::<4>(i),
                Field::<5>(i),
            ),
        )
    }))?;
    for (i, &id) in ids.iter().enumerate() {
        world.insert_bundle(
            id,
            (
                Field::<6>(i),
                Field::<7>(i),
                Field::<8>(i),
                Field::<9>(i),
                Field::<10>(i),
                Field::<11>(i),
            ),
        );
        world.insert_bundle(
            id,
            (
                Field::<12>(i),
                Field::<13>(i),
                Field::<14>(i),
                Field::<15>(i),
                Field::<16>(i),
                Field::<17>(i),
            ),
        );
    }
    {
        let mut pages = world.matching_pages(TypeId::of::<Field<17>>());
        let first = pages.next().unwrap();
        assert_eq!(first.cols.keys.len(), 18);
        assert!(
            pages
                .next()
                .is_some_and(|page| Arc::ptr_eq(&page.cols.keys, &first.cols.keys))
        );
    }
    let since = world.change_tick();
    for (i, &id) in ids.iter().enumerate().step_by(3) {
        assert_eq!(
            world.remove_component::<Field<16>>(id),
            Some(Field::<16>(i))
        );
        world.remove_component::<Field<10>>(id);
    }
    world.for_each_mut_with::<Field<17>, Field<0>>(|_, a, b| a.0 += b.0);
    for (i, &id) in ids.iter().enumerate() {
        assert_eq!(world.component::<Field<17>>(id), Some(&Field::<17>(2 * i)));
        assert_eq!(world.component::<Field<16>>(id).is_some(), i % 3 != 0);
    }
    assert_eq!(world.query_changed::<Field<17>>(since).count(), ids.len());
    assert_eq!(world.query_changed::<Field<0>>(since).count(), 0);
    Ok(())
}

#[test]
fn peak_cell_does_not_leave_a_directory_of_empty_pages() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 8)?;
    let coord = IVec3::ZERO;
    let mobile = world.spawn(EntitySpawnDesc {
        tags: EntityTags::PERSISTENT,
        mesh: engine_core::AssetId(11),
        ..Default::default()
    })?;
    let stable = world.location(mobile).unwrap().archetype_row();
    world.register_chunk_blueprint(crate::ChunkBlueprint {
        coord,
        detail_entities: vec![
            EntitySpawnDesc {
                mesh: engine_core::AssetId(11),
                ..Default::default()
            };
            5000
        ],
        ..Default::default()
    });
    world.update_streaming(DVec3::ZERO)?;
    let old = world
        .query::<MeshComponent>()
        .find(|(id, _)| *id != mobile)
        .unwrap()
        .0;
    let table = world.location(old).unwrap().archetype_row().unwrap().0 as usize;
    assert!(world.components.tables[table].pages.len() > 32);
    world.unload_chunk(coord);
    assert!(world.components.tables[table].pages.len() <= 8);
    assert!(!world.is_alive(old));
    world.update_streaming(DVec3::ZERO)?;
    assert_eq!(world.query_activated::<MeshComponent>().count(), 5001);
    assert_eq!(world.location(mobile).unwrap().archetype_row(), stable);
    assert!(world.component::<MeshComponent>(old).is_none());
    Ok(())
}

#[test]
fn world_join_contract_includes_sparse_rows_and_only_stamps_yielded_values() -> anyhow::Result<()> {
    use StoragePolicy::{Sparse, Table};
    for (a, b) in [
        (Table, Table),
        (Table, Sparse),
        (Sparse, Table),
        (Sparse, Sparse),
    ] {
        let mut w = World::new(Default::default(), 2)?;
        w.register_component::<u32>().storage(a);
        w.register_component::<i64>().storage(b);
        let ids =
            w.spawn_batch((0..10u32).map(|i| (Default::default(), (i, i as i64 + 1, true))))?;
        w.remove_component::<i64>(ids[2]);
        w.remove_component::<bool>(ids[1]);
        assert_eq!(w.query2::<u32, i64>().count(), 9, "{a:?}/{b:?}");
        assert_eq!(w.query3::<u32, i64, bool>().count(), 8, "{a:?}/{b:?}");
        let before = w.change_tick();
        w.for_each_mut_with::<u32, i64>(|_, x, y| *x += *y as u32);
        assert_eq!(w.query_changed::<u32>(before).count(), 9, "{a:?}/{b:?}");
        assert!(!w.any_changed::<i64>(before));
        assert_eq!(w.component::<u32>(ids[2]), Some(&2));
        assert_eq!(w.component::<u32>(ids[7]), Some(&15));
        let before = w.change_tick();
        let (id, value) = w.query_mut::<u32>().next().unwrap();
        *value = 44;
        assert_eq!(
            w.query_changed::<u32>(before).collect::<Vec<_>>(),
            [(id, &44)]
        );
    }
    Ok(())
}
