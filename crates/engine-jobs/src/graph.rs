use crate::pool::{TaskContext, WorkerPool};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, AtomicUsize, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskPriority {
    FrameCritical,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskHandle(pub u32);

struct GraphNode {
    #[allow(dead_code)]
    name: &'static str,
    priority: TaskPriority,
    func: Mutex<Option<Box<dyn FnOnce(TaskContext) + Send + 'static>>>,
    unmet_deps: AtomicU32,
    dependents: Vec<u32>,
}

/// Dependency-driven DAG task graph executed across `WorkerPool`.
/// When a prerequisite finishes, it atomically decrements dependents' counters
/// and schedules ready nodes immediately with zero global graph lock.
pub struct TaskGraph {
    nodes: Vec<GraphNode>,
}

impl Default for TaskGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskGraph {
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    pub fn add_task(
        &mut self,
        name: &'static str,
        priority: TaskPriority,
        f: impl FnOnce(TaskContext) + Send + 'static,
    ) -> TaskHandle {
        let id = self.nodes.len() as u32;
        self.nodes.push(GraphNode {
            name,
            priority,
            func: Mutex::new(Some(Box::new(f))),
            unmet_deps: AtomicU32::new(0),
            dependents: Vec::new(),
        });
        TaskHandle(id)
    }

    pub fn add_dependency(&mut self, prerequisite: TaskHandle, dependent: TaskHandle) {
        assert_ne!(prerequisite, dependent, "self-dependency in TaskGraph");
        self.nodes[prerequisite.0 as usize].dependents.push(dependent.0);
        self.nodes[dependent.0 as usize]
            .unmet_deps
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn execute_and_wait(self, pool: &WorkerPool) {
        let total = self.nodes.len();
        if total == 0 {
            return;
        }
        let shared = Arc::new(GraphRun {
            nodes: self.nodes,
            remaining: AtomicUsize::new(total),
        });

        let roots: Vec<u32> = shared
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| (n.unmet_deps.load(Ordering::Relaxed) == 0).then_some(i as u32))
            .collect();
        assert!(!roots.is_empty(), "TaskGraph contains a dependency cycle");

        for root in roots {
            schedule_node(Arc::clone(&shared), root, pool);
        }

        while shared.remaining.load(Ordering::Acquire) > 0 {
            std::thread::yield_now();
        }
    }
}

struct GraphRun {
    nodes: Vec<GraphNode>,
    remaining: AtomicUsize,
}

fn schedule_node(run: Arc<GraphRun>, idx: u32, pool: &WorkerPool) {
    let prio = run.nodes[idx as usize].priority;
    // SAFETY: `pool` outlives `execute_and_wait`, which joins all remaining nodes before returning.
    let pool_ptr = pool as *const WorkerPool as usize;
    let runner = move |ctx: TaskContext| {
        let f = run.nodes[idx as usize].func.lock().unwrap().take();
        if let Some(f) = f {
            f(ctx);
        }
        let pool_ref = unsafe { &*(pool_ptr as *const WorkerPool) };
        for &dep in &run.nodes[idx as usize].dependents {
            if run.nodes[dep as usize]
                .unmet_deps
                .fetch_sub(1, Ordering::AcqRel)
                == 1
            {
                schedule_node(Arc::clone(&run), dep, pool_ref);
            }
        }
        run.remaining.fetch_sub(1, Ordering::Release);
    };

    match prio {
        TaskPriority::FrameCritical => pool.spawn_high(runner),
        TaskPriority::Background => pool.spawn_background(runner),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dag_respects_dependencies() {
        let pool = WorkerPool::new("dag-test", 4);
        let order = Arc::new(Mutex::new(Vec::<u32>::new()));
        let mut g = TaskGraph::new();

        let o1 = Arc::clone(&order);
        let t1 = g.add_task("a", TaskPriority::FrameCritical, move |_| {
            o1.lock().unwrap().push(1);
        });
        let o2 = Arc::clone(&order);
        let t2 = g.add_task("b", TaskPriority::FrameCritical, move |_| {
            o2.lock().unwrap().push(2);
        });
        let o3 = Arc::clone(&order);
        let t3 = g.add_task("c", TaskPriority::FrameCritical, move |_| {
            o3.lock().unwrap().push(3);
        });

        g.add_dependency(t1, t2);
        g.add_dependency(t2, t3);
        g.execute_and_wait(&pool);

        assert_eq!(*order.lock().unwrap(), vec![1, 2, 3]);
    }
}
