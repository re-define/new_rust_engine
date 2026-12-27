use super::{CachePadded, JobBox, JobPriority, TaskContext};
use crossbeam_deque::{Injector, Steal, Stealer, Worker};
use engine_core::trace::Trace;
use parking_lot::{Condvar, Mutex};
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence},
    },
};

#[derive(Clone, Copy)]
struct ActiveWorker {
    pool_id: u64,
    index: usize,
    /// Valid for the lifetime of `worker_loop` on this OS thread (cleared by `WorkerThreadGuard`).
    local: *const Worker<JobBox>,
}

thread_local! {
    /// Identifies the active worker and its thread-owned Chase-Lev LIFO deque when executing on a
    /// `WorkerPool` thread.
    static CURRENT_WORKER: Cell<Option<ActiveWorker>> = const { Cell::new(None) };
}

struct WorkerThreadGuard;

impl WorkerThreadGuard {
    fn enter(pool_id: u64, index: usize, local: &Worker<JobBox>) -> Self {
        CURRENT_WORKER.with(|cell| {
            cell.set(Some(ActiveWorker {
                pool_id,
                index,
                local: local as *const Worker<JobBox>,
            }));
        });
        Self
    }
}

impl Drop for WorkerThreadGuard {
    fn drop(&mut self) {
        CURRENT_WORKER.with(|cell| cell.set(None));
    }
}

pub(crate) struct PoolShared {
    pub(crate) id: u64,
    pub(crate) worker_count: usize,
    pub(crate) spin_iters: u32,
    pub(crate) frame: AtomicU64,
    pub(crate) trace: Trace,
    /// Three global priority injectors: `[High, Normal, Background]`.
    pub(crate) injectors: [Injector<JobBox>; 3],
    /// Read-only list of sibling worker stealers populated before any worker starts polling.
    pub(crate) stealers: OnceLock<Vec<Stealer<JobBox>>>,
    pub(crate) shutdown: AtomicBool,
    pub(crate) sleeping: CachePadded<AtomicUsize>,
    pub(crate) park_lock: Mutex<()>,
    pub(crate) park_cv: Condvar,
    pub(crate) pinned_cores: AtomicUsize,
    pub(crate) executed_jobs: CachePadded<AtomicU64>,
    pub(crate) stolen_jobs: CachePadded<AtomicU64>,
    pub(crate) priority_counts: [CachePadded<AtomicU64>; 3],
}

impl PoolShared {
    #[inline]
    pub(crate) fn current_worker_index(&self) -> Option<usize> {
        CURRENT_WORKER.with(|cell| {
            cell.get()
                .and_then(|w| (w.pool_id == self.id).then_some(w.index))
        })
    }

    #[inline]
    fn with_current_local<R>(&self, f: impl FnOnce(&Worker<JobBox>) -> R) -> Option<R> {
        CURRENT_WORKER.with(|cell| {
            let w = cell.get()?;
            if w.pool_id != self.id {
                return None;
            }
            // SAFETY: `CURRENT_WORKER` is thread-local and only set inside `worker_loop` on the
            // thread that exclusively owns `local`, and cleared by `WorkerThreadGuard::drop`
            // before `local` is dropped. `Worker<T>::push` / `pop` take `&self` safely from the
            // owning thread.
            let local = unsafe { &*w.local };
            Some(f(local))
        })
    }

    #[inline]
    pub(crate) fn context_for(&self, worker_index: usize) -> TaskContext {
        TaskContext {
            worker_index,
            worker_count: self.worker_count,
            frame_index: self.frame.load(Ordering::Relaxed),
        }
    }

    /// Push a job onto the executing worker's local Chase-Lev LIFO deque when called from within
    /// this pool (for `High` / `Normal` priority), keeping L1/L2 cache hot and avoiding global
    /// injector CAS contention while idle siblings can work-steal from the FIFO bottom.
    /// Falls back to the global priority injector from external threads or for `Background` work.
    #[inline]
    pub(crate) fn enqueue_local_or_global(&self, job: JobBox) {
        let prio = job.priority.index();
        self.priority_counts[prio].fetch_add(1, Ordering::Relaxed);
        if job.priority != JobPriority::Background {
            let mut job = Some(job);
            if self
                .with_current_local(|local| local.push(job.take().unwrap()))
                .is_some()
            {
                self.wake_one();
                return;
            }
            self.injectors[prio].push(job.unwrap());
        } else {
            self.injectors[prio].push(job);
        }
        self.wake_one();
    }

    pub(crate) fn enqueue_batch_local_or_global(&self, jobs: impl IntoIterator<Item = JobBox>) {
        let mut count = 0usize;
        let mut jobs = Some(jobs);
        if self
            .with_current_local(|local| {
                for job in jobs.take().unwrap() {
                    let prio = job.priority.index();
                    self.priority_counts[prio].fetch_add(1, Ordering::Relaxed);
                    if job.priority != JobPriority::Background {
                        local.push(job);
                    } else {
                        self.injectors[prio].push(job);
                    }
                    count += 1;
                }
            })
            .is_some()
        {
            if count == 1 {
                self.wake_one();
            } else if count > 1 {
                self.wake_all();
            }
            return;
        }
        for job in jobs.unwrap() {
            let prio = job.priority.index();
            self.priority_counts[prio].fetch_add(1, Ordering::Relaxed);
            self.injectors[prio].push(job);
            count += 1;
        }
        if count == 1 {
            self.wake_one();
        } else if count > 1 {
            self.wake_all();
        }
    }

    pub(crate) fn enqueue_batch(&self, jobs: impl IntoIterator<Item = JobBox>) {
        self.enqueue_batch_local_or_global(jobs);
    }

    #[inline]
    pub(crate) fn wake_one(&self) {
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Relaxed) > 0 {
            let _guard = self.park_lock.lock();
            self.park_cv.notify_one();
        }
    }

    #[inline]
    pub(crate) fn wake_all(&self) {
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Relaxed) > 0 {
            let _guard = self.park_lock.lock();
            self.park_cv.notify_all();
        }
    }

    fn has_any_work(&self) -> bool {
        if self.injectors.iter().any(|inj| !inj.is_empty()) {
            return true;
        }
        if let Some(stealers) = self.stealers.get() {
            return stealers.iter().any(|s| !s.is_empty());
        }
        false
    }

    fn pop_inner(
        &self,
        worker_index: usize,
        pop_local: impl FnOnce() -> Option<JobBox>,
        steal_cursor: &mut usize,
    ) -> Option<JobBox> {
        if let Some(job) = steal_one(&self.injectors[JobPriority::High.index()]) {
            return Some(job);
        }
        if let Some(job) = pop_local() {
            return Some(job);
        }
        if let Some(job) = steal_one(&self.injectors[JobPriority::Normal.index()]) {
            return Some(job);
        }
        if let Some(job) = self.steal_from_siblings(worker_index, steal_cursor) {
            self.stolen_jobs.fetch_add(1, Ordering::Relaxed);
            return Some(job);
        }
        steal_one(&self.injectors[JobPriority::Background.index()])
    }

    /// Priority-ordered dequeue for a worker thread owning `local`:
    /// 1. Global `High` injector (immediate frame-critical preemption)
    /// 2. Own LIFO `local` deque (cache-warm fork-join locality)
    /// 3. Global `Normal` injector
    /// 4. Work-steal from sibling `stealers` (rotated round-robin victim probe)
    /// 5. Global `Background` injector
    fn pop_for_worker(
        &self,
        worker_index: usize,
        local: &Worker<JobBox>,
        steal_cursor: &mut usize,
    ) -> Option<JobBox> {
        self.pop_inner(worker_index, || local.pop(), steal_cursor)
    }

    /// Priority-ordered dequeue when a worker thread is inside a nested wait (`scope`/`wait`),
    /// preserving its exclusive `worker_index` and avoiding any deadlock even with 1 worker.
    pub(crate) fn pop_for_nested(
        &self,
        worker_index: usize,
        steal_cursor: &mut usize,
    ) -> Option<JobBox> {
        self.pop_inner(
            worker_index,
            || self.with_current_local(|local| local.pop()).flatten(),
            steal_cursor,
        )
    }

    fn steal_from_siblings(&self, self_index: usize, steal_cursor: &mut usize) -> Option<JobBox> {
        let stealers = self.stealers.get()?;
        let n = stealers.len();
        if n <= 1 {
            return None;
        }
        let start = *steal_cursor % n;
        for offset in 0..n {
            let victim = (start + offset) % n;
            if victim == self_index {
                continue;
            }
            if let Some(job) = steal_from_stealer(&stealers[victim]) {
                *steal_cursor = victim.wrapping_add(1);
                return Some(job);
            }
        }
        None
    }

    #[inline]
    pub(crate) fn execute_job(&self, worker_index: usize, job: JobBox) {
        let ctx = self.context_for(worker_index);
        self.executed_jobs.fetch_add(1, Ordering::Relaxed);
        // Never let an uncaught panic kill a worker thread; task wrappers capture and propagate
        // panics back to waiting scopes or `JobHandle::wait()`.
        let _ = catch_unwind(AssertUnwindSafe(|| (job.run)(ctx)));
    }
}

#[inline]
fn steal_one(injector: &Injector<JobBox>) -> Option<JobBox> {
    loop {
        match injector.steal() {
            Steal::Success(job) => return Some(job),
            Steal::Empty => return None,
            Steal::Retry => std::hint::spin_loop(),
        }
    }
}

#[inline]
fn steal_from_stealer(stealer: &Stealer<JobBox>) -> Option<JobBox> {
    loop {
        match stealer.steal() {
            Steal::Success(job) => return Some(job),
            Steal::Empty => return None,
            Steal::Retry => std::hint::spin_loop(),
        }
    }
}

pub(super) fn worker_loop(
    shared: Arc<PoolShared>,
    worker_index: usize,
    local: Worker<JobBox>,
    pin_core: Option<core_affinity::CoreId>,
) {
    if let Some(core_id) = pin_core
        && core_affinity::set_for_current(core_id)
    {
        shared.pinned_cores.fetch_add(1, Ordering::Relaxed);
    }
    let _worker_guard = WorkerThreadGuard::enter(shared.id, worker_index, &local);
    debug_assert!(shared.stealers.get().is_some());

    let mut steal_cursor = worker_index.wrapping_add(1);
    loop {
        if let Some(job) = shared.pop_for_worker(worker_index, &local, &mut steal_cursor) {
            shared.execute_job(worker_index, job);
            continue;
        }

        // Adaptive spin before parking so back-to-back frame waves wake in < 1 us.
        let mut found = None;
        for iter in 0..shared.spin_iters {
            std::hint::spin_loop();
            if (iter & 7) == 7 {
                if let Some(job) = shared.pop_for_worker(worker_index, &local, &mut steal_cursor) {
                    found = Some(job);
                    break;
                }
                if shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
            }
        }
        if let Some(job) = found {
            shared.execute_job(worker_index, job);
            continue;
        }

        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }

        let mut guard = shared.park_lock.lock();
        shared.sleeping.fetch_add(1, Ordering::SeqCst);
        if !shared.shutdown.load(Ordering::SeqCst) && !shared.has_any_work() {
            shared.park_cv.wait(&mut guard);
        }
        shared.sleeping.fetch_sub(1, Ordering::SeqCst);
        drop(guard);

        if shared.shutdown.load(Ordering::Acquire) && !shared.has_any_work() {
            break;
        }
    }
}
