use super::*;
use parking_lot::{Condvar, Mutex};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

#[test]
fn parallel_for_visits_each_index_once_including_partial_chunks() {
    let pool = WorkerPool::new("test-worker", 4);
    for count in [0, 63, 64, 65, 10_000] {
        let visits: Vec<_> = (0..count).map(|_| AtomicUsize::new(0)).collect();
        pool.parallel_for(count, 64, |i, ctx| {
            assert!(ctx.worker_index < ctx.worker_count);
            visits[i].fetch_add(1, Ordering::Relaxed);
        });
        for (i, seen) in visits.into_iter().enumerate() {
            assert_eq!(seen.into_inner(), 1, "index {i} of {count}");
        }
    }
}

#[test]
fn ordered_chunks_handle_errors_and_nested_use() {
    let pool = WorkerPool::new("bounded", 3);
    let items: Vec<_> = (0..17).collect();
    let out = pool
        .try_map_chunks(&items, |c, _| Ok::<_, ()>(c.to_vec()))
        .unwrap();
    assert_eq!(out.concat(), items);
    let err = pool.try_map_chunks(&items, |c, _| if c.contains(&7) { Err(7) } else { Ok(()) });
    assert_eq!(err, Err(7));
    let mut values = vec![0; 32];
    let n = pool.count_chunks_mut(&mut values, 3, |part| {
        pool.parallel_for(2, 1, |_, ctx| assert!(ctx.worker_index < 3));
        part.fill(2);
        part.len()
    });
    assert_eq!((n, values), (32, vec![2; 32]));
}

#[test]
fn single_worker_nested_scope_never_deadlocks() {
    let pool = WorkerPool::new("single", 1);
    let total = AtomicUsize::new(0);
    pool.scope(|outer| {
        outer.spawn(|ctx| {
            assert_eq!(ctx.worker_index, 0);
            pool.parallel_for(16, 4, |i, inner_ctx| {
                assert_eq!(inner_ctx.worker_index, 0);
                total.fetch_add(i, Ordering::Relaxed);
            });
        });
    });
    assert_eq!(total.load(Ordering::SeqCst), (0..16).sum::<usize>());
}

#[test]
fn panic_is_propagated_and_pool_is_reusable() {
    let pool = WorkerPool::new("panic", 2);
    let result = catch_unwind(AssertUnwindSafe(|| {
        pool.parallel_for(32, 1, |i, _| assert_ne!(i, 7));
    }));
    assert!(result.is_err());
    assert_eq!(
        pool.try_map_chunks(&[1], |c, _| Ok::<_, ()>(c[0])),
        Ok(vec![1])
    );
    let mut vals = vec![10, 20, 30, 40];
    let sums = pool
        .try_map_mut(&mut vals, |v, _| {
            *v += 1;
            Ok::<_, ()>(*v)
        })
        .unwrap();
    assert_eq!(vals, vec![11, 21, 31, 41]);
    assert_eq!(sums, vec![11, 21, 31, 41]);
}

#[test]
fn panicking_factory_drains_the_published_prefix_and_propagates() {
    // Bound the wait even if an unsubmitted job is left on the scope latch.
    let (tx, rx) = crossbeam_channel::bounded(1);
    let producer = thread::spawn(move || {
        let mut config = PoolConfig::new("factory", 1);
        config.spin_iters = 0;
        let pool = WorkerPool::from_config(config);
        for stop in [0, 2] {
            let completed = AtomicUsize::new(0);
            let result = catch_unwind(AssertUnwindSafe(|| {
                pool.scope(|s| {
                    s.spawn_n_with_priority(JobPriority::Normal, 4, |i| {
                        if i == stop {
                            panic!("factory failed");
                        }
                        |_| {
                            completed.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                });
            }));
            let panic = result.unwrap_err();
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"factory failed"));
            assert_eq!(completed.into_inner(), stop);
        }
        tx.send(pool.launch(|ctx| ctx.worker_index).wait()).unwrap();
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(0));
    producer.join().unwrap();
}

#[test]
fn high_priority_preempts_queued_background_jobs_and_core_affinity_works() {
    let pool = WorkerPool::from_config(
        PoolConfig::new("prio", 1).with_affinity(CoreAffinityPolicy::PinAll),
    );
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    // Hold the single worker busy while queueing Background then High jobs.
    let gate_blocker = Arc::clone(&gate);
    let blocker = pool.launch_with_priority(JobPriority::Normal, move |_| {
        let mut open = gate_blocker.0.lock();
        while !*open {
            gate_blocker.1.wait(&mut open);
        }
    });

    // Give worker time to pick up `blocker`.
    thread::sleep(std::time::Duration::from_millis(5));

    let o_bg = Arc::clone(&order);
    let bg = pool.launch_with_priority(JobPriority::Background, move |_| {
        o_bg.lock().push("background");
    });
    let o_hi = Arc::clone(&order);
    let hi = pool.launch_with_priority(JobPriority::High, move |_| {
        o_hi.lock().push("high");
    });

    {
        let mut open = gate.0.lock();
        *open = true;
        gate.1.notify_all();
    }
    blocker.wait();
    hi.wait();
    bg.wait();

    assert_eq!(*order.lock(), vec!["high", "background"]);
    let stats = pool.stats();
    assert_eq!(stats.high_priority_jobs, 1);
    assert_eq!(stats.background_priority_jobs, 1);
    assert!(stats.executed_jobs >= 3);
}

#[test]
fn worker_spawned_children_use_local_deque_and_trigger_work_stealing() {
    let pool = WorkerPool::new("steal", 4);
    let done = AtomicUsize::new(0);
    // Launch a single root job on one worker that fans out a heavy batch of child tasks onto
    // its own Chase-Lev local deque while busy-working so sibling workers steal from its FIFO end.
    pool.scope(|outer| {
        outer.spawn(|_| {
            pool.scope(|s| {
                for _ in 0..64 {
                    s.spawn(|_| {
                        let mut acc = 0u64;
                        for k in 0..20_000u64 {
                            acc = acc.wrapping_add(std::hint::black_box(k));
                        }
                        std::hint::black_box(acc);
                        done.fetch_add(1, Ordering::Relaxed);
                    });
                }
            });
        });
    });

    assert_eq!(done.load(Ordering::SeqCst), 64);
    assert!(
        pool.stats().stolen_jobs > 0,
        "expected sibling workers to steal jobs pushed onto producer's local deque, stats={:?}",
        pool.stats()
    );
}
