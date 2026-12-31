//! Chase-Lev work-stealing multi-priority `WorkerPool` with `parking_lot` adaptive spin-park
//! wakeups, optional OS core affinity pinning (`core_affinity`), strict per-worker index ownership
//! (safe for Vulkan per-worker `VkCommandPool`s), and sound panic-propagating scoped parallelism.

mod parallel;
#[cfg(test)]
mod tests;
mod worker;

use crossbeam_deque::{Injector, Worker};
use engine_core::trace::Trace;
use parking_lot::{Condvar, Mutex};
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
};

pub use parallel::JobScope;
pub(crate) use parallel::{ScopeBarrierGuard, ScopeLatch};
pub(crate) use worker::PoolShared;
use worker::worker_loop;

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
    const fn index(self) -> usize {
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

/// 64-byte cache-line-aligned wrapper preventing false sharing across hot worker atomics.
#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn select_pin_core(
    cores: &[core_affinity::CoreId],
    policy: CoreAffinityPolicy,
    idx: usize,
) -> Option<core_affinity::CoreId> {
    let n = cores.len();
    match policy {
        CoreAffinityPolicy::None => None,
        CoreAffinityPolicy::PinAll => Some(cores[idx % n]),
        CoreAffinityPolicy::SpreadPhysical(phys_off) => {
            // On SMT CPUs (even logical count >= 4), visit all even logical IDs (one per
            // physical core) before wrapping onto odd SMT sibling threads.
            if n >= 4 && n.is_multiple_of(2) {
                let phys_count = n / 2;
                let slot = phys_off + idx;
                let pass = (slot / phys_count) % 2;
                let phys = slot % phys_count;
                Some(cores[(phys * 2 + pass) % n])
            } else {
                Some(cores[(phys_off + idx) % n])
            }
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

    pub fn from_config(cfg: PoolConfig) -> Self {
        let num_workers = cfg.num_workers.max(1);
        let available_cores = match cfg.affinity {
            CoreAffinityPolicy::None => None,
            CoreAffinityPolicy::PinAll | CoreAffinityPolicy::SpreadPhysical(_) => {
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

        let shared = Arc::new(PoolShared {
            id: NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed),
            worker_count: num_workers,
            spin_iters: cfg.spin_iters,
            frame: AtomicU64::new(0),
            trace: cfg.trace.clone(),
            injectors: [Injector::new(), Injector::new(), Injector::new()],
            stealers,
            worker_leases: AtomicUsize::new(1),
            shutdown: AtomicBool::new(false),
            sleeping: CachePadded(AtomicUsize::new(0)),
            park_lock: Mutex::new(()),
            park_cv: Condvar::new(),
            pinned_cores: AtomicUsize::new(0),
            executed_jobs: CachePadded(AtomicU64::new(0)),
            stolen_jobs: CachePadded(AtomicU64::new(0)),
            priority_counts: [
                CachePadded(AtomicU64::new(0)),
                CachePadded(AtomicU64::new(0)),
                CachePadded(AtomicU64::new(0)),
            ],
        });

        let mut threads = Vec::with_capacity(num_workers);
        for (idx, local) in local_workers.into_iter().enumerate() {
            let pin_core = available_cores
                .as_deref()
                .and_then(|cores| select_pin_core(cores, cfg.affinity, idx));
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

    pub(crate) fn retain_workers(&self) -> WorkerLease {
        self.shared.worker_leases.fetch_add(1, Ordering::Relaxed);
        WorkerLease(Arc::downgrade(&self.shared))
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
}

// Workers own the dispatcher until shutdown. A queued job must not own it
// through its lease, or the dispatcher and its own queue would form a cycle.
pub(crate) struct WorkerLease(Weak<PoolShared>);

impl Drop for WorkerLease {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.release_workers();
        }
    }
}

impl PoolShared {
    fn release_workers(&self) -> bool {
        if self.worker_leases.fetch_sub(1, Ordering::AcqRel) != 1 {
            return false;
        }
        self.shutdown.store(true, Ordering::SeqCst);
        let _guard = self.park_lock.lock();
        self.park_cv.notify_all();
        true
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        if !self.shared.release_workers() {
            // Joining here could block the thread that must finish a prerequisite.
            // Detach. The final leased job signals shutdown without joining peers.
            return;
        }
        let current = thread::current().id();
        for handle in self.threads.drain(..) {
            if handle.thread().id() != current {
                let _ = handle.join();
            }
        }
    }
}
