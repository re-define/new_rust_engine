//! Chase-Lev work-stealing multi-priority `WorkerPool` with `parking_lot` adaptive spin-park
//! wakeups, optional OS core affinity pinning (`core_affinity`), strict per-worker index ownership
//! (safe for Vulkan per-worker `VkCommandPool`s), and sound panic-propagating scoped parallelism.

use crossbeam_deque::{Injector, Steal, Stealer, Worker};
use engine_core::trace::Trace;
use parking_lot::{Condvar, Mutex};
use std::{
    any::Any,
    cell::Cell,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence},
    },
    thread::{self, JoinHandle},
};

/// Execution priority tier for submitted jobs (`High` preempts `Normal`, which preempts `Background`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum JobPriority {
    /// Critical frame-path work (Vulkan secondary command recording, active UAF/Mover/ECS waves).
    High = 0,
    /// Standard frame or async work.
    #[default]
    Normal = 1,
    /// Low-priority background work (offline baking, prefetch, non-urgent rebuilds).
    Background = 2,
}

impl JobPriority {
    #[inline]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

/// CPU core pinning policy for worker threads (`core_affinity`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoreAffinityPolicy {
    /// Leave thread placement to the OS scheduler (default for lightweight/test pools).
    #[default]
    None,
    /// Pin workers round-robin sequentially starting at OS core index `0`.
    PinAll,
    /// Pin workers round-robin sequentially starting at OS core index `offset`.
    PinOffset(usize),
    /// Spread workers across distinct physical cores first (stride-2 even logical IDs on SMT CPUs,
    /// falling back to odd SMT siblings only after all physical cores are covered), starting at
    /// physical-core index `offset`. Eliminates intra-pool SMT ALU/L1 contention on Zen/Intel CPUs.
    SpreadPhysical(usize),
}

/// Construction configuration for a `WorkerPool`.
#[derive(Clone)]
pub struct PoolConfig {
    pub name_prefix: String,
    pub num_workers: usize,
    pub affinity: CoreAffinityPolicy,
    /// Adaptive `spin_loop()` iterations before parking on `parking_lot::Condvar`.
    pub spin_iters: u32,
    pub trace: Trace,
}

impl PoolConfig {
    pub fn new(name_prefix: impl Into<String>, num_workers: usize) -> Self {
        Self {
            name_prefix: name_prefix.into(),
            num_workers: num_workers.max(1),
            affinity: CoreAffinityPolicy::None,
            spin_iters: 32,
            trace: Trace::default(),
        }
    }

    pub fn with_trace(mut self, trace: Trace) -> Self {
        self.trace = trace;
        self
    }

    pub fn with_affinity(mut self, affinity: CoreAffinityPolicy) -> Self {
        self.affinity = affinity;
        self
    }

    pub fn with_spin_iters(mut self, spin_iters: u32) -> Self {
        self.spin_iters = spin_iters;
        self
    }
}

/// Execution context passed to every job running on a `WorkerPool` thread.
/// `worker_index` is guaranteed strictly unique to the executing OS worker thread (`0..worker_count`),
/// making it safe to index per-worker resources such as Vulkan `VkCommandPool`s without locks.
#[derive(Clone, Copy, Debug)]
pub struct TaskContext {
    pub worker_index: usize,
    pub worker_count: usize,
    pub frame_index: u64,
}

/// Live telemetry snapshot from a `WorkerPool`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    pub workers: usize,
    pub pinned_cores: usize,
    pub executed_jobs: u64,
    pub stolen_jobs: u64,
    pub high_priority_jobs: u64,
    pub normal_priority_jobs: u64,
    pub background_priority_jobs: u64,
}

pub(crate) type JobFn = Box<dyn FnOnce(TaskContext) + Send + 'static>;

pub(crate) struct JobBox {
    pub(crate) priority: JobPriority,
    pub(crate) run: JobFn,
}

static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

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
    pub(crate) sleeping: AtomicUsize,
    pub(crate) park_lock: Mutex<()>,
    pub(crate) park_cv: Condvar,
    pub(crate) pinned_cores: AtomicUsize,
    pub(crate) executed_jobs: AtomicU64,
    pub(crate) stolen_jobs: AtomicU64,
    pub(crate) priority_counts: [AtomicU64; 3],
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
        if self.sleeping.load(Ordering::SeqCst) > 0 {
            let _guard = self.park_lock.lock();
            self.park_cv.notify_one();
        }
    }

    #[inline]
    pub(crate) fn wake_all(&self) {
        fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::SeqCst) > 0 {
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
        if let Some(job) = steal_one(&self.injectors[JobPriority::High.index()]) {
            return Some(job);
        }
        if let Some(job) = local.pop() {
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

    /// Priority-ordered dequeue when a worker thread is inside a nested wait (`scope`/`wait`),
    /// preserving its exclusive `worker_index` and avoiding any deadlock even with 1 worker.
    pub(crate) fn pop_for_nested(
        &self,
        worker_index: usize,
        steal_cursor: &mut usize,
    ) -> Option<JobBox> {
        if let Some(job) = steal_one(&self.injectors[JobPriority::High.index()]) {
            return Some(job);
        }
        if let Some(Some(job)) = self.with_current_local(|local| local.pop()) {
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

fn worker_loop(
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

    // Wait until `stealers` vector is published by the pool constructor.
    while shared.stealers.get().is_none() {
        std::hint::spin_loop();
    }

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

/// Multi-priority Chase-Lev work-stealing job pool with optional OS core pinning.
pub struct WorkerPool {
    pub(crate) shared: Arc<PoolShared>,
    threads: Vec<JoinHandle<()>>,
    pub trace: Trace,
}

impl WorkerPool {
    pub fn new(name_prefix: &str, num_workers: usize) -> Self {
        Self::from_config(PoolConfig::new(name_prefix, num_workers))
    }

    pub fn with_trace(name_prefix: &str, num_workers: usize, trace: Trace) -> Self {
        Self::from_config(PoolConfig::new(name_prefix, num_workers).with_trace(trace))
    }

    pub fn from_config(cfg: PoolConfig) -> Self {
        let num_workers = cfg.num_workers.max(1);
        let shared = Arc::new(PoolShared {
            id: NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed),
            worker_count: num_workers,
            spin_iters: cfg.spin_iters,
            frame: AtomicU64::new(0),
            trace: cfg.trace.clone(),
            injectors: [Injector::new(), Injector::new(), Injector::new()],
            stealers: OnceLock::new(),
            shutdown: AtomicBool::new(false),
            sleeping: AtomicUsize::new(0),
            park_lock: Mutex::new(()),
            park_cv: Condvar::new(),
            pinned_cores: AtomicUsize::new(0),
            executed_jobs: AtomicU64::new(0),
            stolen_jobs: AtomicU64::new(0),
            priority_counts: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
        });

        let available_cores = match cfg.affinity {
            CoreAffinityPolicy::None => None,
            CoreAffinityPolicy::PinAll
            | CoreAffinityPolicy::PinOffset(_)
            | CoreAffinityPolicy::SpreadPhysical(_) => {
                core_affinity::get_core_ids().filter(|c| !c.is_empty())
            }
        };

        let mut local_workers = Vec::with_capacity(num_workers);
        let mut stealers = Vec::with_capacity(num_workers);
        for _ in 0..num_workers {
            let w = Worker::new_lifo();
            stealers.push(w.stealer());
            local_workers.push(w);
        }
        let _ = shared.stealers.set(stealers);

        let mut threads = Vec::with_capacity(num_workers);
        for (idx, local) in local_workers.into_iter().enumerate() {
            let pin_core = available_cores.as_ref().map(|cores| match cfg.affinity {
                CoreAffinityPolicy::PinAll => cores[idx % cores.len()],
                CoreAffinityPolicy::PinOffset(off) => cores[(off + idx) % cores.len()],
                CoreAffinityPolicy::SpreadPhysical(phys_off) => {
                    // On SMT CPUs (even logical count >= 4), visit all even logical IDs (one per
                    // physical core) before wrapping onto odd SMT sibling threads.
                    let n = cores.len();
                    if n >= 4 && n.is_multiple_of(2) {
                        let phys_count = n / 2;
                        let slot = phys_off + idx;
                        let pass = (slot / phys_count) % 2;
                        let phys = slot % phys_count;
                        cores[(phys * 2 + pass) % n]
                    } else {
                        cores[(phys_off + idx) % n]
                    }
                }
                CoreAffinityPolicy::None => unreachable!(),
            });
            let s = Arc::clone(&shared);
            let name = format!("{}-{idx}", cfg.name_prefix);
            threads.push(
                thread::Builder::new()
                    .name(name)
                    .spawn(move || worker_loop(s, idx, local, pin_core))
                    .expect("spawn job worker thread"),
            );
        }

        Self {
            shared,
            threads,
            trace: cfg.trace,
        }
    }

    #[inline]
    pub fn total_slots(&self) -> usize {
        self.shared.worker_count
    }

    #[inline]
    pub fn set_frame_index(&self, index: u64) {
        self.shared.frame.store(index, Ordering::Relaxed);
    }

    pub fn stats(&self) -> PoolStats {
        PoolStats {
            workers: self.shared.worker_count,
            pinned_cores: self.shared.pinned_cores.load(Ordering::Relaxed),
            executed_jobs: self.shared.executed_jobs.load(Ordering::Relaxed),
            stolen_jobs: self.shared.stolen_jobs.load(Ordering::Relaxed),
            high_priority_jobs: self.shared.priority_counts[JobPriority::High.index()]
                .load(Ordering::Relaxed),
            normal_priority_jobs: self.shared.priority_counts[JobPriority::Normal.index()]
                .load(Ordering::Relaxed),
            background_priority_jobs: self.shared.priority_counts[JobPriority::Background.index()]
                .load(Ordering::Relaxed),
        }
    }

    /// Execute a structured parallel scope where spawned closures may borrow non-`'static` stack
    /// data (`'scope`). Every spawned job is guaranteed to complete before `scope` returns or unwinds.
    pub fn scope<'env, R>(&self, f: impl FnOnce(&JobScope<'_, 'env>) -> R) -> R {
        self.scope_with_priority(JobPriority::Normal, f)
    }

    /// Execute a structured parallel scope with a default `JobPriority` for spawned jobs.
    pub fn scope_with_priority<'env, R>(
        &self,
        default_priority: JobPriority,
        f: impl FnOnce(&JobScope<'_, 'env>) -> R,
    ) -> R {
        let latch = Arc::new(ScopeLatch::new());
        let scope = JobScope {
            shared: &self.shared,
            latch: Arc::clone(&latch),
            default_priority,
            _scope: PhantomData,
        };
        let guard = ScopeBarrierGuard {
            shared: &self.shared,
            latch: Arc::clone(&latch),
        };
        let result = f(&scope);
        drop(guard);
        if let Some(panic) = latch.take_panic() {
            resume_unwind(panic);
        }
        result
    }

    pub fn parallel_for(
        &self,
        len: usize,
        min_chunk: usize,
        f: impl Fn(usize, TaskContext) + Sync,
    ) {
        self.parallel_for_with_priority(JobPriority::Normal, len, min_chunk, f);
    }

    pub fn parallel_for_with_priority(
        &self,
        priority: JobPriority,
        len: usize,
        min_chunk: usize,
        f: impl Fn(usize, TaskContext) + Sync,
    ) {
        if len == 0 {
            return;
        }
        let slots = self.total_slots().max(1);
        let target_chunks = slots.saturating_mul(4).max(1);
        let grain = min_chunk.max(1).max(len.div_ceil(target_chunks));
        let chunk_count = len.div_ceil(grain);
        let worker_tasks = slots.min(chunk_count).max(1);
        let next_chunk = AtomicUsize::new(0);
        let next_ref = &next_chunk;
        let frame = self.shared.frame.load(Ordering::Relaxed);
        let f_ref = &f;
        let trace = &self.trace;
        self.scope_with_priority(priority, |s| {
            s.spawn_n_with_priority(priority, worker_tasks, |_| {
                move |ctx| {
                    let _span = trace.frame(frame).span("Job", "parallel_for");
                    loop {
                        let chunk = next_ref.fetch_add(1, Ordering::Relaxed);
                        if chunk >= chunk_count {
                            break;
                        }
                        let start = chunk * grain;
                        let end = (start + grain).min(len);
                        for i in start..end {
                            f_ref(i, ctx);
                        }
                    }
                }
            });
        });
    }

    /// Independent, non-overlapping borrows. Return the number of items processed.
    pub fn count_chunks_mut<T: Send>(
        &self,
        items: &mut [T],
        grain: usize,
        f: impl Fn(&mut [T]) -> usize + Sync,
    ) -> usize {
        self.count_chunks_mut_with_priority(JobPriority::High, items, grain, f)
    }

    pub fn count_chunks_mut_with_priority<T: Send>(
        &self,
        priority: JobPriority,
        items: &mut [T],
        grain: usize,
        f: impl Fn(&mut [T]) -> usize + Sync,
    ) -> usize {
        if items.is_empty() {
            return 0;
        }
        let step = grain.max(1);
        let frame = self.shared.frame.load(Ordering::Relaxed);
        let total = AtomicUsize::new(0);
        let total_ref = &total;
        let f_ref = &f;
        let trace = &self.trace;
        self.scope_with_priority(priority, |s| {
            s.spawn_batch_with_priority(
                priority,
                items.chunks_mut(step).map(|chunk| {
                    move |_| {
                        let _span = trace.frame(frame).span("Job", "count_chunks");
                        let n = f_ref(chunk);
                        total_ref.fetch_add(n, Ordering::Relaxed);
                    }
                }),
            );
        });
        total.into_inner()
    }

    /// Preserve input order regardless of worker completion order. A failed chunk
    /// fails the whole recording, so a partial draw list never reaches the GPU.
    pub fn try_map_chunks<T: Sync, R: Send, E: Send>(
        &self,
        items: &[T],
        f: impl Fn(&[T], TaskContext) -> Result<R, E> + Sync,
    ) -> Result<Vec<R>, E> {
        self.try_map_chunks_with_priority(JobPriority::High, items, f)
    }

    pub fn try_map_chunks_with_priority<T: Sync, R: Send, E: Send>(
        &self,
        priority: JobPriority,
        items: &[T],
        f: impl Fn(&[T], TaskContext) -> Result<R, E> + Sync,
    ) -> Result<Vec<R>, E> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let grain = items.len().div_ceil(self.total_slots()).max(1);
        let chunk_count = items.len().div_ceil(grain);
        let frame = self.shared.frame.load(Ordering::Relaxed);
        let mut slots: Vec<Option<Result<R, E>>> = (0..chunk_count).map(|_| None).collect();
        let f_ref = &f;
        let trace = &self.trace;
        self.scope_with_priority(priority, |s| {
            s.spawn_batch_with_priority(
                priority,
                items
                    .chunks(grain)
                    .zip(slots.iter_mut())
                    .map(|(chunk, slot)| {
                        move |ctx| {
                            let _span = trace.frame(frame).span("Job", "map_chunks");
                            *slot = Some(f_ref(chunk, ctx));
                        }
                    }),
            );
        });
        slots
            .into_iter()
            .map(|opt| opt.expect("every chunk slot populated"))
            .collect()
    }

    /// Process disjoint mutable items in parallel, preserving order and propagating errors.
    pub fn try_map_mut<T: Send, R: Send, E: Send>(
        &self,
        items: &mut [T],
        f: impl Fn(&mut T, TaskContext) -> Result<R, E> + Sync,
    ) -> Result<Vec<R>, E> {
        self.try_map_mut_with_priority(JobPriority::High, items, f)
    }

    pub fn try_map_mut_with_priority<T: Send, R: Send, E: Send>(
        &self,
        priority: JobPriority,
        items: &mut [T],
        f: impl Fn(&mut T, TaskContext) -> Result<R, E> + Sync,
    ) -> Result<Vec<R>, E> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let frame = self.shared.frame.load(Ordering::Relaxed);
        let mut slots: Vec<Option<Result<R, E>>> = (0..items.len()).map(|_| None).collect();
        let f_ref = &f;
        let trace = &self.trace;
        self.scope_with_priority(priority, |s| {
            s.spawn_batch_with_priority(
                priority,
                items.iter_mut().zip(slots.iter_mut()).map(|(item, slot)| {
                    move |ctx| {
                        let _span = trace.frame(frame).span("Job", "map_mut");
                        *slot = Some(f_ref(item, ctx));
                    }
                }),
            );
        });
        slots
            .into_iter()
            .map(|opt| opt.expect("every item slot populated"))
            .collect()
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        {
            let _guard = self.shared.park_lock.lock();
            self.shared.park_cv.notify_all();
        }
        let current = thread::current().id();
        for handle in self.threads.drain(..) {
            if handle.thread().id() != current {
                let _ = handle.join();
            }
        }
    }
}

/// Shared completion latch & panic capture for a scoped job batch.
pub(crate) struct ScopeLatch {
    remaining: AtomicUsize,
    done_lock: Mutex<()>,
    done_cv: Condvar,
    panic: Mutex<Option<Box<dyn Any + Send + 'static>>>,
}

impl ScopeLatch {
    pub(crate) fn new() -> Self {
        Self {
            remaining: AtomicUsize::new(0),
            done_lock: Mutex::new(()),
            done_cv: Condvar::new(),
            panic: Mutex::new(None),
        }
    }

    #[inline]
    pub(crate) fn add(&self, n: usize) {
        self.remaining.fetch_add(n, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn complete_one(&self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _guard = self.done_lock.lock();
            self.done_cv.notify_all();
        }
    }

    pub(crate) fn record_panic(&self, payload: Box<dyn Any + Send + 'static>) {
        let mut slot = self.panic.lock();
        if slot.is_none() {
            *slot = Some(payload);
        }
    }

    pub(crate) fn take_panic(&self) -> Option<Box<dyn Any + Send + 'static>> {
        self.panic.lock().take()
    }

    /// Block until `remaining == 0`. If called on a worker belonging to `shared`, actively pumps
    /// pool jobs using its own exclusive `worker_index` to guarantee zero nested deadlocks.
    pub(crate) fn wait(&self, shared: &PoolShared) {
        if self.remaining.load(Ordering::Acquire) == 0 {
            return;
        }
        if let Some(worker_index) = shared.current_worker_index() {
            let mut cursor = worker_index.wrapping_add(1);
            while self.remaining.load(Ordering::Acquire) > 0 {
                if let Some(job) = shared.pop_for_nested(worker_index, &mut cursor) {
                    shared.execute_job(worker_index, job);
                } else {
                    std::hint::spin_loop();
                    if self.remaining.load(Ordering::Acquire) > 0 {
                        thread::yield_now();
                    }
                }
            }
            return;
        }
        // External thread (GT/RT): short adaptive spin then park on Condvar so workers keep
        // exclusive ownership of `0..worker_count` indices.
        for _ in 0..shared.spin_iters {
            if self.remaining.load(Ordering::Acquire) == 0 {
                return;
            }
            std::hint::spin_loop();
        }
        let mut guard = self.done_lock.lock();
        while self.remaining.load(Ordering::Acquire) > 0 {
            self.done_cv.wait(&mut guard);
        }
    }
}

/// Unconditional RAII barrier ensuring all scoped jobs complete before borrowed references drop.
struct ScopeBarrierGuard<'a> {
    shared: &'a PoolShared,
    latch: Arc<ScopeLatch>,
}

impl Drop for ScopeBarrierGuard<'_> {
    fn drop(&mut self) {
        self.latch.wait(self.shared);
    }
}

/// Scoped spawner handed to `WorkerPool::scope` / `scope_with_priority`.
pub struct JobScope<'scope, 'env: 'scope> {
    shared: &'scope PoolShared,
    latch: Arc<ScopeLatch>,
    default_priority: JobPriority,
    _scope: PhantomData<(&'scope mut &'scope (), &'env ())>,
}

impl<'scope, 'env> JobScope<'scope, 'env> {
    #[inline]
    pub fn spawn(&self, f: impl FnOnce(TaskContext) + Send + 'scope) {
        self.spawn_with_priority(self.default_priority, f);
    }

    pub fn spawn_with_priority(
        &self,
        priority: JobPriority,
        f: impl FnOnce(TaskContext) + Send + 'scope,
    ) {
        let job = self.wrap_job(priority, f);
        self.latch.add(1);
        self.shared.enqueue_local_or_global(job);
    }

    /// Spawn `count` jobs without intermediate `Vec` collection before a single coalesced wake.
    pub fn spawn_n_with_priority<F>(
        &self,
        priority: JobPriority,
        count: usize,
        mut make: impl FnMut(usize) -> F,
    ) where
        F: FnOnce(TaskContext) + Send + 'scope,
    {
        if count == 0 {
            return;
        }
        self.latch.add(count);
        self.shared
            .enqueue_batch_local_or_global((0..count).map(|i| self.wrap_job(priority, make(i))));
    }

    /// Enqueue a batch of scoped jobs before issuing a single coalesced worker wake (`wake_all`).
    pub fn spawn_batch_with_priority<F>(
        &self,
        priority: JobPriority,
        jobs: impl IntoIterator<Item = F>,
    ) where
        F: FnOnce(TaskContext) + Send + 'scope,
    {
        let boxed: Vec<JobBox> = jobs
            .into_iter()
            .map(|f| self.wrap_job(priority, f))
            .collect();
        if boxed.is_empty() {
            return;
        }
        self.latch.add(boxed.len());
        self.shared.enqueue_batch_local_or_global(boxed);
    }

    fn wrap_job(
        &self,
        priority: JobPriority,
        f: impl FnOnce(TaskContext) + Send + 'scope,
    ) -> JobBox {
        let latch = Arc::clone(&self.latch);
        let wrapped: Box<dyn FnOnce(TaskContext) + Send + 'scope> = Box::new(move |ctx| {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| f(ctx))) {
                latch.record_panic(payload);
            }
            latch.complete_one();
        });
        // SAFETY: `ScopeBarrierGuard` unconditionally waits until `latch.remaining == 0` before
        // returning from `WorkerPool::scope`, so `wrapped` never outlives `'scope`.
        let erased: JobFn = unsafe { std::mem::transmute(wrapped) };
        JobBox {
            priority,
            run: erased,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn parallel_for_sums_correctly() {
        let pool = WorkerPool::new("test-worker", 4);
        let sum = AtomicUsize::new(0);
        pool.parallel_for(10_000, 64, |i, ctx| {
            assert!(ctx.worker_index < ctx.worker_count);
            sum.fetch_add(i, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::SeqCst), (0..10_000).sum::<usize>());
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
}
