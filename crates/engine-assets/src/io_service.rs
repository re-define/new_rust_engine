use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};

pub const PAGE_BYTES: usize = 64 * 1024;

/// Compile-time IEEE 802.3 CRC32 table matching `render_lab`'s `.pages` integrity checksum.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ u32::from(b)) & 0xff) as usize];
    }
    !crc
}

#[derive(Clone, Debug)]
pub enum PageTarget {
    CpuChunkStaging { chunk_coord: [i32; 3] },
    GpuVirtualPage { unit_id: u32, page_in_unit: u16 },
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

/// Dedicated background IO & Streaming thread serving both CPU chunk loads and
/// GPU 64 KiB `.pages` virtual geometry / texture page reads without stalling GT or RT.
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
                let file_cache: Mutex<std::collections::HashMap<PathBuf, File>> =
                    Mutex::new(std::collections::HashMap::new());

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
                        let res = read_page(&file_cache, &req);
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

fn read_page(
    cache: &Mutex<std::collections::HashMap<PathBuf, File>>,
    req: &PageReadRequest,
) -> Result<Vec<u8>> {
    let mut guard = cache.lock().unwrap();
    if !guard.contains_key(&req.path) {
        let f = File::open(&req.path)
            .with_context(|| format!("open streaming page file {}", req.path.display()))?;
        guard.insert(req.path.clone(), f);
    }
    let file = guard.get_mut(&req.path).unwrap();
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
