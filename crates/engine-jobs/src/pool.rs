//! Scoped game and render jobs. Each pool owns a distinct Rayon registry so
//! command-pool indices always identify a worker in the render pool.
use engine_core::trace::Trace;
use rayon::{ThreadPool, ThreadPoolBuilder, prelude::*};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug)]
pub struct TaskContext {
    pub worker_index: usize,
    pub worker_count: usize,
    pub frame_index: u64,
}

pub struct WorkerPool {
    pool: ThreadPool,
    frame: AtomicU64,
    pub trace: Trace,
}

impl WorkerPool {
    pub fn new(name_prefix: &str, num_workers: usize) -> Self {
        Self::with_trace(name_prefix, num_workers, Trace::default())
    }
    pub fn with_trace(name_prefix: &str, num_workers: usize, trace: Trace) -> Self {
        let prefix = name_prefix.to_owned();
        let pool = ThreadPoolBuilder::new()
            .num_threads(num_workers.max(1))
            .thread_name(move |i| format!("{prefix}-{i}"))
            .build()
            .expect("create worker pool");
        Self {
            pool,
            trace,
            frame: AtomicU64::new(0),
        }
    }

    pub fn total_slots(&self) -> usize {
        self.pool.current_num_threads()
    }

    pub fn set_frame_index(&self, index: u64) {
        self.frame.store(index, Ordering::Relaxed);
    }

    fn context(&self, frame_index: u64) -> TaskContext {
        TaskContext {
            worker_index: self
                .pool
                .current_thread_index()
                .expect("job must run in its own pool"),
            worker_count: self.total_slots(),
            frame_index,
        }
    }

    pub fn parallel_for(
        &self,
        len: usize,
        min_chunk: usize,
        f: impl Fn(usize, TaskContext) + Sync,
    ) {
        let frame = self.frame.load(Ordering::Relaxed);
        self.pool.install(|| {
            (0..len)
                .into_par_iter()
                .with_min_len(min_chunk.max(1))
                .for_each_init(
                    || self.trace.frame(frame).span("Job", "parallel_for"),
                    |_, i| f(i, self.context(frame)),
                )
        });
    }

    /// Run a compiled batch on disjoint slots without building a temporary
    /// vector of references. Indices must be strictly increasing and in bounds.
    pub fn for_each_selected_mut<T: Send>(
        &self,
        items: &mut [T],
        indices: &[usize],
        f: impl Fn(&mut T) + Sync,
    ) {
        fn split<T: Send>(
            values: &mut [T],
            base: usize,
            ids: &[usize],
            f: &(impl Fn(&mut T) + Sync),
        ) {
            if ids.len() == 1 {
                return f(&mut values[ids[0] - base]);
            }
            let (left, right) = ids.split_at(ids.len() / 2);
            let (lo, hi) = values.split_at_mut(right[0] - base);
            rayon::join(
                || split(lo, base, left, f),
                || split(hi, right[0], right, f),
            );
        }
        let Some(&last) = indices.last() else { return };
        assert!(last < items.len() && indices.windows(2).all(|p| p[0] < p[1]));
        self.pool.install(|| split(items, 0, indices, &f));
    }

    /// Independent, non-overlapping borrows. Return the number of items processed.
    pub fn count_chunks_mut<T: Send>(
        &self,
        items: &mut [T],
        grain: usize,
        f: impl Fn(&mut [T]) -> usize + Sync,
    ) -> usize {
        if items.is_empty() {
            return 0;
        }
        let trace = self.trace.frame(self.frame.load(Ordering::Relaxed));
        self.pool.install(|| {
            items
                .par_chunks_mut(grain.max(1))
                .map_init(|| trace.span("Job", "count_chunks"), |_, chunk| f(chunk))
                .sum()
        })
    }

    /// Preserve input order regardless of worker completion order. A failed chunk
    /// fails the whole recording, so a partial draw list never reaches the GPU.
    pub fn try_map_chunks<T: Sync, R: Send, E: Send>(
        &self,
        items: &[T],
        f: impl Fn(&[T], TaskContext) -> Result<R, E> + Sync,
    ) -> Result<Vec<R>, E> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let grain = items.len().div_ceil(self.total_slots()).max(1);
        let frame = self.frame.load(Ordering::Relaxed);
        self.pool.install(|| {
            items
                .par_chunks(grain)
                .map_init(
                    || self.trace.frame(frame).span("Job", "map_chunks"),
                    |_, chunk| f(chunk, self.context(frame)),
                )
                .collect()
        })
    }

    /// Process disjoint mutable items in parallel, preserving order and propagating errors.
    pub fn try_map_mut<T: Send, R: Send, E: Send>(
        &self,
        items: &mut [T],
        f: impl Fn(&mut T, TaskContext) -> Result<R, E> + Sync,
    ) -> Result<Vec<R>, E> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let frame = self.frame.load(Ordering::Relaxed);
        self.pool.install(|| {
            items
                .par_iter_mut()
                .map_init(
                    || self.trace.frame(frame).span("Job", "map_mut"),
                    |_, item| f(item, self.context(frame)),
                )
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn sparse_wave_visits_exactly_the_requested_slots() {
        let pool = WorkerPool::new("sparse", 2);
        let mut items = [0; 13];
        for selection in [&[][..], &[3], &[0, 2, 6, 7, 12]] {
            pool.for_each_selected_mut(&mut items, selection, |n| *n += 1);
        }
        assert_eq!(items, [1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 1]);
    }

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
    fn panic_is_propagated_and_pool_is_reusable() {
        let pool = WorkerPool::new("panic", 2);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
}
