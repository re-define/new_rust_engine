use crate::pool::{JobPriority, WorkerPool};
use parking_lot::{Condvar, Mutex};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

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
