//! Lock-free counter-based DAG task scheduling (`JobHandle<T>`, `JobDep`, `ScopedJobGraph`).
//!
//! Inspired by UE `UE::Tasks::FTask` and Naughty Dog's counter-driven Fiber/Job Graph:
//! - Downstream tasks register onto upstream `JobHeader` nodes with an `AtomicU32` dependency counter.
//! - The exact worker thread that completes the last prerequisite (`1 -> 0`) immediately dispatches
//!   the newly unblocked task at its configured `JobPriority` — zero global wave barriers, zero polling.

use crate::pool::{JobBox, JobFn, JobPriority, PoolShared, ScopeLatch, TaskContext, WorkerPool};
use anyhow::{Result, bail};
use parking_lot::{Condvar, Mutex};
use std::{
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
};

type TriggerFn = Box<dyn FnOnce() + Send + 'static>;

enum DepState {
    Pending(Vec<TriggerFn>),
    Completed,
}

/// Shared type-erased completion & dependency header for a launched DAG job.
pub(crate) struct JobHeader {
    done: AtomicBool,
    wait_lock: Mutex<()>,
    wait_cv: Condvar,
    dependents: Mutex<DepState>,
}

impl JobHeader {
    fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            wait_lock: Mutex::new(()),
            wait_cv: Condvar::new(),
            dependents: Mutex::new(DepState::Pending(Vec::new())),
        }
    }

    #[inline]
    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Register `trigger` to run when this job completes. Returns `true` if already completed
    /// (in which case `trigger` is NOT stored and the caller should decrement immediately).
    fn register_dependent(&self, trigger: TriggerFn) -> bool {
        if self.done.load(Ordering::Acquire) {
            return true;
        }
        let mut state = self.dependents.lock();
        match &mut *state {
            DepState::Pending(list) => {
                list.push(trigger);
                false
            }
            DepState::Completed => true,
        }
    }

    /// Mark this job completed, wake all waiters, and trigger all downstream DAG dependents.
    fn finish(&self) {
        let ready = {
            let mut state = self.dependents.lock();
            match std::mem::replace(&mut *state, DepState::Completed) {
                DepState::Pending(list) => list,
                DepState::Completed => Vec::new(),
            }
        };
        self.done.store(true, Ordering::Release);
        {
            let _guard = self.wait_lock.lock();
            self.wait_cv.notify_all();
        }
        for trigger in ready {
            trigger();
        }
    }

    fn wait(&self, shared: &PoolShared) {
        if self.done.load(Ordering::Acquire) {
            return;
        }
        if let Some(worker_index) = shared.current_worker_index() {
            let mut cursor = worker_index.wrapping_add(1);
            while !self.done.load(Ordering::Acquire) {
                if let Some(job) = shared.pop_for_nested(worker_index, &mut cursor) {
                    shared.execute_job(worker_index, job);
                } else {
                    std::hint::spin_loop();
                    if !self.done.load(Ordering::Acquire) {
                        thread::yield_now();
                    }
                }
            }
            return;
        }
        for _ in 0..shared.spin_iters {
            if self.done.load(Ordering::Acquire) {
                return;
            }
            std::hint::spin_loop();
        }
        let mut guard = self.wait_lock.lock();
        while !self.done.load(Ordering::Acquire) {
            self.wait_cv.wait(&mut guard);
        }
    }
}

/// Type-erased dependency token extracted from any `JobHandle<T>` (`handle.as_dep()`),
/// allowing heterogeneous upstream jobs to gate a shared downstream job.
#[derive(Clone)]
pub struct JobDep {
    header: Arc<JobHeader>,
}

/// Pending job packet waiting on `pending_deps` upstream prerequisites to reach 0.
struct PendingJob {
    pending_deps: AtomicU32,
    shared: Arc<PoolShared>,
    job: Mutex<Option<JobBox>>,
}

impl PendingJob {
    fn satisfy_one(&self) {
        if self.pending_deps.fetch_sub(1, Ordering::AcqRel) == 1
            && let Some(job) = self.job.lock().take()
        {
            self.shared.enqueue_local_or_global(job);
        }
    }
}

/// Asynchronous handle to a launched DAG job producing `T`.
pub struct JobHandle<T: Send + 'static> {
    shared: Arc<PoolShared>,
    header: Arc<JobHeader>,
    output: Arc<Mutex<Option<std::thread::Result<T>>>>,
}

impl<T: Send + 'static> JobHandle<T> {
    /// Extract a type-erased prerequisite handle to pass into `WorkerPool::launch_after`.
    #[inline]
    pub fn as_dep(&self) -> JobDep {
        JobDep {
            header: Arc::clone(&self.header),
        }
    }

    /// Non-blocking completion probe.
    #[inline]
    pub fn is_done(&self) -> bool {
        self.header.is_done()
    }

    /// Wait for the job to complete and consume its output `T`, propagating any panic payload.
    pub fn wait(self) -> T {
        self.header.wait(&self.shared);
        match self
            .output
            .lock()
            .take()
            .expect("completed job must write output")
        {
            Ok(val) => val,
            Err(payload) => resume_unwind(payload),
        }
    }
}

impl WorkerPool {
    /// Launch a standalone `'static` job at `JobPriority::Normal`, returning its `JobHandle<T>`.
    pub fn launch<T: Send + 'static>(
        &self,
        f: impl FnOnce(TaskContext) -> T + Send + 'static,
    ) -> JobHandle<T> {
        self.launch_with_priority(JobPriority::Normal, f)
    }

    /// Launch a standalone `'static` job at an explicit `JobPriority`.
    pub fn launch_with_priority<T: Send + 'static>(
        &self,
        priority: JobPriority,
        f: impl FnOnce(TaskContext) -> T + Send + 'static,
    ) -> JobHandle<T> {
        self.launch_after(priority, &[], f)
    }

    /// Launch a `'static` DAG job gated on arbitrary heterogeneous `prerequisites`.
    /// Dispatches automatically the instant its last prerequisite completes.
    pub fn launch_after<T: Send + 'static>(
        &self,
        priority: JobPriority,
        prerequisites: &[JobDep],
        f: impl FnOnce(TaskContext) -> T + Send + 'static,
    ) -> JobHandle<T> {
        let header = Arc::new(JobHeader::new());
        let output: Arc<Mutex<Option<std::thread::Result<T>>>> = Arc::new(Mutex::new(None));
        let h_exec = Arc::clone(&header);
        let out_exec = Arc::clone(&output);
        let job = JobBox {
            priority,
            run: Box::new(move |ctx| {
                let res = catch_unwind(AssertUnwindSafe(|| f(ctx)));
                *out_exec.lock() = Some(res);
                h_exec.finish();
            }),
        };

        if prerequisites.is_empty() {
            self.shared.enqueue_local_or_global(job);
        } else {
            // Start with `1 + prerequisites.len()` so registration finishes before dispatch can race.
            let pending = Arc::new(PendingJob {
                pending_deps: AtomicU32::new(1 + prerequisites.len() as u32),
                shared: Arc::clone(&self.shared),
                job: Mutex::new(Some(job)),
            });
            for dep in prerequisites {
                let p = Arc::clone(&pending);
                let already_done = dep.header.register_dependent(Box::new(move || {
                    p.satisfy_one();
                }));
                if already_done {
                    pending.satisfy_one();
                }
            }
            pending.satisfy_one();
        }

        JobHandle {
            shared: Arc::clone(&self.shared),
            header,
            output,
        }
    }

    /// Build and execute a scoped DAG whose nodes may borrow non-`'static` stack data (`'scope`).
    /// Validates acyclicity before dispatching; each node runs immediately once its own
    /// prerequisites finish (true asynchronous DAG execution without global wave barriers).
    pub fn scoped_dag<'env>(
        &self,
        build: impl FnOnce(&mut ScopedJobGraph<'_, 'env>),
    ) -> Result<()> {
        let mut graph = ScopedJobGraph {
            shared: Arc::clone(&self.shared),
            nodes: Vec::new(),
            _scope: PhantomData,
        };
        build(&mut graph);
        graph.execute()
    }
}

/// Stable node handle inside a `ScopedJobGraph`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JobNodeId(usize);

struct ScopedDagNode<'scope> {
    name: &'static str,
    priority: JobPriority,
    deps: Vec<JobNodeId>,
    task: Option<Box<dyn FnOnce(TaskContext) + Send + 'scope>>,
}

/// Declarative scoped DAG builder supporting arbitrary borrowed closures and per-node priorities.
pub struct ScopedJobGraph<'scope, 'env: 'scope> {
    shared: Arc<PoolShared>,
    nodes: Vec<ScopedDagNode<'scope>>,
    _scope: PhantomData<(&'scope mut &'scope (), &'env ())>,
}

impl<'scope, 'env> ScopedJobGraph<'scope, 'env> {
    /// Add a root DAG node with no prerequisites.
    pub fn add(
        &mut self,
        name: &'static str,
        priority: JobPriority,
        f: impl FnOnce(TaskContext) + Send + 'scope,
    ) -> JobNodeId {
        self.add_after(name, priority, &[], f)
    }

    /// Add a DAG node that runs as soon as every node in `deps` finishes.
    pub fn add_after(
        &mut self,
        name: &'static str,
        priority: JobPriority,
        deps: &[JobNodeId],
        f: impl FnOnce(TaskContext) + Send + 'scope,
    ) -> JobNodeId {
        let id = JobNodeId(self.nodes.len());
        self.nodes.push(ScopedDagNode {
            name,
            priority,
            deps: deps.to_vec(),
            task: Some(Box::new(f)),
        });
        id
    }

    /// Add an edge `before -> after` (`after` waits for `before`).
    pub fn add_edge(&mut self, before: JobNodeId, after: JobNodeId) {
        let node = &mut self.nodes[after.0];
        if !node.deps.contains(&before) {
            node.deps.push(before);
        }
    }

    fn execute(mut self) -> Result<()> {
        let n = self.nodes.len();
        if n == 0 {
            return Ok(());
        }

        // Validate indices, deduplicate deps, and verify acyclicity via Kahn's algorithm O(V + E).
        let mut indegree = vec![0u32; n];
        let mut dependents = vec![Vec::<usize>::new(); n];
        for (idx, node) in self.nodes.iter_mut().enumerate() {
            node.deps.sort_unstable_by_key(|d| d.0);
            node.deps.dedup();
            for &dep in &node.deps {
                if dep.0 >= n {
                    bail!(
                        "DAG node '{}' references out-of-bounds dependency {}",
                        node.name,
                        dep.0
                    );
                }
                if dep.0 == idx {
                    bail!("DAG cycle: node '{}' depends on itself", node.name);
                }
                dependents[dep.0].push(idx);
                indegree[idx] += 1;
            }
        }
        let mut check_deg = indegree.clone();
        let mut ready = Vec::new();
        for (i, &d) in check_deg.iter().enumerate() {
            if d == 0 {
                ready.push(i);
            }
        }
        let mut visited = 0usize;
        let mut cursor = 0usize;
        while cursor < ready.len() {
            let u = ready[cursor];
            cursor += 1;
            visited += 1;
            for &v in &dependents[u] {
                check_deg[v] -= 1;
                if check_deg[v] == 0 {
                    ready.push(v);
                }
            }
        }
        if visited != n {
            bail!("cycle detected in ScopedJobGraph ({visited}/{n} nodes schedulable)");
        }

        // Build compact lock-free atomic runtime DAG table shared across workers until `latch` hits 0.
        struct RuntimeNode {
            name: &'static str,
            priority: JobPriority,
            remaining_deps: AtomicU32,
            dependents: Vec<usize>,
            // Exclusive handoff guaranteed by `remaining_deps.fetch_sub(1, AcqRel) == 1` (or root).
            task: std::cell::UnsafeCell<Option<JobFn>>,
        }
        // SAFETY: `task` is read/taken strictly once by the unique thread whose `fetch_sub(1, AcqRel)`
        // observes `1` (or on the spawning thread for root nodes with `indegree == 0`).
        unsafe impl Sync for RuntimeNode {}
        struct RuntimeDag {
            nodes: Vec<RuntimeNode>,
            latch: Arc<ScopeLatch>,
            frame: u64,
        }

        let latch = Arc::new(ScopeLatch::new());
        latch.add(n);
        let frame = self.shared.frame.load(Ordering::Relaxed);

        let mut rt_nodes = Vec::with_capacity(n);
        for (idx, mut node) in self.nodes.into_iter().enumerate() {
            let boxed: Box<dyn FnOnce(TaskContext) + Send + 'scope> =
                node.task.take().expect("node task present");
            // SAFETY: `latch.wait(self.shared)` blocks unconditionally before `execute()` returns
            // or unwinds, guaranteeing no worker retains references beyond `'scope`.
            let erased: JobFn = unsafe { std::mem::transmute(boxed) };
            rt_nodes.push(RuntimeNode {
                name: node.name,
                priority: node.priority,
                remaining_deps: AtomicU32::new(indegree[idx]),
                dependents: std::mem::take(&mut dependents[idx]),
                task: std::cell::UnsafeCell::new(Some(erased)),
            });
        }

        let dag = Arc::new(RuntimeDag {
            nodes: rt_nodes,
            latch: Arc::clone(&latch),
            frame,
        });

        fn make_node_job(
            shared: &Arc<PoolShared>,
            dag: &Arc<RuntimeDag>,
            idx: usize,
        ) -> Option<JobBox> {
            let node = &dag.nodes[idx];
            // SAFETY: Caller has exclusive ownership of `idx` (root node or `fetch_sub == 1`).
            let task = unsafe { (*node.task.get()).take() }?;
            let priority = node.priority;
            let name = node.name;
            let dag_c = Arc::clone(dag);
            let shared_c = Arc::clone(shared);
            Some(JobBox {
                priority,
                run: Box::new(move |ctx| {
                    let _span = shared_c.trace.frame(dag_c.frame).span("JobDAG", name);
                    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| task(ctx))) {
                        dag_c.latch.record_panic(payload);
                    }
                    let mut first_unlocked: Option<JobBox> = None;
                    let mut extra_unlocked: Vec<JobBox> = Vec::new();
                    for &dep_idx in &dag_c.nodes[idx].dependents {
                        if dag_c.nodes[dep_idx]
                            .remaining_deps
                            .fetch_sub(1, Ordering::AcqRel)
                            == 1
                            && let Some(job) = make_node_job(&shared_c, &dag_c, dep_idx)
                        {
                            if let Some(first) = first_unlocked.take() {
                                extra_unlocked.push(first);
                                extra_unlocked.push(job);
                            } else if !extra_unlocked.is_empty() {
                                extra_unlocked.push(job);
                            } else {
                                first_unlocked = Some(job);
                            }
                        }
                    }
                    if let Some(single) = first_unlocked {
                        shared_c.enqueue_local_or_global(single);
                    } else if !extra_unlocked.is_empty() {
                        shared_c.enqueue_batch_local_or_global(extra_unlocked);
                    }
                    dag_c.latch.complete_one();
                }),
            })
        }

        // Wait-guard guarantees all in-flight DAG nodes drain even on unwind.
        struct DagWaitGuard {
            shared: Arc<PoolShared>,
            latch: Arc<ScopeLatch>,
        }
        impl Drop for DagWaitGuard {
            fn drop(&mut self) {
                self.latch.wait(&self.shared);
            }
        }
        let guard = DagWaitGuard {
            shared: Arc::clone(&self.shared),
            latch: Arc::clone(&latch),
        };

        let root_jobs: Vec<JobBox> = indegree
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d == 0).then_some(i))
            .filter_map(|root| make_node_job(&self.shared, &dag, root))
            .collect();
        self.shared.enqueue_batch_local_or_global(root_jobs);

        drop(guard);
        if let Some(panic) = latch.take_panic() {
            resume_unwind(panic);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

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
}
