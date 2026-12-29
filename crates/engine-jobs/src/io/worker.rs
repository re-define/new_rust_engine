use super::{Dispatcher, IoReceipt, Permit};
use anyhow::{Context, Result, ensure};
use engine_core::trace::TraceFrame;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

type FileCache = Vec<(PathBuf, u64, File)>;

thread_local! {
    // A worker cannot service new reads while blocked on another ticket.
    pub(super) static IS_IO_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn run(shared: Arc<Dispatcher>) {
    IS_IO_WORKER.set(true);
    let mut files = Vec::new();
    loop {
        let job = {
            let mut q = shared.queue.lock();
            while !q.stopped && q.jobs.is_empty() {
                shared.wake.wait(&mut q);
            }
            if q.stopped {
                return;
            }
            q.pop().unwrap()
        };
        let mut context = IoContext {
            files: &mut files,
            receipt: &job.receipt,
            permit: &job.permit,
            bytes: 0,
        };
        if !context.cancelled() {
            let _work = job.receipt.trace().span("IO", "Execute");
            (job.operation)(&mut context);
        }
    }
}

pub struct IoContext<'a> {
    files: &'a mut FileCache,
    receipt: &'a IoReceipt,
    permit: &'a Permit,
    bytes: u64,
}
impl<'a> IoContext<'a> {
    pub fn trace(&self) -> TraceFrame<'a> {
        self.receipt.trace()
    }
    pub fn cancelled(&self) -> bool {
        // During the read only the consumer can have settled this permit.
        self.permit.settled.load(Ordering::Acquire)
    }
    pub fn account_read(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes)
    }

    /// Cache independent seek cursors per worker and registration generation.
    /// A replacement at the same path must reopen the underlying file.
    pub fn read_range(
        &mut self,
        path: &Path,
        generation: u64,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>> {
        ensure!(!self.cancelled(), "IO cancelled");
        let next_bytes = self
            .bytes
            .checked_add(len as u64)
            .ok_or_else(|| anyhow::anyhow!("read byte accounting overflow"))?;
        ensure!(
            next_bytes <= self.permit.bytes,
            "cumulative read ({next_bytes} B) exceeds reserved bytes ({} B)",
            self.permit.bytes
        );
        let _read = self.trace().span("IO", "ReadRange");
        let cache = &mut self.files;
        let hit = cache
            .iter()
            .position(|(p, g, _)| p == path && *g == generation);
        let item = if let Some(index) = hit {
            cache.remove(index)
        } else {
            let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
            if cache.len() >= 16 {
                cache.remove(0);
            }
            (path.to_owned(), generation, file)
        };
        cache.push(item);
        let file = &mut cache.last_mut().unwrap().2;
        file.seek(SeekFrom::Start(offset))?;
        let mut data = vec![0; len];
        file.read_exact(&mut data)
            .with_context(|| format!("read {} at {offset} ({len} bytes)", path.display()))?;
        self.account_read(len as u64);
        Ok(data)
    }

    pub(super) fn record_result<T>(&self, value: &Result<T>) -> bool {
        let cancelled = !self.permit.settle();
        let trace = self.trace();
        let mut stats = self.permit.quota.stats.lock();
        stats.bytes_read += self.bytes;
        let name = if cancelled {
            "Discard"
        } else if value.is_ok() {
            stats.completed += 1;
            "Ready"
        } else {
            stats.failed += 1;
            "Failure"
        };
        drop(stats);
        if trace.enabled() {
            trace.mark("IO", name, &[("bytes", self.bytes)]);
            if let Err(error) = value
                && !cancelled
            {
                trace.mark("IOError", format!("{error:#}"), &[]);
            }
        }
        !cancelled
    }
}
