//! Lock-free counter-based DAG task scheduling (`JobHandle<T>`, `JobDep`, `ScopedJobGraph`).
//!
//! Inspired by UE `UE::Tasks::FTask` and Naughty Dog's counter-driven Fiber/Job Graph:
//! - Downstream tasks register onto upstream `JobHeader` nodes with an `AtomicU32` dependency counter.
//! - The exact worker thread that completes the last prerequisite (`1 -> 0`) immediately dispatches
//!   the newly unblocked task at its configured `JobPriority` — zero global wave barriers, zero polling.

mod scoped;
#[cfg(test)]
mod tests;

pub use scoped::{JobNodeId, ScopedJobGraph};

use crate::pool::{JobBox, JobPriority, PoolShared, TaskContext, WorkerPool};
use parking_lot::{Condvar, Mutex};
use std::{
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

type TriggerFn = Box<dyn FnOnce() + Send + 'static>;

enum DepState {
    Pending(Vec<TriggerFn>),
    Completed,
}

/// Shared type-erased completion & dependency header for a launched DAG job.
struct JobHeader {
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
        shared.wait_until(
            || self.done.load(Ordering::Acquire),
            &self.wait_lock,
            &self.wait_cv,
        );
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
}
