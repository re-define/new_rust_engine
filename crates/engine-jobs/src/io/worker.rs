use super::{Dispatcher, IoReceipt, Permit};
use anyhow::{Context, Result, ensure};
use engine_core::trace::TraceFrame;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

struct CachedFile {
    path: PathBuf,
    generation: u64,
    file: File,
    len: u64,
}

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
    files: &'a mut Vec<CachedFile>,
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
        let end = offset.checked_add(len as u64).with_context(|| {
            format!(
                "read range overflow in {} at {offset} ({len} bytes)",
                path.display()
            )
        })?;
        let _read = self.trace().span("IO", "ReadRange");
        let cache = &mut self.files;
        let hit = cache
            .iter()
            .rposition(|entry| entry.generation == generation && entry.path == path);
        if let Some(index) = hit {
            cache[index..].rotate_left(1);
        } else {
            let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
            // Archives are immutable within one registration generation.
            let len = file
                .metadata()
                .with_context(|| format!("stat {}", path.display()))?
                .len();
            if cache.len() >= 16 {
                cache.remove(0);
            }
            cache.push(CachedFile {
                path: path.to_owned(),
                generation,
                file,
                len,
            });
        }
        let entry = cache.last_mut().unwrap();
        ensure!(
            end <= entry.len,
            "read range {offset}..{end} exceeds {} ({} bytes)",
            path.display(),
            entry.len
        );
        entry
            .file
            .seek(SeekFrom::Start(offset))
            .with_context(|| format!("seek {} to {offset}", path.display()))?;
        let mut data = Vec::new();
        data.try_reserve_exact(len)
            .with_context(|| format!("reserve {len} bytes for {}", path.display()))?;
        data.resize(len, 0);
        entry
            .file
            .read_exact(&mut data)
            .with_context(|| format!("read {} at {offset} ({len} bytes)", path.display()))?;
        self.account_read(len as u64);
        Ok(data)
    }

    pub(super) fn record_result<T>(&self, value: &Result<T>) -> bool {
        let cancelled = !self.permit.settle();
        let trace = self.trace();
        let mut stats = self.permit.quota.stats.lock();
        stats.bytes_read = stats.bytes_read.saturating_add(self.bytes);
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
