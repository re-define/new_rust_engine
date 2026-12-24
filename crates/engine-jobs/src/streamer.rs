//! Generic bounded, priority-aware, generation-guarded async page streamer built on [`IoLane`].
//!
//! Centralizes the asynchronous streaming state machine shared across geometry pages,
//! virtual texture tiles, and world cell payloads:
//! - In-flight deduplication and live priority promotion via [`IoTicket::promote`].
//! - Generation-guarded cancellation (dropping an [`IoTicket`] immediately cancels queued IO).
//! - Frame-budgeted installation and pinned-aware LRU eviction by page count and byte budget.

use crate::io::{IoContext, IoLane, IoReceipt, IoRequest, IoTicket};
use anyhow::Result;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// Admission, throttling, and residency caps for a [`PageStreamer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageStreamerConfig {
    /// Maximum resident pages before LRU eviction triggers (`0` disables page-count eviction).
    pub max_resident_pages: usize,
    /// Maximum resident byte footprint before LRU eviction triggers (`0` disables byte eviction).
    pub max_resident_bytes: u64,
    /// Maximum simultaneous in-flight IO tickets submitted by this streamer.
    pub max_in_flight: usize,
    /// Maximum decoded pages installed per `install_budgeted` call.
    pub max_installs_per_tick: usize,
}

impl Default for PageStreamerConfig {
    fn default() -> Self {
        Self {
            max_resident_pages: 1024,
            max_resident_bytes: 256 * 1024 * 1024,
            max_in_flight: 32,
            max_installs_per_tick: 16,
        }
    }
}

/// Snapshot counters for telemetry and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageStreamerStats {
    pub resident_pages: usize,
    pub resident_bytes: u64,
    pub in_flight: usize,
    pub ready_queued: usize,
    pub requests_submitted: u64,
    pub requests_deduped: u64,
    pub requests_promoted: u64,
    pub requests_backpressured: u64,
    pub pages_installed: u64,
    pub pages_evicted: u64,
    pub pages_cancelled: u64,
    pub pages_failed: u64,
    pub stale_dropped: u64,
}

/// A decoded page ready to be installed into either the streamer's resident map
/// or an external GPU residency table (e.g., virtual textures or geometry page pools).
pub struct ReadyPage<K, P> {
    pub key: K,
    pub payload: P,
    pub estimated_bytes: u64,
    pub generation: u64,
    pub receipt: IoReceipt,
}

struct InFlightEntry<P> {
    ticket: IoTicket<P>,
    priority: u16,
    estimated_bytes: u64,
    generation: u64,
}

struct ResidentEntry<P> {
    payload: P,
    byte_size: u64,
    last_used_tick: u64,
}

/// Reusable async page streamer parameterized by page key `K` and decoded payload `P`.
pub struct PageStreamer<K, P> {
    lane: IoLane,
    config: PageStreamerConfig,
    generation: u64,
    in_flight: HashMap<K, InFlightEntry<P>>,
    ready: VecDeque<ReadyPage<K, P>>,
    resident: HashMap<K, ResidentEntry<P>>,
    resident_bytes: u64,
    counters: PageStreamerStats,
}

impl<K, P> PageStreamer<K, P>
where
    K: Eq + Hash + Clone + Send + 'static,
    P: Send + 'static,
{
    pub fn new(lane: IoLane, config: PageStreamerConfig) -> Self {
        Self {
            lane,
            config,
            generation: 1,
            in_flight: HashMap::new(),
            ready: VecDeque::new(),
            resident: HashMap::new(),
            resident_bytes: 0,
            counters: PageStreamerStats::default(),
        }
    }

    pub fn config(&self) -> PageStreamerConfig {
        self.config
    }

    pub fn set_config(&mut self, config: PageStreamerConfig) {
        self.config = config;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Advance the epoch and cancel every older in-flight ticket and unconsumed ready page.
    /// Resident pages are kept intact; call [`Self::clear_resident`] to drop them too.
    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        let cancelled = self.in_flight.len() as u64;
        self.in_flight.clear(); // Dropping IoTickets cancels queued IO jobs immediately.
        let stale = self.ready.len() as u64;
        self.ready.clear();
        self.counters.pages_cancelled += cancelled;
        self.counters.stale_dropped += stale;
        self.generation
    }

    pub fn contains(&self, key: &K) -> bool {
        self.resident.contains_key(key)
    }

    pub fn is_in_flight(&self, key: &K) -> bool {
        self.in_flight.contains_key(key)
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Promote the priority of an already in-flight ticket for `key`, returning `true` if raised.
    pub fn promote(&mut self, key: &K, priority: u16) -> bool {
        if let Some(entry) = self.in_flight.get_mut(key)
            && priority > entry.priority
        {
            entry.priority = priority;
            entry.ticket.promote(priority);
            self.counters.requests_promoted += 1;
            return true;
        }
        false
    }

    pub fn is_pending_or_resident(&self, key: &K) -> bool {
        self.resident.contains_key(key)
            || self.in_flight.contains_key(key)
            || self.ready.iter().any(|r| &r.key == key)
    }

    /// Look up a resident page and refresh its LRU timestamp.
    pub fn get(&mut self, key: &K, tick: u64) -> Option<&P> {
        let entry = self.resident.get_mut(key)?;
        entry.last_used_tick = entry.last_used_tick.max(tick);
        Some(&entry.payload)
    }

    /// Look up a resident page without modifying its LRU timestamp.
    pub fn peek(&self, key: &K) -> Option<&P> {
        self.resident.get(key).map(|e| &e.payload)
    }

    /// Refresh the LRU timestamp for a resident page if present.
    pub fn touch(&mut self, key: &K, tick: u64) -> bool {
        if let Some(entry) = self.resident.get_mut(key) {
            entry.last_used_tick = entry.last_used_tick.max(tick);
            true
        } else {
            false
        }
    }

    /// Insert an already-decoded page directly into the resident cache (e.g., synchronous root pages).
    pub fn insert_resident(&mut self, key: K, payload: P, byte_size: u64, tick: u64) {
        if let Some(old) = self.resident.insert(
            key,
            ResidentEntry {
                payload,
                byte_size,
                last_used_tick: tick,
            },
        ) {
            self.resident_bytes = self.resident_bytes.saturating_sub(old.byte_size);
        }
        self.resident_bytes = self.resident_bytes.saturating_add(byte_size);
        self.counters.pages_installed += 1;
    }

    pub fn remove_resident(&mut self, key: &K) -> Option<P> {
        let removed = self.resident.remove(key)?;
        self.resident_bytes = self.resident_bytes.saturating_sub(removed.byte_size);
        Some(removed.payload)
    }

    pub fn clear_resident(&mut self) {
        self.resident.clear();
        self.resident_bytes = 0;
    }

    pub fn resident_iter(&self) -> impl Iterator<Item = (&K, &P)> {
        self.resident.iter().map(|(k, e)| (k, &e.payload))
    }

    /// Submit an async page load if `key` is neither resident nor already queued.
    ///
    /// - If already resident, refreshes its LRU tick and returns `Ok(false)`.
    /// - If already in-flight, promotes the ticket if `priority` is higher and returns `Ok(false)`.
    /// - If admission limits are reached (`max_in_flight` or [`IoLane`] backpressure),
    ///   increments `requests_backpressured` and returns `Ok(false)` so the caller retries next frame.
    /// - Returns `Ok(true)` when a new IO job was submitted.
    pub fn request<F>(
        &mut self,
        key: K,
        frame: u64,
        priority: u16,
        estimated_bytes: u64,
        loader: F,
    ) -> Result<bool>
    where
        F: FnOnce(&mut IoContext<'_>) -> Result<P> + Send + 'static,
    {
        self.request_with_io_generation(
            key,
            frame,
            self.generation,
            priority,
            estimated_bytes,
            loader,
        )
    }

    /// Variant of [`Self::request`] passing an explicit `io_generation` tag into [`IoRequest`]
    /// (for multi-asset pools where each asset carries its own IO generation while sharing one streamer).
    pub fn request_with_io_generation<F>(
        &mut self,
        key: K,
        frame: u64,
        io_generation: u64,
        priority: u16,
        estimated_bytes: u64,
        loader: F,
    ) -> Result<bool>
    where
        F: FnOnce(&mut IoContext<'_>) -> Result<P> + Send + 'static,
    {
        if let Some(entry) = self.resident.get_mut(&key) {
            entry.last_used_tick = entry.last_used_tick.max(frame);
            self.counters.requests_deduped += 1;
            return Ok(false);
        }
        if let Some(entry) = self.in_flight.get_mut(&key) {
            self.counters.requests_deduped += 1;
            if priority > entry.priority {
                entry.priority = priority;
                entry.ticket.promote(priority);
                self.counters.requests_promoted += 1;
            }
            return Ok(false);
        }
        if self.ready.iter().any(|r| r.key == key) {
            self.counters.requests_deduped += 1;
            return Ok(false);
        }
        if self.in_flight.len() >= self.config.max_in_flight {
            self.counters.requests_backpressured += 1;
            return Ok(false);
        }

        let req = IoRequest {
            frame,
            generation: io_generation,
            priority,
            estimated_bytes,
        };
        let Some(ticket) = self.lane.try_submit(req, loader)? else {
            self.counters.requests_backpressured += 1;
            return Ok(false);
        };
        self.in_flight.insert(
            key,
            InFlightEntry {
                ticket,
                priority,
                estimated_bytes,
                generation: self.generation,
            },
        );
        self.counters.requests_submitted += 1;
        Ok(true)
    }

    /// Cancel an in-flight or ready (not yet installed) request for `key`.
    pub fn cancel(&mut self, key: &K) -> bool {
        let mut cancelled = false;
        if self.in_flight.remove(key).is_some() {
            self.counters.pages_cancelled += 1;
            cancelled = true;
        }
        if let Some(pos) = self.ready.iter().position(|r| &r.key == key) {
            self.ready.remove(pos);
            self.counters.pages_cancelled += 1;
            cancelled = true;
        }
        cancelled
    }

    /// Cancel all in-flight and ready requests matching `pred`.
    pub fn cancel_where(&mut self, mut pred: impl FnMut(&K) -> bool) -> usize {
        let before_in_flight = self.in_flight.len();
        self.in_flight.retain(|k, _| !pred(k));
        let dropped_in_flight = before_in_flight - self.in_flight.len();

        let before_ready = self.ready.len();
        self.ready.retain(|r| !pred(&r.key));
        let dropped_ready = before_ready - self.ready.len();

        let total = dropped_in_flight + dropped_ready;
        self.counters.pages_cancelled += total as u64;
        total
    }

    /// Non-blocking poll of all in-flight [`IoTicket`]s; moves completed pages into the ready queue
    /// and discards stale generations or failed jobs. Returns the number of newly ready pages.
    pub fn poll_ready(&mut self) -> usize {
        self.poll_ready_inner(None)
    }

    /// Like [`Self::poll_ready`], additionally returning the keys of any in-flight jobs that failed
    /// so external GPU residency tables can clear their pending-IO tracking flags immediately.
    pub fn poll_ready_with_failures(&mut self) -> Vec<K> {
        let mut failed = Vec::new();
        self.poll_ready_inner(Some(&mut failed));
        failed
    }

    fn poll_ready_inner(&mut self, mut failed_out: Option<&mut Vec<K>>) -> usize {
        let mut completed_keys = Vec::new();
        for (key, entry) in &mut self.in_flight {
            if let Some(result) = entry.ticket.poll() {
                completed_keys.push((
                    key.clone(),
                    entry.estimated_bytes,
                    entry.generation,
                    entry.ticket.receipt().clone(),
                    result,
                ));
            }
        }
        let mut newly_ready = 0usize;
        for (key, estimated_bytes, generation, receipt, result) in completed_keys {
            self.in_flight.remove(&key);
            if generation != self.generation {
                self.counters.stale_dropped += 1;
                continue;
            }
            match result {
                Ok(payload) => {
                    self.ready.push_back(ReadyPage {
                        key,
                        payload,
                        estimated_bytes,
                        generation,
                        receipt,
                    });
                    newly_ready += 1;
                }
                Err(_) => {
                    self.counters.pages_failed += 1;
                    if let Some(out) = failed_out.as_deref_mut() {
                        out.push(key);
                    }
                }
            }
        }
        newly_ready
    }

    /// Drain up to `max_count` ready pages for external GPU-side residency management.
    pub fn drain_ready(&mut self, max_count: usize) -> Vec<ReadyPage<K, P>> {
        let count = max_count.min(self.ready.len());
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(page) = self.ready.pop_front() {
                if page.generation != self.generation {
                    self.counters.stale_dropped += 1;
                    continue;
                }
                self.counters.pages_installed += 1;
                out.push(page);
            }
        }
        out
    }

    /// Install up to `config.max_installs_per_tick` decoded pages from the ready queue into the
    /// built-in resident cache, returning the keys installed this tick.
    pub fn install_budgeted(&mut self, tick: u64, byte_size_of: impl Fn(&P) -> u64) -> Vec<K> {
        let budget = self.config.max_installs_per_tick.min(self.ready.len());
        let mut installed = Vec::with_capacity(budget);
        for _ in 0..budget {
            let Some(page) = self.ready.pop_front() else {
                break;
            };
            if page.generation != self.generation {
                self.counters.stale_dropped += 1;
                continue;
            }
            let bytes = byte_size_of(&page.payload);
            page.receipt.finish("PageInstall", tick);
            let key = page.key.clone();
            self.insert_resident(page.key, page.payload, bytes, tick);
            installed.push(key);
        }
        installed
    }

    /// Evict least-recently-used unpinned resident pages until both page-count and byte budgets
    /// are satisfied (or no unpinned pages remain).
    pub fn evict_lru(
        &mut self,
        mut is_pinned: impl FnMut(&K, &P) -> bool,
        mut on_evict: impl FnMut(K, P),
    ) -> usize {
        let over_budget = |count: usize, bytes: u64, cfg: PageStreamerConfig| -> bool {
            (cfg.max_resident_pages > 0 && count > cfg.max_resident_pages)
                || (cfg.max_resident_bytes > 0 && bytes > cfg.max_resident_bytes)
        };
        if !over_budget(self.resident.len(), self.resident_bytes, self.config) {
            return 0;
        }

        let mut candidates: Vec<(u64, K)> = self
            .resident
            .iter()
            .filter(|(k, e)| !is_pinned(k, &e.payload))
            .map(|(k, e)| (e.last_used_tick, k.clone()))
            .collect();
        candidates.sort_unstable_by_key(|(tick, _)| *tick);

        let mut evicted = 0usize;
        for (_, key) in candidates {
            if !over_budget(self.resident.len(), self.resident_bytes, self.config) {
                break;
            }
            if let Some(entry) = self.resident.remove(&key) {
                self.resident_bytes = self.resident_bytes.saturating_sub(entry.byte_size);
                self.counters.pages_evicted += 1;
                evicted += 1;
                on_evict(key, entry.payload);
            }
        }
        evicted
    }

    /// Return current residency and lifetime streaming telemetry counters.
    pub fn stats(&self) -> PageStreamerStats {
        PageStreamerStats {
            resident_pages: self.resident.len(),
            resident_bytes: self.resident_bytes,
            in_flight: self.in_flight.len(),
            ready_queued: self.ready.len(),
            ..self.counters
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::IoPool;
    use engine_core::trace::Trace;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    fn wait_ready<K, P>(streamer: &mut PageStreamer<K, P>, expected_total: usize)
    where
        K: Eq + Hash + Clone + Send + 'static,
        P: Send + 'static,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        while streamer.stats().ready_queued < expected_total {
            streamer.poll_ready();
            if streamer.stats().ready_queued >= expected_total {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for IO pages");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn dedup_promote_install_and_pinned_lru_eviction() -> Result<()> {
        let pool = IoPool::new(2, Trace::default())?;
        let lane = pool.lane("test_pages", 16, 1024 * 1024);
        let mut streamer: PageStreamer<u32, Vec<u8>> = PageStreamer::new(
            lane,
            PageStreamerConfig {
                max_resident_pages: 2,
                max_resident_bytes: 0,
                max_in_flight: 8,
                max_installs_per_tick: 2,
            },
        );

        let loads = Arc::new(AtomicUsize::new(0));
        for page_id in 0..3u32 {
            let counter = loads.clone();
            assert!(streamer.request(page_id, 1, 10, 64, move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(vec![page_id as u8; 64])
            })?);
        }
        // Duplicate request with higher priority promotes instead of resubmitting.
        assert!(!streamer.request(1, 1, 50, 64, |_| Ok(vec![99; 64]))?);
        assert_eq!(streamer.stats().requests_submitted, 3);
        assert_eq!(streamer.stats().requests_deduped, 1);
        assert_eq!(streamer.stats().requests_promoted, 1);

        wait_ready(&mut streamer, 3);
        assert_eq!(loads.load(Ordering::Relaxed), 3);

        // Throttled install: 2 on tick 10, 1 on tick 11.
        let batch1 = streamer.install_budgeted(10, |p| p.len() as u64);
        assert_eq!(batch1.len(), 2);
        let batch2 = streamer.install_budgeted(11, |p| p.len() as u64);
        assert_eq!(batch2.len(), 1);
        assert_eq!(streamer.stats().resident_pages, 3);
        assert_eq!(streamer.stats().resident_bytes, 192);

        // Touch page 0 so it is newer than page 1, and pin page 1 -> page 2 or oldest unpinned gets evicted.
        assert!(streamer.get(&0, 20).is_some());
        assert!(streamer.get(&2, 15).is_some());
        let mut evicted_keys = Vec::new();
        let evicted = streamer.evict_lru(|&k, _| k == 1, |k, _| evicted_keys.push(k));
        assert_eq!(evicted, 1);
        assert_eq!(evicted_keys, vec![2]); // Page 1 is pinned (tick 10), page 0 is tick 20, page 2 is tick 15.
        assert!(streamer.contains(&0));
        assert!(streamer.contains(&1));
        assert!(!streamer.contains(&2));
        assert_eq!(streamer.stats().resident_bytes, 128);
        Ok(())
    }

    #[test]
    fn generation_bump_cancels_in_flight_and_drops_stale_ready() -> Result<()> {
        let pool = IoPool::new(1, Trace::default())?;
        let lane = pool.lane("gen_test", 8, 64 * 1024);
        let mut streamer: PageStreamer<u32, u32> =
            PageStreamer::new(lane, PageStreamerConfig::default());

        assert!(streamer.request(10, 1, 10, 32, |_| Ok(42))?);
        wait_ready(&mut streamer, 1);
        assert_eq!(streamer.stats().ready_queued, 1);

        let new_gen = streamer.bump_generation();
        assert_eq!(new_gen, 2);
        assert_eq!(streamer.stats().ready_queued, 0);
        assert_eq!(streamer.stats().stale_dropped, 1);

        // New generation request completes cleanly.
        assert!(streamer.request(10, 2, 10, 32, |_| Ok(84))?);
        wait_ready(&mut streamer, 1);
        let installed = streamer.install_budgeted(2, |_| 4);
        assert_eq!(installed, vec![10]);
        assert_eq!(streamer.peek(&10), Some(&84));
        Ok(())
    }

    #[test]
    fn backpressure_and_worker_failure_are_counted_cleanly() -> Result<()> {
        let pool = IoPool::new(1, Trace::default())?;
        let lane = pool.lane("bp_test", 4, 64 * 1024);
        let mut streamer: PageStreamer<u32, u32> = PageStreamer::new(
            lane,
            PageStreamerConfig {
                max_in_flight: 1,
                ..Default::default()
            },
        );

        assert!(streamer.request(1, 1, 10, 32, |_| anyhow::bail!("disk error"))?);
        assert!(!streamer.request(2, 1, 10, 32, |_| Ok(2))?);
        assert_eq!(streamer.stats().requests_backpressured, 1);

        let deadline = Instant::now() + Duration::from_secs(5);
        while streamer.stats().in_flight > 0 {
            streamer.poll_ready();
            if streamer.stats().in_flight == 0 {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(streamer.stats().pages_failed, 1);
        assert_eq!(streamer.stats().ready_queued, 0);
        Ok(())
    }
}
