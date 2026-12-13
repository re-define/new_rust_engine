use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::{BinaryHeap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};

pub use crc32fast::hash as crc32;

/// Keep full-width indices throughout asynchronous IO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageTarget {
    pub unit_id: u32,
    /// Immutable identity of a registration, even when its numeric slot is reused.
    pub generation: u64,
    pub page_in_unit: u32,
}

#[derive(Clone, Debug)]
pub struct PageReadRequest {
    pub priority: u16,
    pub path: PathBuf,
    pub offset: u64,
    pub len: usize,
    pub expected_crc32: Option<u32>,
    pub target: PageTarget,
}

impl PartialEq for PageReadRequest {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority
    }
}
impl Eq for PageReadRequest {}
impl PartialOrd for PageReadRequest {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for PageReadRequest {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority.cmp(&other.priority)
    }
}

pub struct PageReadCompleted {
    pub target: PageTarget,
    pub data: Result<Vec<u8>>,
}

/// Prioritized reads of geometry page files. The worker exclusively owns its file cache.
pub struct DiskIoService {
    req_tx: Sender<PageReadRequest>,
    done_rx: Receiver<PageReadCompleted>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl DiskIoService {
    pub fn spawn() -> Result<Self> {
        let (req_tx, req_rx) = unbounded::<PageReadRequest>();
        let (done_tx, done_rx) = unbounded::<PageReadCompleted>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&shutdown);

        let join = thread::Builder::new()
            .name("engine-io-streaming".into())
            .spawn(move || {
                let mut pq = BinaryHeap::<PageReadRequest>::new();
                let mut file_cache = HashMap::new();

                while !stop.load(Ordering::Acquire) {
                    // Drain any newly queued requests into priority heap
                    if pq.is_empty() {
                        match req_rx.recv_timeout(std::time::Duration::from_millis(4)) {
                            Ok(r) => pq.push(r),
                            Err(_) => continue,
                        }
                    }
                    while let Ok(r) = req_rx.try_recv() {
                        pq.push(r);
                    }
                    if let Some(req) = pq.pop() {
                        let res = read_page(&mut file_cache, &req);
                        let _ = done_tx.send(PageReadCompleted {
                            target: req.target,
                            data: res,
                        });
                    }
                }
            })?;

        Ok(Self {
            req_tx,
            done_rx,
            shutdown,
            join: Some(join),
        })
    }

    pub fn submit(&self, req: PageReadRequest) {
        let _ = self.req_tx.send(req);
    }

    pub fn poll_completed(&self, max_items: usize) -> Vec<PageReadCompleted> {
        let mut out = Vec::new();
        while out.len() < max_items {
            match self.done_rx.try_recv() {
                Ok(item) => out.push(item),
                Err(_) => break,
            }
        }
        out
    }
}

impl Drop for DiskIoService {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn read_page(cache: &mut HashMap<PathBuf, File>, req: &PageReadRequest) -> Result<Vec<u8>> {
    let file = match cache.entry(req.path.clone()) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
            File::open(&req.path)
                .with_context(|| format!("open streaming page file {}", req.path.display()))?,
        ),
    };
    file.seek(SeekFrom::Start(req.offset))?;
    let mut buf = vec![0u8; req.len];
    file.read_exact(&mut buf)?;
    if let Some(expected) = req.expected_crc32 {
        let actual = crc32(&buf);
        ensure!(
            actual == expected,
            "CRC32 mismatch reading {} @ {}: expected {expected:#x}, got {actual:#x}",
            req.path.display(),
            req.offset
        );
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_completion_preserves_large_page_ids_and_checks_crc() -> Result<()> {
        let io = DiskIoService::spawn()?;
        let target = PageTarget {
            unit_id: 100_000,
            generation: 9,
            page_in_unit: 99_999,
        };
        let req = PageReadRequest {
            priority: 1,
            path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
            offset: 0,
            len: 4,
            expected_crc32: Some(crc32(&include_bytes!("../Cargo.toml")[..4])),
            target,
        };
        for (expected_crc32, ok) in [(req.expected_crc32, true), (Some(0), false)] {
            io.submit(PageReadRequest {
                expected_crc32,
                ..req.clone()
            });
            let done = io.done_rx.recv_timeout(std::time::Duration::from_secs(5))?;
            assert_eq!(done.target, target);
            assert_eq!(done.data.is_ok(), ok);
        }
        Ok(())
    }
}
