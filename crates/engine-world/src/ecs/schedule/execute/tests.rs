use super::*;
use crate::EntitySpawnDesc;
use engine_core::time::{EngineClock, FrameInput};
use glam::DVec3;
use std::sync::atomic::AtomicBool;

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

    let mut clock = EngineClock::default();
    let ctx = SystemContext {
        time: clock.advance(FrameInput::WARMUP),
        step_id: None,
        simulation_origin: DVec3::ZERO,
    };
    let pool = WorkerPool::new("ecs-wave-free-test", 4);
    sched.run_parallel(&mut world, ctx, &pool)?;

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

    let mut clock = EngineClock::default();
    let ctx = SystemContext {
        time: clock.advance(FrameInput::WARMUP),
        step_id: None,
        simulation_origin: DVec3::ZERO,
    };
    let pool = WorkerPool::new("set-order-test", 2);
    sched.run_parallel(&mut world, ctx, &pool)?;
    assert_eq!(world.component::<u32>(e), Some(&30));
    Ok(())
}

#[test]
fn over_64_systems_do_not_alias_contention_bits_and_added_changed_filter_exact_rows()
-> anyhow::Result<()> {
    use super::super::QueryBuilder;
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
    use super::super::QueryBuilder;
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
