//! Bounded file-backed detail requests. The render thread owns demand,
//! generations and physical leases. Workers only see immutable byte ranges.
use anyhow::{Result, ensure};
use engine_assets::TileBlock;
use engine_jobs::io::{IoLane, IoPool, IoReceipt, IoRequest, IoTicket};
use std::{cmp::Reverse, collections::HashMap, path::Path, sync::Arc};

const MAX_RANGES: usize = 48;
const BATCH_TILES: usize = 16;
const BATCH_BYTES: usize = 256 * 1024;
const MAX_BUFFERED: usize = 8 * 1024 * 1024;
const MAX_TILES: usize = 256;
const GRACE: u64 = 16;
const MAX_RETRIES: u8 = 2;
const _: () = assert!(BATCH_BYTES >= engine_assets::CompressedFormat::Rgba8Unorm.svt_tile_bytes());

#[derive(Default, Debug, Clone, Copy)]
pub struct TileIoStats {
    /// Cumulative header, directory and root reads of tiled images.
    pub startup_bytes: u64,
    /// Live compressed tile sources and their directories, excludes the
    /// importer-owned source asset and temporary worker buffers.
    pub source_bytes: u64,
    pub full_tile_bytes: u64,
    pub submitted_tiles: u64,
    pub failed_tiles: u64,
    pub expired_tiles: u64,
    pub pending: u32,
    pub ready: u32,
    pub ready_bytes: u64,
}

enum State {
    Queued,
    Reading(u64),
    Ready(Vec<u8>, IoReceipt),
    // Keep the resident ancestor. Do not retry a damaged immutable block
    // every frame. A fresh registration (e.g. after recook) clears this.
    Failed,
}

struct Demand {
    generation: u64,
    path: Arc<Path>,
    block: TileBlock,
    priority: u16,
    first: u64,
    last: u64,
    retries: u8,
    state: State,
}

impl Demand {
    fn expired(&self, now: u64) -> bool {
        now.saturating_sub(self.last) > GRACE
    }
    fn score(&self, now: u64) -> u16 {
        let age = now.saturating_sub(self.first).min(GRACE) as u16;
        self.priority.saturating_add(age)
    }
}

struct Batch {
    generation: u64,
    keys: Vec<u32>,
    decoded_bytes: usize,
    ticket: IoTicket<Vec<Option<Vec<u8>>>>,
}

pub(super) struct TileReads {
    lane: IoLane,
    // At most one entry per valid logical page in the finite page table.
    pages: HashMap<u32, Demand>,
    batches: Vec<Batch>,
    pub stats: TileIoStats,
}

impl TileReads {
    pub fn new(io: &IoPool) -> Self {
        Self {
            lane: io.lane("TextureTile", MAX_RANGES, MAX_BUFFERED as u64),
            pages: HashMap::new(),
            batches: Vec::new(),
            stats: Default::default(),
        }
    }

    pub fn request(
        &mut self,
        key: u32,
        generation: u64,
        location: (&Arc<Path>, TileBlock),
        priority: u32,
        now: u64,
    ) {
        let priority = priority.min(u16::MAX as u32) as u16;
        let page = self.pages.entry(key).or_insert_with(|| Demand {
            generation,
            path: location.0.clone(),
            block: location.1,
            priority,
            first: now,
            last: now,
            retries: 0,
            state: State::Queued,
        });
        debug_assert_eq!(page.generation, generation);
        page.last = now;
        if priority > page.priority {
            page.priority = priority;
            if let State::Reading(id) = page.state
                && let Some(b) = self.batches.iter().find(|b| b.ticket.receipt().id == id)
            {
                b.ticket.promote(priority);
            }
        }
    }

    pub fn retire(&mut self, generation: u64) {
        // A range never spans registrations. Dropping its ticket cancels
        // pending IO and disconnects a completion already racing this call.
        self.batches.retain(|b| b.generation != generation);
        self.pages.retain(|_, d| d.generation != generation);
    }

    pub fn poll(&mut self, now: u64) -> Vec<(u32, u64)> {
        self.batches.retain_mut(|batch| {
            let Some(done) = batch.ticket.poll() else {
                return true;
            };
            let receipt = batch.ticket.receipt();
            let io_failure = done.is_err();
            let mut pages = done.unwrap_or_default().into_iter();
            for key in &batch.keys {
                let tile = pages.next().flatten();
                let Some(d) = self.pages.get_mut(key) else {
                    continue;
                };
                if d.generation != batch.generation
                    || !matches!(d.state,State::Reading(id) if id==receipt.id)
                {
                    continue;
                }
                d.state = if let Some(bytes) = tile {
                    State::Ready(bytes, receipt.clone())
                } else if io_failure && d.retries < MAX_RETRIES {
                    // Retry transient range reads. A per-tile decode failure is
                    // permanent for this immutable registration.
                    d.retries += 1;
                    State::Queued
                } else {
                    self.stats.failed_tiles += 1;
                    State::Failed
                };
            }
            false
        });
        let mut ready: Vec<_> = self
            .pages
            .iter()
            .filter_map(|(&key, d)| {
                // A worker can finish during a long gap in rendering. Filter
                // before staging, not just at the end-of-frame pruning step.
                (!d.expired(now) && matches!(d.state, State::Ready(..)))
                    .then_some((key, d.generation))
            })
            .collect();
        ready.sort_unstable_by_key(|&(k, _)| (Reverse(self.pages[&k].score(now)), k));
        ready
    }

    pub fn ready(&self, key: u32, generation: u64) -> Option<&[u8]> {
        let d = self.pages.get(&key)?;
        if d.generation == generation
            && let State::Ready(ref bytes, _) = d.state
        {
            Some(bytes)
        } else {
            None
        }
    }

    pub fn installed(&mut self, key: u32, frame: u64) {
        if let Some(Demand {
            state: State::Ready(_, receipt),
            ..
        }) = self.pages.remove(&key)
        {
            receipt.finish("TileInstalled", frame);
        }
    }

    /// Only live demand contributes to pending. A partially expired ticket
    /// still counts in full against the worker output budget.
    fn prune_and_collect(&mut self, frame: u64) -> Vec<(u64, u64, u32)> {
        let mut queue = Vec::new();
        let mut pending = 0;
        self.stats.ready = 0;
        self.stats.ready_bytes = 0;
        self.pages.retain(|&key, d| {
            if matches!(d.state, State::Failed) {
                return true;
            }
            if d.expired(frame) {
                self.stats.expired_tiles += 1;
                return false;
            }
            match &d.state {
                State::Queued => queue.push((d.generation, d.block.offset(), key)),
                State::Ready(data, _) => {
                    self.stats.ready += 1;
                    self.stats.ready_bytes += data.len() as u64;
                }
                _ => {}
            }
            pending += 1;
            true
        });
        self.batches.retain(|b| {
            b.keys.iter().any(|key| {
                self.pages.get(key).is_some_and(
                    |d| matches!(d.state,State::Reading(id) if id==b.ticket.receipt().id),
                )
            })
        });
        self.stats.pending = pending;
        queue
    }

    pub fn issue(&mut self, frame: u64, budget: u32) -> Result<()> {
        let mut queue = self.prune_and_collect(frame);
        if budget == 0 || queue.is_empty() {
            return Ok(());
        }
        // Even when one member has expired, a live batch still owns all its
        // output until the completion is consumed.
        let mut count = self.stats.ready as usize;
        let mut buffered = self.stats.ready_bytes as usize;
        for b in &self.batches {
            count += b.keys.len();
            buffered += b.decoded_bytes;
        }
        let mut credit = (budget as usize)
            .saturating_mul(4)
            .min(MAX_TILES)
            .saturating_sub(count);
        let mut room = MAX_BUFFERED.saturating_sub(buffered);
        if credit == 0 {
            return Ok(());
        }
        // Merge only contiguous demanded tiles. The highest priority member
        // determines the priority of a range. No read touches a cold gap.
        queue.sort_unstable();
        let mut ranges = Vec::new();
        let mut first = 0;
        while first < queue.len() {
            let (generation, start, key) = queue[first];
            let mut size = 0;
            let mut rank = 0;
            let mut end = first;
            let stride = self.pages[&key].block.expanded_bytes();
            for &(g, offset, k) in queue[first..].iter().take(BATCH_TILES.min(credit)) {
                let d = &self.pages[&k];
                if g != generation
                    || offset != start + size as u64
                    || size + d.block.stored_bytes() > BATCH_BYTES
                {
                    break;
                }
                size += d.block.stored_bytes();
                rank = rank.max(d.score(frame));
                end += 1;
            }
            ranges.push((Reverse(rank), first, end, size, stride));
            first = end;
        }
        ranges.sort_unstable();
        for (Reverse(priority), first, end, size, stride) in ranges {
            if self.batches.len() >= MAX_RANGES || credit == 0 {
                break;
            }
            let n = end - first;
            let decoded = n * stride;
            if n > credit || decoded > room {
                continue;
            }
            let (generation, offset, key) = queue[first];
            let path = self.pages[&key].path.clone();
            let (keys, blocks): (Vec<_>, Vec<_>) = queue[first..end]
                .iter()
                .map(|&(_, _, k)| (k, self.pages[&k].block))
                .unzip();
            let req = IoRequest {
                frame,
                priority,
                generation,
                estimated_bytes: size as u64,
            };
            let Some(ticket) = self.lane.try_submit(req, move |ctx| {
                decode_range(ctx, &path, generation, offset, size, blocks)
            })?
            else {
                break;
            };
            for key in &keys {
                self.pages.get_mut(key).unwrap().state = State::Reading(ticket.receipt().id);
            }
            self.batches.push(Batch {
                generation,
                keys,
                decoded_bytes: decoded,
                ticket,
            });
            self.stats.submitted_tiles += n as u64;
            credit -= n;
            room -= decoded;
        }
        Ok(())
    }
}

fn decode_range(
    ctx: &mut engine_jobs::io::IoContext<'_>,
    path: &Path,
    generation: u64,
    offset: u64,
    size: usize,
    blocks: Vec<TileBlock>,
) -> Result<Vec<Option<Vec<u8>>>> {
    let raw = ctx.read_range(path, generation, offset, size)?;
    let trace = ctx.trace();
    let _decode = trace.span("IO", "DecodeTiles");
    let mut decoded = Vec::with_capacity(blocks.len());
    for b in blocks {
        ensure!(!ctx.cancelled(), "tile range cancelled");
        let start = (b.offset() - offset) as usize;
        let result = b.decode(&raw[start..start + b.stored_bytes()]);
        if result.is_err() {
            trace.mark(
                "IOError",
                "InvalidTile",
                &[("generation", generation), ("offset", b.offset())],
            );
        }
        decoded.push(result.ok());
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests;
