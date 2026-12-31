use super::*;

#[test]
fn optional_column_selection_marks_only_opted_in_rows() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 4)?;
    let mut ids = Vec::new();
    for i in 0..350_u32 {
        let id = world.spawn(Default::default())?;
        world.insert_bundle(id, (i, i as i64));
        if i != 3 {
            world.insert_component(id, i % 2 == 0);
        }
        ids.push(id);
    }
    world.remove_component::<i64>(ids[4]);
    world.despawn(ids[8]);
    let selected = [ids[302], ids[1], ids[3], ids[4], ids[8], ids[7], ids[2]];
    let before = world.change_tick();
    let mut extra = Vec::new();
    let mut found = 0;
    for (a, b, c) in world
        .select_pair_with_mut::<u32, i64, bool>(&selected, |v| *v)?
        .into_iter()
        .flatten()
    {
        found += 1;
        assert_eq!(*a as i64, *b);
        if let Some(flag) = c {
            extra.push(*a);
            *flag = false;
        }
    }
    assert_eq!(found, 5);
    assert_eq!(extra, [302, 2]);
    assert_eq!(world.query_changed::<bool>(before).count(), 2);
    assert_eq!(world.query_changed::<i64>(before).count(), 5);
    let before = world.change_tick();
    assert!(
        world
            .select_pair_with_mut::<u32, i64, u32>(&selected, |_| true)
            .is_err()
    );
    assert!(
        world
            .select_pair_with_mut::<u32, i64, bool>(&[ids[0], ids[0]], |_| true)
            .is_err()
    );
    assert_eq!(world.query_changed::<bool>(before).count(), 0);
    Ok(())
}

#[test]
fn sparse_edits_preserve_input_order_across_pages_and_reject_aliases() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 4)?;
    let mut ids = vec![];
    for i in 0..1200_u32 {
        let id = w.spawn(Default::default())?;
        w.insert_bundle(id, (i, i as i64));
        ids.push(id);
    }
    w.insert_component(ids[37], true);
    w.remove_component::<i64>(ids[703]);
    w.despawn(ids[802]);
    let new_id = w.spawn(Default::default())?;
    w.insert_bundle(new_id, (9000_u32, 100_i64));
    let before = w.change_tick();
    let input = [
        ids[832], ids[37], ids[802], ids[703], ids[0], ids[1100], new_id,
    ];
    for (i, values) in w
        .select_pair_mut::<u32, i64>(&input)?
        .into_iter()
        .enumerate()
    {
        match values {
            None => assert!(matches!(i, 2 | 3)),
            Some((a, b)) => {
                assert_eq!(*a, [832, 37, 0, 0, 0, 1100, 9000][i]);
                *a += 1;
                *b += 5;
            }
        }
    }
    assert_eq!(w.query_changed::<u32>(before).count(), 5);
    assert_eq!(w.query_changed::<i64>(before).count(), 5);
    let before = w.change_tick();
    assert!(w.select_mut::<u32>(&[ids[0], ids[1], ids[0]]).is_err());
    assert!(w.select_pair_mut::<i64, i64>(&input).is_err());
    assert_eq!(w.query_changed::<u32>(before).count(), 0);
    assert_eq!(
        *w.select_mut::<u32>(&[new_id])?[0].as_deref().unwrap(),
        9001
    );
    Ok(())
}

#[test]
fn select_mut_with_ref_preserves_reader_ticks_across_storage_and_recycling() -> anyhow::Result<()> {
    use StoragePolicy::{Sparse, Table};
    for (a, b) in [
        (Table, Table),
        (Table, Sparse),
        (Sparse, Table),
        (Sparse, Sparse),
    ] {
        let mut world = World::new(Default::default(), 2)?;
        world.register_component::<u32>().storage(a);
        world.register_component::<i64>().storage(b);
        let ids = world.spawn_batch(
            (0..700u32).map(|i| (EntitySpawnDesc::default(), (i, i64::from(i) + 10))),
        )?;
        world.remove_component::<u32>(ids[1]);
        world.remove_component::<i64>(ids[2]);
        let stale = ids[3];
        world.despawn(stale);
        let next = world.spawn(Default::default())?;
        assert_eq!(stale.index, next.index);
        world.insert_bundle(next, (800u32, 810i64));
        let before = world.change_tick();
        let read_ticks = world.component_ticks::<i64>(next);
        assert!(
            world
                .select_mut_with_ref::<u32, i64>(&[next, next])
                .is_err()
        );
        assert!(world.select_mut_with_ref::<u32, u32>(&[next]).is_err());
        assert_eq!(world.change_tick(), before);

        let selected = [ids[620], stale, ids[1], next, ids[2], stale, ids[0]];
        let rows: Vec<_> = world
            .select_mut_with_ref::<u32, i64>(&selected)?
            .into_iter()
            .map(|pair| {
                pair.map(|(writer, reader)| {
                    let result = (*writer, *reader);
                    *writer += 1;
                    result
                })
            })
            .collect();
        assert_eq!(
            rows,
            [
                Some((620, 630)),
                None,
                None,
                Some((800, 810)),
                None,
                None,
                Some((0, 10))
            ],
            "{a:?}/{b:?}"
        );
        assert_eq!(world.component::<u32>(next), Some(&801));
        assert_eq!(world.query_changed::<u32>(before).count(), 3);
        assert_eq!(world.component_ticks::<i64>(next), read_ticks);
        assert!(!world.delta::<i64>(before).has_any(), "{a:?}/{b:?}");
        assert!(
            !world
                .components
                .changes
                .was_written_after(TypeId::of::<i64>(), before)
        );
    }
    Ok(())
}

#[test]
fn sparse_reader_invalidates_on_page_signature_and_generation() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let ids = world.spawn_batch((0..700).map(|i| (EntitySpawnDesc::default(), (i,))))?;
    let stale = ids[6];
    world.despawn(stale);
    let replacement = world.spawn(Default::default())?;
    assert_eq!(replacement.index, stale.index);
    world.insert_component(replacement, 99i32);
    world.insert_component(ids[0], false);
    world.remove_component::<i32>(ids[2]);
    let mut read = world.column_reader::<i32>();
    for id in [
        ids[0],
        ids[1],
        ids[2],
        replacement,
        stale,
        ids[642],
        ids[15],
        ids[16],
        ids[0],
        EntityId::INVALID,
    ] {
        assert_eq!(read(id), world.component::<i32>(id));
    }
    Ok(())
}

#[test]
fn storage_policy_sparse_is_symmetric_across_column_reader_and_select_mut() -> anyhow::Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct SparseTag(u32);
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct SparseFlag(bool);

    let mut w = World::new(Default::default(), 2)?;
    w.register_component::<SparseTag>()
        .storage(StoragePolicy::Sparse);
    w.register_component::<SparseFlag>()
        .storage(StoragePolicy::Sparse);

    let e0 = w.spawn(Default::default())?;
    let e1 = w.spawn(Default::default())?;
    let e2 = w.spawn(Default::default())?;
    w.insert_component(e0, 10i32);
    w.insert_component(e0, SparseTag(100));
    w.insert_component(e0, SparseFlag(true));
    w.insert_component(e1, 20i32);
    w.insert_component(e1, SparseTag(200));
    w.insert_component(e1, SparseFlag(false));
    w.insert_component(e2, 30i32);

    {
        let mut reader = w.column_reader::<SparseTag>();
        assert_eq!(reader(e0), Some(&SparseTag(100)));
        assert_eq!(reader(e1), Some(&SparseTag(200)));
        assert_eq!(reader(e2), None);
    }

    let before = w.change_tick();
    assert!(w.select_mut::<SparseTag>(&[e0, e0]).is_err());
    for (idx, item) in w
        .select_mut::<SparseTag>(&[e1, e2, e0])?
        .into_iter()
        .enumerate()
    {
        match (idx, item) {
            (0, Some(v)) => {
                assert_eq!(v.0, 200);
                v.0 += 1;
            }
            (1, None) => {}
            (2, Some(v)) => {
                assert_eq!(v.0, 100);
                v.0 += 2;
            }
            _ => panic!("unexpected sparse select_mut entry at {idx}"),
        }
    }
    assert_eq!(w.query_changed::<SparseTag>(before).count(), 2);

    let before = w.change_tick();
    for pair in w
        .select_pair_mut::<i32, SparseTag>(&[e2, e0])?
        .into_iter()
        .flatten()
    {
        *pair.0 += 5;
        pair.1.0 += 5;
    }
    assert_eq!(w.component::<i32>(e0), Some(&15));
    assert_eq!(w.component::<SparseTag>(e0), Some(&SparseTag(107)));
    assert_eq!(w.query_changed::<i32>(before).count(), 1);
    assert_eq!(w.query_changed::<SparseTag>(before).count(), 1);

    let before = w.change_tick();
    for (a, b, c) in w
        .select_pair_with_mut::<i32, SparseTag, SparseFlag>(&[e0, e1, e2], |f| f.0)?
        .into_iter()
        .flatten()
    {
        *a += 1;
        b.0 += 1;
        if let Some(flag) = c {
            flag.0 = false;
        }
    }
    assert_eq!(w.component::<SparseFlag>(e0), Some(&SparseFlag(false)));
    assert_eq!(w.query_changed::<SparseFlag>(before).count(), 1);
    Ok(())
}
