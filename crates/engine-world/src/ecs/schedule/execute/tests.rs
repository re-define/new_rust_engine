use super::super::QueryBuilder;
use super::*;
use crate::EntitySpawnDesc;
use engine_core::time::{EngineClock, FrameInput};
use glam::DVec3;
use std::sync::{Arc, atomic::AtomicBool};

fn warmup_ctx() -> SystemContext {
    let mut clock = EngineClock::default();
    SystemContext {
        time: clock.advance(FrameInput::WARMUP),
        step_id: None,
        simulation_origin: DVec3::ZERO,
    }
}

#[test]
fn page_contract_writes_only_matching_active_rows_and_stamps_borrowed_columns() -> anyhow::Result<()>
{
    let mut w = World::new(Default::default(), 2)?;
    w.register_component::<bool>()
        .storage(crate::StoragePolicy::Sparse);
    let mut ids = Vec::new();
    for i in 0..6 {
        let e = w.spawn(EntitySpawnDesc::default())?;
        w.insert_component(e, 10_u32);
        w.insert_component(e, 20_u64);
        w.set_entity_sim_active(e, i != 2);
        if i != 4 {
            w.insert_component(e, true);
        }
        ids.push(e);
    }
    let mut schedule = Schedule::default();
    let node = schedule.add_page_query(
        QueryBuilder::new()
            .write::<u32>()
            .write::<u64>()
            .with::<bool>(),
        |mut page, _, _| {
            page.write::<u32>().fill(30);
        },
    );
    schedule.set_active_only(node, true);
    let before = w.change_tick();
    schedule.run(&mut w, warmup_ctx())?;
    for (i, &id) in ids.iter().enumerate() {
        let value = if matches!(i, 2 | 4) { 10 } else { 30 };
        assert_eq!(w.component::<u32>(id), Some(&value));
    }
    assert_eq!(w.query_changed::<u32>(before).count(), 4);
    assert_eq!(w.query_changed::<u64>(before).count(), 0);
    Ok(())
}

#[test]
fn page_contract_sparse_driver_joins_tableless_entities_and_mixed_columns() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;
    w.register_component::<u32>()
        .storage(crate::StoragePolicy::Sparse);
    let a = w.spawn(EntitySpawnDesc::default())?;
    let b = w.spawn(EntitySpawnDesc::default())?;
    let c = w.spawn(EntitySpawnDesc::default())?;
    w.insert_component(a, 10_u32);
    w.insert_component(b, 20_u32);
    w.insert_component(b, 2_u16);
    w.insert_component(c, 3_u16);
    let mut schedule = Schedule::default();
    let write = schedule.add_write::<u32>(|_, v, _, _| *v += 1);
    schedule.set_active_only(write, false);
    schedule.run(&mut w, warmup_ctx())?;
    assert_eq!(w.component::<u32>(a), Some(&11));
    assert_eq!(w.component::<u32>(b), Some(&21));
    let mixed = schedule.add_with::<u16, u32>(|_, v, s, _, _| *v += *s as u16);
    schedule.set_active_only(mixed, false);
    let before = w.change_tick();
    schedule.run(&mut w, warmup_ctx())?;
    assert_eq!(w.component::<u16>(b), Some(&24));
    assert_eq!(w.component::<u16>(c), Some(&3));
    assert_eq!(w.query_changed::<u16>(before).count(), 1);
    assert_eq!(w.query_changed::<u32>(before).count(), 2);
    Ok(())
}

/// Proves that `Schedule::run_phase` executes wave-free via `ScopedJobGraph`:
/// Chain 1 (`A -> B` on `u32`) and Chain 2 (`C -> D` on `u64`) have NO hazard between them.
/// `A` blocks until `D` (at level 1!) finishes; a wave-barrier executor would deadlock!
#[test]
fn typed_schedule_executes_wave_free_across_disjoint_chains() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let e = world.spawn(EntitySpawnDesc::default())?;
    world.insert_component(e, 1u32);
    world.insert_component(e, 10u64);

    let d_done = Arc::new(AtomicBool::new(false));
    let d_done_a = Arc::clone(&d_done);
    let d_done_d = Arc::clone(&d_done);

    let mut sched = Schedule::default();
    let a = sched.add_write::<u32>(move |_, v, _, _| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !d_done_a.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "deadlock: D (level 1) waited on A (level 0) — wave barrier still active!"
            );
            std::thread::yield_now();
        }
        *v += 1;
    });
    let b = sched.add_write::<u32>(|_, v, _, _| *v *= 10);
    let c = sched.add_write::<u64>(|_, v, _, _| *v += 5);
    let d = sched.add_write::<u64>(move |_, v, _, _| {
        *v *= 2;
        d_done_d.store(true, Ordering::Release);
    });
    for id in [a, b, c, d] {
        sched.set_active_only(id, false);
    }
    sched.after(b, a);
    sched.after(d, c);

    let pool = WorkerPool::new("ecs-wave-free-test", 4);
    sched.run_parallel(&mut world, warmup_ctx(), &pool)?;

    assert_eq!(world.component::<u32>(e), Some(&20));
    assert_eq!(world.component::<u64>(e), Some(&30));
    Ok(())
}

#[test]
fn system_sets_order_independent_plugins_without_sharing_ids() -> anyhow::Result<()> {
    use super::super::SystemSet;
    let mut world = World::new(Default::default(), 2)?;
    let e = world.spawn(EntitySpawnDesc::default())?;
    world.insert_component(e, 1u32);

    const INPUT: SystemSet = SystemSet("Input");
    const APPLY: SystemSet = SystemSet("Apply");

    let mut sched = Schedule::default();
    // Register APPLY before INPUT to verify SystemSet ordering overrides declaration order.
    let s_apply = sched.add_write::<u32>(|_, v, _, _| *v *= 10);
    sched.set_active_only(s_apply, false);
    sched.in_set(s_apply, APPLY);

    let s_input = sched.add_write::<u32>(|_, v, _, _| *v += 2);
    sched.set_active_only(s_input, false);
    sched.in_set(s_input, INPUT);

    sched.order_sets(INPUT, APPLY);

    let pool = WorkerPool::new("set-order-test", 2);
    sched.run_parallel(&mut world, warmup_ctx(), &pool)?;
    assert_eq!(world.component::<u32>(e), Some(&30));
    Ok(())
}

#[test]
fn over_64_systems_do_not_alias_contention_bits_and_added_changed_filter_exact_rows()
-> anyhow::Result<()> {
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Copy, Debug)]
    struct TagVal(u32);

    let mut world = World::new(Default::default(), 2)?;
    let e0 = world.spawn(EntitySpawnDesc::default())?;
    let e1 = world.spawn(EntitySpawnDesc::default())?;
    world.insert_component(e0, TagVal(1));
    world.insert_component(e1, TagVal(2));

    // 70 read-only systems in one TypedDag region -> slots 0..70 span words[0] & words[1].
    let seen_word1 = Arc::new(AtomicBool::new(false));
    let mut sched = Schedule::default();
    for i in 0..70 {
        let flag = Arc::clone(&seen_word1);
        let id = sched.add_page_query(QueryBuilder::new().read::<TagVal>(), move |page, _, _| {
            assert!(page.active_system_count() >= 1);
            if i >= 64 {
                let words = page.contention_words();
                assert_ne!(
                    words[1], 0,
                    "system {i} must occupy word 1 without aliasing word 0"
                );
                flag.store(true, Ordering::Relaxed);
            }
        });
        sched.set_active_only(id, false);
    }
    let pool = WorkerPool::new("contention-70-test", 4);
    sched.run_parallel(&mut world, SystemContext::default(), &pool)?;
    assert!(seen_word1.load(Ordering::Relaxed));

    // Verify exact row-level `added` vs `changed` filtering.
    let added_hits = Arc::new(AtomicUsize::new(0));
    let changed_hits = Arc::new(AtomicUsize::new(0));
    let ah = Arc::clone(&added_hits);
    let ch = Arc::clone(&changed_hits);

    let mut filter_sched = Schedule::default();
    let s_add =
        filter_sched.add_page_query(QueryBuilder::new().added::<TagVal>(), move |page, _, _| {
            ah.fetch_add(page.matching_indices().count(), Ordering::Relaxed);
        });
    filter_sched.set_active_only(s_add, false);
    let s_chg = filter_sched.add_page_query(
        QueryBuilder::new().changed::<TagVal>(),
        move |page, _, _| {
            ch.fetch_add(page.matching_indices().count(), Ordering::Relaxed);
        },
    );
    filter_sched.set_active_only(s_chg, false);

    // First run: both rows were added & changed since tick 0.
    filter_sched.run(&mut world, SystemContext::default())?;
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 2);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 2);

    // Second run with no edits: neither system should match any rows.
    filter_sched.run(&mut world, SystemContext::default())?;
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 0);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 0);

    // Mutate ONLY e0: `changed` matches exactly 1 row; `added` matches 0 rows!
    world.component_mut::<TagVal>(e0).unwrap().0 = 99;
    filter_sched.run(&mut world, SystemContext::default())?;
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 0);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 1);

    // Spawn e2 with TagVal: both `added` and `changed` match exactly 1 row!
    let e2 = world.spawn(EntitySpawnDesc::default())?;
    world.insert_component(e2, TagVal(3));
    filter_sched.run(&mut world, SystemContext::default())?;
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 1);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 1);
    Ok(())
}

#[test]
fn query_builder_supports_sparse_with_without_changed_and_added_filters() -> anyhow::Result<()> {
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Copy, Debug)]
    struct Base(u32);
    #[derive(Clone, Copy, Debug)]
    struct SparseMark(u32);

    let mut world = World::new(Default::default(), 2)?;
    world
        .register_component::<SparseMark>()
        .storage(crate::StoragePolicy::Sparse);

    let e0 = world.spawn(EntitySpawnDesc::default())?;
    let e1 = world.spawn(EntitySpawnDesc::default())?;
    let e2 = world.spawn(EntitySpawnDesc::default())?;
    world.insert_component(e0, Base(1));
    world.insert_component(e1, Base(2));
    world.insert_component(e2, Base(3));
    world.insert_component(e0, SparseMark(10));
    world.insert_component(e1, SparseMark(20));

    let with_hits = Arc::new(AtomicUsize::new(0));
    let without_hits = Arc::new(AtomicUsize::new(0));
    let changed_hits = Arc::new(AtomicUsize::new(0));
    let added_hits = Arc::new(AtomicUsize::new(0));

    let (wh, woh, ch, ah) = (
        Arc::clone(&with_hits),
        Arc::clone(&without_hits),
        Arc::clone(&changed_hits),
        Arc::clone(&added_hits),
    );

    let mut sched = Schedule::default();
    let s_with = sched.add_page_query(
        QueryBuilder::new().read::<Base>().with::<SparseMark>(),
        move |page, _, _| {
            let bases = page.read::<Base>();
            for row in page.matching_indices() {
                assert!(bases[row].0 > 0);
                wh.fetch_add(1, Ordering::Relaxed);
            }
        },
    );
    let s_without = sched.add_page_query(
        QueryBuilder::new().read::<Base>().without::<SparseMark>(),
        move |page, _, _| {
            woh.fetch_add(page.matching_indices().count(), Ordering::Relaxed);
        },
    );
    let s_changed = sched.add_page_query(
        QueryBuilder::new().read::<Base>().changed::<SparseMark>(),
        move |page, _, _| {
            let s = page.sparse::<SparseMark>().unwrap();
            for row in page.matching_indices() {
                assert!(s.contains(page.ids()[row]));
                ch.fetch_add(1, Ordering::Relaxed);
            }
        },
    );
    let s_added = sched.add_page_query(
        QueryBuilder::new().read::<Base>().added::<SparseMark>(),
        move |page, _, _| {
            ah.fetch_add(page.matching_indices().count(), Ordering::Relaxed);
        },
    );
    for id in [s_with, s_without, s_changed, s_added] {
        sched.set_active_only(id, false);
    }

    sched.run(&mut world, SystemContext::default())?;
    assert_eq!(with_hits.swap(0, Ordering::Relaxed), 2);
    assert_eq!(without_hits.swap(0, Ordering::Relaxed), 1);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 2);
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 2);

    // Mutate e0's sparse mark: changed = 1, added = 0.
    world.component_mut::<SparseMark>(e0).unwrap().0 = 11;
    sched.run(&mut world, SystemContext::default())?;
    assert_eq!(with_hits.swap(0, Ordering::Relaxed), 2);
    assert_eq!(without_hits.swap(0, Ordering::Relaxed), 1);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 1);
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 0);

    // Attach sparse mark to e2: with = 3, without = 0, changed = 1, added = 1.
    world.insert_component(e2, SparseMark(30));
    sched.run(&mut world, SystemContext::default())?;
    assert_eq!(with_hits.swap(0, Ordering::Relaxed), 3);
    assert_eq!(without_hits.swap(0, Ordering::Relaxed), 0);
    assert_eq!(changed_hits.swap(0, Ordering::Relaxed), 1);
    assert_eq!(added_hits.swap(0, Ordering::Relaxed), 1);
    Ok(())
}

#[test]
#[should_panic(expected = "sparse_read cannot alias a writable component")]
fn sparse_whole_pool_reader_cannot_alias_a_view_writer() {
    Schedule::default().add_page_query(
        QueryBuilder::new().sparse_read::<u64>().write::<u64>(),
        |_, _, _| {},
    );
}

#[test]
fn page_contract_rebinds_layout_world_and_storage_and_excludes_tableless_rows() -> anyhow::Result<()>
{
    use std::sync::Mutex;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut schedule = Schedule::default();
    let list = Arc::clone(&seen);
    let node = schedule.add_page_query(
        QueryBuilder::new().changed::<u32>().without::<u16>(),
        move |page, _, _| {
            let mut list = list.lock().unwrap();
            assert_eq!(page.changed_indices::<u32>().count(), page.ids().len());
            list.extend(page.read::<u32>().iter().copied());
        },
    );
    schedule.set_active_only(node, false);
    for policy in [crate::StoragePolicy::Table, crate::StoragePolicy::Sparse] {
        let mut w = World::new(Default::default(), 2)?;
        schedule.run(&mut w, warmup_ctx())?;
        w.register_component::<u32>().storage(policy);
        let a = w.spawn(Default::default())?;
        let b = w.spawn(Default::default())?;
        let empty = w.spawn(Default::default())?;
        w.insert_component(a, 10_u32);
        w.insert_bundle(b, (20_u32, 1_u16));
        schedule.run(&mut w, warmup_ctx())?;
        schedule.run(&mut w, warmup_ctx())?;
        assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), [10]);
        w.insert_component(a, true);
        w.insert_component(a, 12_u32);
        schedule.run(&mut w, warmup_ctx())?;
        assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), [12]);

        let mut negative = Schedule::default();
        let list = Arc::clone(&seen);
        let node = negative.add_page_query(
            QueryBuilder::new().without::<u16>().without::<u32>(),
            move |page, _, _| {
                list.lock()
                    .unwrap()
                    .extend(page.ids().iter().map(|e| e.index))
            },
        );
        negative.set_active_only(node, false);
        negative.run(&mut w, warmup_ctx())?;
        assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), [empty.index]);
        let mut replacement = World::new(Default::default(), 2)?;
        let fresh = replacement.spawn(Default::default())?;
        replacement.insert_component(fresh, 7u32);
        schedule.run(&mut replacement, warmup_ctx())?;
        assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), [7]);
    }
    Ok(())
}

#[test]
fn page_contract_sparse_scatter_and_dense_pair_keep_exact_indices_in_parallel() -> anyhow::Result<()>
{
    let mut w = World::new(Default::default(), 4)?;
    w.register_component::<i64>()
        .storage(crate::StoragePolicy::Sparse);
    let ids = w.spawn_batch((0..1100u32).map(|i| (Default::default(), (i, 0i32))))?;
    // Dense and sparse rows have inverse order. Adjacent table IDs cannot
    // be exposed as one contiguous sparse slice, even when a page is full.
    for (i, &id) in ids.iter().enumerate().rev() {
        w.set_entity_sim_active(id, i % 3 != 0);
        if i % 5 != 0 {
            w.insert_component(id, i as i64);
        }
    }
    let mut sched = Schedule::default();
    let a = sched.add_page_query(
        QueryBuilder::new()
            .read::<u32>()
            .write::<i64>()
            .write::<i32>(),
        |mut p, _, _| {
            let (src, s, d) = p.read_and_write2::<u32, i64, i32>();
            for ((&key, x), y) in src.iter().zip(s).zip(d) {
                assert_eq!(i64::from(key), *x);
                *x += 1;
                *y = key as i32 + 1;
            }
        },
    );
    sched.set_active_only(a, true);
    let b = sched.add_page_query(
        QueryBuilder::new()
            .read::<u32>()
            .sparse_read::<i64>()
            .with::<i64>(),
        |p, _, _| {
            let pool = p.sparse::<i64>().unwrap();
            for (&id, &v) in p.ids().iter().zip(p.read::<u32>()) {
                assert_eq!(pool.get(id), Some(&(i64::from(v) + 1)));
            }
        },
    );
    sched.set_active_only(b, true);
    assert_eq!(sched.stage_count(), 2);
    let pool = WorkerPool::new("sparse-scatter-test", 4);
    let before = w.change_tick();
    sched.run_parallel(&mut w, warmup_ctx(), &pool)?;
    let expected = ids
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 != 0 && i % 5 != 0)
        .count();
    assert_eq!(w.query_changed::<i64>(before).count(), expected);
    assert_eq!(w.query_changed::<i32>(before).count(), expected);
    assert_eq!(w.query_changed::<u32>(before).count(), 0);
    Ok(())
}
