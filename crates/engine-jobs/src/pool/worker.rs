use super::{CachePadded, JobBox, JobPriority, TaskContext};
use crossbeam_deque::{Injector, Steal, Stealer, Worker};
use engine_core::trace::Trace;
use parking_lot::{Condvar, Mutex};
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence},
    },
    thread,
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
        CURRENT_WORKER.set(Some(ActiveWorker {
            pool_id,
            index,
            local: local as *const Worker<JobBox>,
        }));
        Self
    }
}

impl Drop for WorkerThreadGuard {
    fn drop(&mut self) {
        CURRENT_WORKER.set(None);
    }
}

pub(crate) struct PoolShared {
    pub(crate) id: u64,
    pub(super) worker_count: usize,
    pub(super) spin_iters: u32,
    pub(crate) frame: AtomicU64,
    pub(crate) trace: Trace,
    /// Three global priority injectors: `[High, Normal, Background]`.
    pub(super) injectors: [Injector<JobBox>; 3],
    /// Read-only list of sibling worker stealers populated before any worker starts polling.
    pub(super) stealers: Vec<Stealer<JobBox>>,
    // The public pool plus jobs still gated by another pool's workers.
    pub(super) worker_leases: AtomicUsize,
    pub(super) shutdown: AtomicBool,
    pub(super) sleeping: CachePadded<AtomicUsize>,
    pub(super) park_lock: Mutex<()>,
    pub(super) park_cv: Condvar,
    pub(super) pinned_cores: AtomicUsize,
    pub(super) executed_jobs: CachePadded<AtomicU64>,
    pub(super) stolen_jobs: CachePadded<AtomicU64>,
    pub(super) priority_counts: [CachePadded<AtomicU64>; 3],
}

impl PoolShared {
    #[inline]
    fn current_worker_index(&self) -> Option<usize> {
        CURRENT_WORKER
            .get()
            .and_then(|w| (w.pool_id == self.id).then_some(w.index))
    }

    #[inline]
    fn with_optional_local<R>(&self, f: impl FnOnce(Option<&Worker<JobBox>>) -> R) -> R {
        let ptr = CURRENT_WORKER
            .get()
            .and_then(|w| (w.pool_id == self.id).then_some(w.local));
        // SAFETY: `CURRENT_WORKER` is thread-local, set only inside `worker_loop` on the
        // thread that exclusively owns `local`, and cleared by `WorkerThreadGuard::drop`
        // before `local` is dropped. `Worker<T>::push` / `pop` take `&self` safely from the
        // owning thread.
        let local = ptr.map(|p| unsafe { &*p });
        f(local)
    }

    #[inline]
    fn context_for(&self, worker_index: usize) -> TaskContext {
        TaskContext {
            worker_index,
            worker_count: self.worker_count,
            frame_index: self.frame.load(Ordering::Relaxed),
        }
    }

    #[inline]
    fn push_job(&self, local: Option<&Worker<JobBox>>, job: JobBox) {
        let prio = job.priority.index();
        self.priority_counts[prio].fetch_add(1, Ordering::Relaxed);
        if let Some(local) = local
            && job.priority != JobPriority::Background
        {
            local.push(job);
        } else {
            self.injectors[prio].push(job);
        }
    }

    /// Push a job onto the executing worker's local Chase-Lev LIFO deque when called from within
    /// this pool (for `High` / `Normal` priority), keeping L1/L2 cache hot and avoiding global
    /// injector CAS contention while idle siblings can work-steal from the FIFO bottom.
    /// Falls back to the global priority injector from external threads or for `Background` work.
    #[inline]
    pub(crate) fn enqueue_local_or_global(&self, job: JobBox) {
        self.with_optional_local(|local| self.push_job(local, job));
        self.wake_one();
    }

    pub(crate) fn enqueue_batch_local_or_global(&self, jobs: impl IntoIterator<Item = JobBox>) {
        let count = self.with_optional_local(|local| {
            let mut count = 0usize;
            for job in jobs {
                self.push_job(local, job);
                count += 1;
            }
            count
        });
        match count {
            0 => {}
            1 => self.wake_one(),
            _ => self.wake_all(),
        }
    }

    /// Block until `is_ready()` becomes true. If called on a worker belonging to this pool,
    /// actively pumps pool jobs using its own exclusive `worker_index` to guarantee zero nested
    /// deadlocks. External threads spin briefly and then park on `lock`/`cv` so workers keep
    /// exclusive ownership of `0..worker_count` indices.
    pub(crate) fn wait_until(&self, is_ready: impl Fn() -> bool, lock: &Mutex<()>, cv: &Condvar) {
        if is_ready() {
            return;
        }
        if let Some(worker_index) = self.current_worker_index() {
            let mut cursor = worker_index.wrapping_add(1);
            while !is_ready() {
                if let Some(job) = self.pop_for_nested(worker_index, &mut cursor) {
                    self.execute_job(worker_index, job);
                } else {
                    std::hint::spin_loop();
                    if !is_ready() {
                        thread::yield_now();
                    }
                }
            }
            return;
        }
        for _ in 0..self.spin_iters {
            if is_ready() {
                return;
            }
            std::hint::spin_loop();
        }
        let mut guard = lock.lock();
        while !is_ready() {
            cv.wait(&mut guard);
        }
    }

    #[inline]
    fn wake_one(&self) {
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Relaxed) > 0 {
            let _guard = self.park_lock.lock();
            self.park_cv.notify_one();
        }
    }

    #[inline]
    pub(super) fn wake_all(&self) {
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::Relaxed) > 0 {
            let _guard = self.park_lock.lock();
            self.park_cv.notify_all();
        }
    }

    fn has_any_work(&self) -> bool {
        self.injectors.iter().any(|inj| !inj.is_empty())
            || self.stealers.iter().any(|s| !s.is_empty())
    }

    fn pop_inner(
        &self,
        worker_index: usize,
        pop_local: impl FnOnce() -> Option<JobBox>,
        steal_cursor: &mut usize,
    ) -> Option<JobBox> {
        if let Some(job) = steal_retry(|| self.injectors[JobPriority::High.index()].steal()) {
            return Some(job);
        }
        if let Some(job) = pop_local() {
            return Some(job);
        }
        if let Some(job) = steal_retry(|| self.injectors[JobPriority::Normal.index()].steal()) {
            return Some(job);
        }
        if let Some(job) = self.steal_from_siblings(worker_index, steal_cursor) {
            self.stolen_jobs.fetch_add(1, Ordering::Relaxed);
            return Some(job);
        }
        steal_retry(|| self.injectors[JobPriority::Background.index()].steal())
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
    fn pop_for_nested(&self, worker_index: usize, steal_cursor: &mut usize) -> Option<JobBox> {
        self.pop_inner(
            worker_index,
            || self.with_optional_local(|local| local.and_then(Worker::pop)),
            steal_cursor,
        )
    }

    fn steal_from_siblings(&self, self_index: usize, steal_cursor: &mut usize) -> Option<JobBox> {
        let n = self.stealers.len();
        if n <= 1 {
            return None;
        }
        let start = *steal_cursor % n;
        for offset in 0..n {
            let victim = (start + offset) % n;
            if victim == self_index {
                continue;
            }
            if let Some(job) = steal_retry(|| self.stealers[victim].steal()) {
                *steal_cursor = victim.wrapping_add(1);
                return Some(job);
            }
        }
        None
    }

    #[inline]
    fn execute_job(&self, worker_index: usize, job: JobBox) {
        let ctx = self.context_for(worker_index);
        self.executed_jobs.fetch_add(1, Ordering::Relaxed);
        // Never let an uncaught panic kill a worker thread; task wrappers capture and propagate
        // panics back to waiting scopes or `JobHandle::wait()`.
        let _ = catch_unwind(AssertUnwindSafe(|| (job.run)(ctx)));
    }
}

#[inline]
fn steal_retry(mut f: impl FnMut() -> Steal<JobBox>) -> Option<JobBox> {
    loop {
        match f() {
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
