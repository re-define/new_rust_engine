use super::{JobBox, JobFn, JobPriority, PoolShared, TaskContext, WorkerPool};
use parking_lot::{Condvar, Mutex};
use std::{
    any::Any,
    marker::PhantomData,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

impl WorkerPool {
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
