use crate::pool::{JobPriority, WorkerPool};
use parking_lot::{Condvar, Mutex};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

fn wait_for(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(
            Instant::now() < deadline,
            "DAG completion or retirement timed out"
        );
        std::thread::yield_now();
    }
}

#[test]
fn late_foreign_dependencies_keep_the_target_alive_until_the_last_job_finishes() {
    let source = WorkerPool::new("source", 1);
    let target = WorkerPool::new("target", 1);
    let retired = Arc::downgrade(&target.shared);
    let (release, gate) = crossbeam_channel::bounded(2);
    let first_gate = gate.clone();
    let a = source.launch(move |_| {
        first_gate.recv_timeout(Duration::from_secs(5)).unwrap();
        17
    });
    let b = source.launch_after(JobPriority::Normal, &[a.as_dep()], move |_| {
        gate.recv_timeout(Duration::from_secs(5)).unwrap();
        23
    });
    let first = target.launch_after(JobPriority::Normal, &[a.as_dep()], move |ctx| {
        assert_eq!(std::thread::current().name(), Some("target-0"));
        assert_eq!(ctx.worker_index, 0);
        a.wait()
    });
    let second = target.launch_after(JobPriority::Normal, &[b.as_dep()], move |_| b.wait());
    let deps = [first.as_dep(), second.as_dep()];
    let tail = target.launch_after(JobPriority::High, &deps, move |_| {
        first.wait() + second.wait()
    });
    drop(target);
    release.send(()).unwrap();
    wait_for(|| deps[0].header.is_done());
    assert!(!deps[1].header.is_done());
    release.send(()).unwrap();
    wait_for(|| tail.is_done());
    assert_eq!(tail.wait(), 40);
    wait_for(|| retired.strong_count() == 0);
    assert!(deps[1].header.is_done());
}

#[test]
fn mixed_pool_prerequisites_forward_panics_and_retire_both_pools() {
    let a = WorkerPool::new("a", 1);
    let b = WorkerPool::new("b", 2);
    let retired_a = Arc::downgrade(&a.shared);
    let retired_b = Arc::downgrade(&b.shared);
    let (release, gate) = crossbeam_channel::bounded(1);
    let failing = a.launch(move |_| -> usize {
        gate.recv_timeout(Duration::from_secs(5)).unwrap();
        panic!("foreign failure");
    });
    let local = b.launch(|_| 31);
    let mixed = b.launch_after(
        JobPriority::Normal,
        &[local.as_dep(), failing.as_dep(), failing.as_dep()],
        move |_| {
            assert_eq!(local.wait(), 31);
            failing.wait()
        },
    );
    // The dependency graph is acyclic even though the two pools depend on each other.
    let returned = a.launch_after(JobPriority::Normal, &[mixed.as_dep()], move |_| {
        mixed.wait()
    });
    drop(a);
    drop(b);
    release.send(()).unwrap();
    wait_for(|| returned.is_done());
    let panic = catch_unwind(AssertUnwindSafe(|| returned.wait())).unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"foreign failure"));
    wait_for(|| retired_a.strong_count() == 0 && retired_b.strong_count() == 0);
}

#[test]
fn heterogeneous_dag_handles_respect_dependencies_and_propagate_values() {
    let pool = WorkerPool::new("dag-handles", 4);
    let a = pool.launch_with_priority(JobPriority::High, |_| 10_i32);
    let b = pool.launch_with_priority(JobPriority::Normal, |_| "hello".to_owned());

    let a_dep = a.as_dep();
    let b_dep = b.as_dep();
    let combined = pool.launch_after(JobPriority::High, &[a_dep, b_dep], move |_| {
        let x = a.wait();
        let s = b.wait();
        format!("{s}:{x}")
    });
    assert_eq!(combined.wait(), "hello:10");
}

#[test]
fn scoped_dag_runs_diamond_asynchronously_with_borrowed_state_and_detects_cycles() {
    let pool = WorkerPool::new("scoped-dag", 4);
    let log = Mutex::new(Vec::<&'static str>::new());
    let counter = AtomicUsize::new(0);

    pool.scoped_dag(|dag| {
        let root = dag.add("Root", JobPriority::High, |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            log.lock().push("Root");
        });
        let left = dag.add_after("Left", JobPriority::Normal, &[root], |_| {
            assert!(counter.load(Ordering::SeqCst) >= 1);
            counter.fetch_add(10, Ordering::SeqCst);
            log.lock().push("Left");
        });
        let right = dag.add_after("Right", JobPriority::Normal, &[root], |_| {
            assert!(counter.load(Ordering::SeqCst) >= 1);
            counter.fetch_add(100, Ordering::SeqCst);
            log.lock().push("Right");
        });
        let _join = dag.add_after("Join", JobPriority::High, &[left, right], |_| {
            assert_eq!(counter.load(Ordering::SeqCst), 111);
            log.lock().push("Join");
        });
    })
    .unwrap();

    let trace = log.into_inner();
    assert_eq!(trace.first().copied(), Some("Root"));
    assert_eq!(trace.last().copied(), Some("Join"));
    assert_eq!(trace.len(), 4);

    // Cycle detection rejects cyclic graphs cleanly.
    let cycle = pool.scoped_dag(|dag| {
        let a = dag.add("A", JobPriority::Normal, |_| {});
        let b = dag.add_after("B", JobPriority::Normal, &[a], |_| {});
        dag.add_edge(b, a);
    });
    assert!(cycle.is_err());
}

#[test]
fn scoped_dag_unblocks_independent_branch_without_global_wave_barrier() {
    let pool = WorkerPool::new("wave-free", 2);
    let branch_d_done = Arc::new((Mutex::new(false), Condvar::new()));
    let d_signal = Arc::clone(&branch_d_done);
    let a_wait = Arc::clone(&branch_d_done);

    // Branch A blocks until Branch C -> D completes! A lockstep wave barrier would deadlock,
    // proving our counter-based DAG triggers D immediately after C finishes.
    pool.scoped_dag(|dag| {
        let _a = dag.add("BlockedA", JobPriority::Normal, move |_| {
            let mut done = a_wait.0.lock();
            while !*done {
                a_wait.1.wait(&mut done);
            }
        });
        let c = dag.add("FastC", JobPriority::High, |_| {});
        let _d = dag.add_after("FastD", JobPriority::High, &[c], move |_| {
            let mut done = d_signal.0.lock();
            *done = true;
            d_signal.1.notify_all();
        });
    })
    .unwrap();
    assert!(*branch_d_done.0.lock());
}

#[test]
fn dag_handle_and_scoped_dag_propagate_panics_cleanly() {
    let pool = WorkerPool::new("dag-panic", 2);
    let bad = pool.launch(|_| -> i32 { panic!("boom-handle") });
    let res = catch_unwind(AssertUnwindSafe(|| bad.wait()));
    assert!(res.is_err());

    let scoped_res = catch_unwind(AssertUnwindSafe(|| {
        let _ = pool.scoped_dag(|dag| {
            let a = dag.add("A", JobPriority::High, |_| panic!("boom-dag"));
            let _b = dag.add_after("B", JobPriority::Normal, &[a], |_| {});
        });
    }));
    assert!(scoped_res.is_err());

    // Pool stays healthy after panics.
    assert_eq!(pool.launch(|_| 42).wait(), 42);
}
