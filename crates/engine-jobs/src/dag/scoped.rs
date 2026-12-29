use crate::pool::{
    JobBox, JobFn, JobPriority, PoolShared, ScopeBarrierGuard, ScopeLatch, TaskContext, WorkerPool,
};
use anyhow::{Result, bail};
use std::{
    cell::UnsafeCell,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

impl WorkerPool {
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
    task: Box<dyn FnOnce(TaskContext) + Send + 'scope>,
}

struct ValidatedGraph {
    indegree: Vec<u32>,
    dependents: Vec<Vec<usize>>,
    roots: Vec<usize>,
}

/// Compact lock-free runtime DAG node shared across workers until the scope latch hits 0.
struct RuntimeNode {
    name: &'static str,
    priority: JobPriority,
    remaining_deps: AtomicU32,
    dependents: Vec<usize>,
    // Exclusive handoff guaranteed by `remaining_deps.fetch_sub(1, AcqRel) == 1` (or root).
    task: UnsafeCell<Option<JobFn>>,
}

// SAFETY: `task` is read/taken strictly once by the unique thread whose `fetch_sub(1, AcqRel)`
// observes `1` (or on the spawning thread for root nodes with `indegree == 0`).
unsafe impl Sync for RuntimeNode {}

struct RuntimeDag {
    nodes: Vec<RuntimeNode>,
    latch: Arc<ScopeLatch>,
    frame: u64,
}

impl RuntimeDag {
    fn make_node_job(self: &Arc<Self>, shared: &Arc<PoolShared>, idx: usize) -> Option<JobBox> {
        let node = &self.nodes[idx];
        // SAFETY: Caller has exclusive ownership of `idx` (root node or `fetch_sub == 1`).
        let task = unsafe { (*node.task.get()).take() }?;
        let priority = node.priority;
        let name = node.name;
        let dag = Arc::clone(self);
        let shared = Arc::clone(shared);
        Some(JobBox {
            priority,
            run: Box::new(move |ctx| {
                let _span = shared.trace.frame(dag.frame).span("JobDAG", name);
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| task(ctx))) {
                    dag.latch.record_panic(payload);
                }
                dag.unlock_dependents(&shared, idx);
                dag.latch.complete_one();
            }),
        })
    }

    fn unlock_dependents(self: &Arc<Self>, shared: &Arc<PoolShared>, idx: usize) {
        let mut first_unlocked: Option<JobBox> = None;
        let mut extra_unlocked: Vec<JobBox> = Vec::new();
        for &dep_idx in &self.nodes[idx].dependents {
            if self.nodes[dep_idx]
                .remaining_deps
                .fetch_sub(1, Ordering::AcqRel)
                == 1
                && let Some(job) = self.make_node_job(shared, dep_idx)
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
            shared.enqueue_local_or_global(single);
        } else if !extra_unlocked.is_empty() {
            shared.enqueue_batch_local_or_global(extra_unlocked);
        }
    }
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
            task: Box::new(f),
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

    /// Validate indices, deduplicate edges, and verify acyclicity via Kahn's algorithm O(V + E).
    fn validate_graph(&mut self) -> Result<ValidatedGraph> {
        let n = self.nodes.len();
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
        let mut ready = Vec::with_capacity(n);
        for (i, &d) in check_deg.iter().enumerate() {
            if d == 0 {
                ready.push(i);
            }
        }
        let root_count = ready.len();
        let mut cursor = 0usize;
        while cursor < ready.len() {
            let u = ready[cursor];
            cursor += 1;
            for &v in &dependents[u] {
                check_deg[v] -= 1;
                if check_deg[v] == 0 {
                    ready.push(v);
                }
            }
        }
        if ready.len() != n {
            bail!(
                "cycle detected in ScopedJobGraph ({}/{n} nodes schedulable)",
                ready.len()
            );
        }
        ready.truncate(root_count);
        Ok(ValidatedGraph {
            indegree,
            dependents,
            roots: ready,
        })
    }

    fn execute(mut self) -> Result<()> {
        let n = self.nodes.len();
        if n == 0 {
            return Ok(());
        }

        let validated = self.validate_graph()?;
        let latch = Arc::new(ScopeLatch::new());
        latch.add(n);
        let frame = self.shared.frame.load(Ordering::Relaxed);

        let rt_nodes = self
            .nodes
            .into_iter()
            .zip(validated.indegree)
            .zip(validated.dependents)
            .map(|((node, indegree), dependents)| {
                // SAFETY: `ScopeBarrierGuard` blocks unconditionally before `execute()` returns
                // or unwinds, guaranteeing no worker retains references beyond `'scope`.
                let erased: JobFn = unsafe { std::mem::transmute(node.task) };
                RuntimeNode {
                    name: node.name,
                    priority: node.priority,
                    remaining_deps: AtomicU32::new(indegree),
                    dependents,
                    task: UnsafeCell::new(Some(erased)),
                }
            })
            .collect();

        let dag = Arc::new(RuntimeDag {
            nodes: rt_nodes,
            latch: Arc::clone(&latch),
            frame,
        });
        let guard = ScopeBarrierGuard::new(&self.shared, &latch);

        let root_jobs = validated
            .roots
            .iter()
            .filter_map(|&root| dag.make_node_job(&self.shared, root));
        self.shared.enqueue_batch_local_or_global(root_jobs);

        drop(guard);
        if let Some(panic) = latch.take_panic() {
            resume_unwind(panic);
        }
        Ok(())
    }
}
