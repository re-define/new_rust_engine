//! Shared, bounded blocking-IO executor. Consumers keep their own admission
//! limits and typed tickets. Producers never wait for work or completion slots.
use anyhow::{Result, anyhow, ensure};
use crossbeam_channel::{Receiver, TryRecvError, bounded};
use engine_core::trace::{Trace, TraceFrame};
use parking_lot::{Condvar, Mutex};
use std::{
    cmp::Reverse,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

mod worker;
pub use worker::IoContext;
#[cfg(test)]
mod tests;

const MAX_QUEUED_JOBS: usize = 256;

#[derive(Clone)]
pub struct IoPool(Arc<Owner>);
struct Owner {
    shared: Arc<Dispatcher>,
    workers: Vec<JoinHandle<()>>,
    lanes: Mutex<Vec<Weak<Quota>>>,
}
struct Dispatcher {
    queue: Mutex<Queue>,
    wake: Condvar,
    trace: Trace,
}
#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    issued: u64,
    dispatched: u64,
    stopped: bool,
}
type Operation = Box<dyn FnOnce(&mut IoContext<'_>) + Send>;
struct Job {
    receipt: IoReceipt,
    priority: u16,
    queued_at: u64,
    permit: Arc<Permit>,
    operation: Operation,
}
impl Queue {
    // The queue is small and bounded. A single scan also supports O(n)
    // cancellation and promotion without tombstones or stale heap entries.
    fn pop(&mut self) -> Option<Job> {
        let (index, _) = self.jobs.iter().enumerate().max_by_key(|(_, job)| {
            let age = self.dispatched.saturating_sub(job.queued_at);
            let score = u64::from(job.priority).saturating_add(age.saturating_mul(1024));
            (score, Reverse(job.receipt.id))
        })?;
        self.dispatched += 1;
        Some(self.jobs.swap_remove(index))
    }
}
impl IoPool {
    pub fn new(workers: usize, trace: Trace) -> Result<Self> {
        ensure!((1..=32).contains(&workers), "invalid IO worker count");
        let mut owner = Owner {
            shared: Arc::new(Dispatcher {
                queue: Mutex::default(),
                wake: Condvar::new(),
                trace,
            }),
            workers: Vec::with_capacity(workers),
            lanes: Mutex::default(),
        };
        for i in 0..workers {
            let dispatcher = owner.shared.clone();
            owner.workers.push(
                thread::Builder::new()
                    .name(format!("engine-io-{i}"))
                    .spawn(move || worker::run(dispatcher))?,
            );
        }
        Ok(Self(Arc::new(owner)))
    }

    /// Outstanding includes completed values not polled yet. Bytes are
    /// reservation estimates, not the actual number of bytes read.
    pub fn lane(&self, name: &'static str, max_requests: usize, max_bytes: u64) -> IoLane {
        let quota = Arc::new(Quota {
            name,
            max_requests,
            max_bytes,
            stats: Mutex::default(),
        });
        let mut lanes = self.0.lanes.lock();
        lanes.retain(|q| q.strong_count() != 0);
        lanes.push(Arc::downgrade(&quota));
        IoLane {
            pool: self.clone(),
            quota,
        }
    }
    /// On-demand, per-consumer IO counters. No per-frame aggregation.
    pub fn stats(&self) -> Vec<(&'static str, IoStats)> {
        self.0
            .lanes
            .lock()
            .iter()
            .filter_map(|q| {
                let q = q.upgrade()?;
                let stats = *q.stats.lock();
                Some((q.name, stats))
            })
            .collect()
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        let abandoned = {
            let mut q = self.shared.queue.lock();
            q.stopped = true;
            std::mem::take(&mut q.jobs)
        };
        self.shared.wake.notify_all();
        for job in abandoned {
            if job.permit.settle() {
                job.permit.quota.stats.lock().failed += 1;
                job.receipt.trace().mark("IO", "Shutdown", &[]);
            }
        }
        let current = thread::current().id();
        for w in self.workers.drain(..) {
            // It is legal for an operation to own the last pool reference.
            if w.thread().id() != current {
                let _ = w.join();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoStats {
    pub outstanding: usize,
    pub reserved_bytes: u64,
    pub submitted: u64,
    pub rejected: u64,
    pub cancelled: u64,
    pub failed: u64,
    pub completed: u64,
    pub bytes_read: u64,
}
struct Quota {
    name: &'static str,
    max_requests: usize,
    max_bytes: u64,
    stats: Mutex<IoStats>,
}
struct Permit {
    quota: Arc<Quota>,
    bytes: u64,
    settled: AtomicBool,
}
impl Permit {
    // Worker completion, shutdown and ticket drop race for exactly one
    // terminal outcome. A finished result can still be discarded unread.
    fn settle(&self) -> bool {
        !self.settled.swap(true, Ordering::AcqRel)
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut stats = self.quota.stats.lock();
        stats.outstanding -= 1;
        stats.reserved_bytes -= self.bytes;
    }
}
#[derive(Clone)]
pub struct IoLane {
    pool: IoPool,
    quota: Arc<Quota>,
}

#[derive(Clone, Copy, Debug)]
pub struct IoRequest {
    pub frame: u64,
    pub generation: u64,
    pub priority: u16,
    pub estimated_bytes: u64,
}

/// Survives decoding so installation can still report the producer frame.
#[derive(Clone, Debug)]
pub struct IoReceipt {
    pub id: u64,
    pub frame: u64,
    trace: Trace,
}
impl IoReceipt {
    pub fn trace(&self) -> TraceFrame<'_> {
        self.trace.frame(self.frame).request(self.id)
    }
    pub fn finish(&self, stage: &'static str, consumer: u64) {
        self.trace()
            .mark("IO", stage, &[("consumer_frame", consumer)]);
    }
}
pub struct IoTicket<T> {
    shared: Weak<Dispatcher>,
    // Polling releases the consumer's share. The worker keeps its own share
    // through completion, including cancellation while the read is in progress.
    permit: Option<Arc<Permit>>,
    receipt: IoReceipt,
    result: Receiver<Result<T>>,
}
impl<T> IoTicket<T> {
    pub fn receipt(&self) -> &IoReceipt {
        &self.receipt
    }
    /// A result can be consumed once. Worker or pool shutdown is an error,
    /// never an eternally pending request.
    pub fn poll(&mut self) -> Option<Result<T>> {
        self.permit.as_ref()?;
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(anyhow!("IO executor stopped")),
        };
        self.permit = None;
        Some(result)
    }
    /// Consume an outstanding request from a synchronous barrier (never an I/O worker).
    /// Demand-driven frames should keep using poll so that they can defer instead.
    pub fn wait(mut self) -> Result<T> {
        ensure!(!worker::IS_IO_WORKER.get(), "blocking wait on IO worker");
        ensure!(self.permit.take().is_some(), "IO ticket already consumed");
        self.result
            .recv()
            .map_err(|_| anyhow!("IO executor stopped"))?
    }

    pub fn promote(&self, priority: u16) {
        if let Some(shared) = self.shared.upgrade()
            && let Some(job) = shared
                .queue
                .lock()
                .jobs
                .iter_mut()
                .find(|j| j.receipt.id == self.receipt.id)
        {
            job.priority = job.priority.max(priority);
        }
    }
}
impl<T> Drop for IoTicket<T> {
    fn drop(&mut self) {
        let Some(permit) = &self.permit else {
            return;
        };
        if !permit.settle() {
            self.receipt.trace().mark("IO", "Discard", &[]);
            return;
        }
        permit.quota.stats.lock().cancelled += 1;
        self.receipt.trace().mark("IO", "Cancel", &[]);
        if let Some(shared) = self.shared.upgrade() {
            let mut q = shared.queue.lock();
            if let Some(i) = q.jobs.iter().position(|j| j.receipt.id == self.receipt.id) {
                let job = q.jobs.swap_remove(i);
                drop(q);
                drop(job);
            }
        }
    }
}

impl IoLane {
    pub fn stats(&self) -> IoStats {
        *self.quota.stats.lock()
    }
    /// Ok(None) is temporary backpressure. The caller retains demand and
    /// retries next tick. Requests that can never fit fail synchronously.
    pub fn try_submit<T: Send + 'static>(
        &self,
        req: IoRequest,
        read: impl FnOnce(&mut IoContext<'_>) -> Result<T> + Send + 'static,
    ) -> Result<Option<IoTicket<T>>> {
        ensure!(
            self.quota.max_requests > 0 && req.estimated_bytes <= self.quota.max_bytes,
            "{} IO request ({} bytes) cannot fit lane limits ({} requests, {} bytes)",
            self.quota.name,
            req.estimated_bytes,
            self.quota.max_requests,
            self.quota.max_bytes
        );
        let shared = &self.pool.0.shared;
        let mut q = shared.queue.lock();
        {
            let mut stats = self.quota.stats.lock();
            if q.jobs.len() >= MAX_QUEUED_JOBS
                || stats.outstanding >= self.quota.max_requests
                || req.estimated_bytes > self.quota.max_bytes - stats.reserved_bytes
            {
                stats.rejected += 1;
                return Ok(None);
            }
            stats.outstanding += 1;
            stats.reserved_bytes += req.estimated_bytes;
            stats.submitted += 1;
        }
        let permit = Arc::new(Permit {
            quota: self.quota.clone(),
            bytes: req.estimated_bytes,
            settled: AtomicBool::new(false),
        });
        q.issued += 1;
        let receipt = IoReceipt {
            id: q.issued,
            frame: req.frame,
            trace: shared.trace.clone(),
        };
        let queued_at = q.dispatched;
        let (tx, result) = bounded(1);
        let operation = Box::new(move |ctx: &mut IoContext<'_>| {
            let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(ctx)))
                .unwrap_or_else(|_| Err(anyhow!("IO operation panicked")));
            if ctx.record_result(&value) {
                let _ = tx.try_send(value);
            }
        });
        let trace = receipt.trace();
        if trace.enabled() {
            trace.mark(
                "IO",
                self.quota.name,
                &[
                    ("generation", req.generation),
                    ("priority", req.priority.into()),
                    ("estimated_bytes", req.estimated_bytes),
                    ("queued", q.jobs.len() as u64),
                ],
            );
        }
        q.jobs.push(Job {
            receipt: receipt.clone(),
            queued_at,
            priority: req.priority,
            operation,
            permit: permit.clone(),
        });
        drop(q);
        shared.wake.notify_one();
        Ok(Some(IoTicket {
            shared: Arc::downgrade(shared),
            permit: Some(permit),
            receipt,
            result,
        }))
    }
}
