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
