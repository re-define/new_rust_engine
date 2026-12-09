use crossbeam_deque::{Injector, Steal, Stealer, Worker};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};

/// Passed into every task closure so subsystems (like RHI Secondary Command Buffer
/// recording) can index thread-local resources with zero lock contention.
#[derive(Clone, Copy, Debug)]
pub struct TaskContext {
    pub worker_index: usize,
    pub worker_count: usize,
    pub frame_index: u64,
}

type BoxedJob = Box<dyn FnOnce(TaskContext) + Send + 'static>;

struct PoolShared {
    high_injector: Injector<BoxedJob>,
    bg_injector: Injector<BoxedJob>,
    stealers: Vec<Stealer<BoxedJob>>,
    shutdown: AtomicBool,
    pending_jobs: AtomicUsize,
    frame_index: AtomicU64,
    wake_lock: Mutex<()>,
    wake_cvar: Condvar,
}

impl PoolShared {
    fn notify_one(&self) {
        let _guard = self.wake_lock.lock().unwrap();
        self.wake_cvar.notify_one();
    }

    fn notify_all(&self) {
        let _guard = self.wake_lock.lock().unwrap();
        self.wake_cvar.notify_all();
    }

    fn steal_job(&self, local: &Worker<BoxedJob>, worker_idx: usize) -> Option<BoxedJob> {
        // 1. Pop locally (LIFO, cache hot)
        if let Some(job) = local.pop() {
            return Some(job);
        }
        // 2. Steal from high-priority global injector first
        loop {
            match self.high_injector.steal_batch_and_pop(local) {
                Steal::Success(job) => return Some(job),
                Steal::Empty => break,
                Steal::Retry => continue,
            }
        }
        // 3. Steal from sibling workers (FIFO)
        let n = self.stealers.len();
        for offset in 1..n {
            let victim = (worker_idx + offset) % n;
            loop {
                match self.stealers[victim].steal_batch_and_pop(local) {
                    Steal::Success(job) => return Some(job),
                    Steal::Empty => break,
                    Steal::Retry => continue,
                }
            }
        }
        // 4. Steal from background global injector
        loop {
            match self.bg_injector.steal_batch_and_pop(local) {
                Steal::Success(job) => return Some(job),
                Steal::Empty => break,
                Steal::Retry => continue,
            }
        }
        None
    }
}

/// Shared Chase-Lev work-stealing thread pool used by both Game Thread and Render Thread.
pub struct WorkerPool {
    shared: Arc<PoolShared>,
    threads: Vec<JoinHandle<()>>,
    worker_count: usize,
}

impl WorkerPool {
    /// Create a worker pool with `num_workers` OS threads (index `0..num_workers`).
    /// Index `num_workers` is reserved as the calling-thread helper slot when assisting.
    pub fn new(name_prefix: &str, num_workers: usize) -> Self {
        let worker_count = num_workers.max(1);
        let mut local_workers = Vec::with_capacity(worker_count);
        let mut stealers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let w = Worker::new_lifo();
            stealers.push(w.stealer());
            local_workers.push(w);
        }

        let shared = Arc::new(PoolShared {
            high_injector: Injector::new(),
            bg_injector: Injector::new(),
            stealers,
            shutdown: AtomicBool::new(false),
            pending_jobs: AtomicUsize::new(0),
            frame_index: AtomicU64::new(0),
            wake_lock: Mutex::new(()),
            wake_cvar: Condvar::new(),
        });

        let mut threads = Vec::with_capacity(worker_count);
        for (idx, local) in local_workers.into_iter().enumerate() {
            let s = Arc::clone(&shared);
            let tname = format!("{name_prefix}-{idx}");
            let handle = thread::Builder::new()
                .name(tname)
                .spawn(move || {
                    loop {
                        if let Some(job) = s.steal_job(&local, idx) {
                            let ctx = TaskContext {
                                worker_index: idx,
                                worker_count: worker_count + 1,
                                frame_index: s.frame_index.load(Ordering::Relaxed),
                            };
                            job(ctx);
                            s.pending_jobs.fetch_sub(1, Ordering::AcqRel);
                            continue;
                        }
                        if s.shutdown.load(Ordering::Acquire) {
                            break;
                        }
                        let guard = s.wake_lock.lock().unwrap();
                        if s.pending_jobs.load(Ordering::Acquire) == 0
                            && !s.shutdown.load(Ordering::Acquire)
                        {
                            drop(s.wake_cvar.wait(guard).unwrap());
                        }
                    }
                })
                .expect("spawn worker thread");
            threads.push(handle);
        }

        Self {
            shared,
            threads,
            worker_count,
        }
    }

    /// Total worker slots including the calling-thread assist slot (`worker_count + 1`).
    #[inline]
    pub fn total_slots(&self) -> usize {
        self.worker_count + 1
    }

    #[inline]
    pub fn set_frame_index(&self, frame_index: u64) {
        self.shared.frame_index.store(frame_index, Ordering::Relaxed);
    }

    /// Enqueue a high-priority frame-critical task.
    pub fn spawn_high(&self, job: impl FnOnce(TaskContext) + Send + 'static) {
        self.shared.pending_jobs.fetch_add(1, Ordering::Release);
        self.shared.high_injector.push(Box::new(job));
        self.shared.notify_one();
    }

    /// Enqueue a background task (streaming decompression, motion bake, etc.).
    pub fn spawn_background(&self, job: impl FnOnce(TaskContext) + Send + 'static) {
        self.shared.pending_jobs.fetch_add(1, Ordering::Release);
        self.shared.bg_injector.push(Box::new(job));
        self.shared.notify_one();
    }

    /// Scoped parallel-for across `len` items split into `chunks`, allowing borrowing stack data
    /// safely without `'static` overhead and utilizing the calling thread as assist worker.
    pub fn parallel_for<F>(&self, len: usize, min_chunk: usize, f: F)
    where
        F: Fn(usize, TaskContext) + Sync,
    {
        if len == 0 {
            return;
        }
        let chunk_size = min_chunk.max(1).max(len.div_ceil(self.total_slots() * 2));
        let num_chunks = len.div_ceil(chunk_size);
        if num_chunks <= 1 {
            let ctx = TaskContext {
                worker_index: self.worker_count,
                worker_count: self.total_slots(),
                frame_index: self.shared.frame_index.load(Ordering::Relaxed),
            };
            for i in 0..len {
                f(i, ctx);
            }
            return;
        }

        let remaining = Arc::new(AtomicUsize::new(num_chunks));
        // SAFETY: We wait until `remaining == 0` before returning from `parallel_for`,
        // so `&f` remains valid for the entire lifetime of every spawned closure.
        let f_ptr = &f as *const F as usize;

        for c in 0..num_chunks {
            let start = c * chunk_size;
            let end = (start + chunk_size).min(len);
            let rem = Arc::clone(&remaining);
            self.spawn_high(move |ctx| {
                let func = unsafe { &*(f_ptr as *const F) };
                for i in start..end {
                    func(i, ctx);
                }
                rem.fetch_sub(1, Ordering::AcqRel);
            });
        }

        // Calling thread participates in stealing so it never spins idly.
        let assist_slot = self.worker_count;
        let assist_local = Worker::new_lifo();
        while remaining.load(Ordering::Acquire) > 0 {
            if let Some(job) = self.shared.steal_job(&assist_local, assist_slot % self.worker_count) {
                let ctx = TaskContext {
                    worker_index: assist_slot,
                    worker_count: self.total_slots(),
                    frame_index: self.shared.frame_index.load(Ordering::Relaxed),
                };
                job(ctx);
                self.shared.pending_jobs.fetch_sub(1, Ordering::AcqRel);
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        self.shared.notify_all();
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_for_sums_correctly() {
        let pool = WorkerPool::new("test-worker", 4);
        let sum = AtomicUsize::new(0);
        pool.parallel_for(10_000, 64, |i, ctx| {
            assert!(ctx.worker_index < ctx.worker_count);
            sum.fetch_add(i, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::SeqCst), (0..10_000).sum());
    }
}
