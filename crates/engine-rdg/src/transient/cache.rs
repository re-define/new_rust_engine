//! Multi-slot Placed Resource cache with configurable epoch GC latency and hit/miss telemetry.

use std::collections::HashMap;
use std::hash::Hash;

/// UE `TRHITransientResourceCache`-style Placed Resource hash cache with configurable
/// garbage-collection latency (default 16 cycles) and hit/miss counters.
///
/// Stores a per-key bucket `Vec<(V, u64)>` because multiple disjoint-lifetime aliased
/// resources legitimately share the exact same `(extent, format, usage, heap_id, byte_start)`
/// key — `release` MUST NEVER overwrite/drop an existing live GPU resource in-place!
pub struct PlacedResourceCache<K: Eq + Hash, V> {
    entries: HashMap<K, Vec<(V, u64)>>,
    count: usize,
    gc_latency: u64,
    max_entries: usize,
    pub hits: u32,
    pub misses: u32,
}

impl<K: Eq + Hash, V> Default for PlacedResourceCache<K, V> {
    fn default() -> Self {
        Self::new(64, 16)
    }
}

impl<K: Eq + Hash, V> PlacedResourceCache<K, V> {
    pub fn new(max_entries: usize, gc_latency: u64) -> Self {
        Self {
            entries: HashMap::new(),
            count: 0,
            gc_latency: gc_latency.max(1),
            max_entries: max_entries.max(1),
            hits: 0,
            misses: 0,
        }
    }

    /// Acquire a cached placed resource matching `key`.
    pub fn acquire(&mut self, key: &K) -> Option<V> {
        let result = if let Some(bucket) = self.entries.get_mut(key) {
            let val = bucket.pop().map(|(v, _)| v);
            let empty = bucket.is_empty();
            if empty {
                self.entries.remove(key);
            }
            val
        } else {
            None
        };
        if let Some(val) = result {
            self.count -= 1;
            self.hits += 1;
            Some(val)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Return a placed resource to the cache for future reuse without ever dropping
    /// another aliased resource that shares the same placement key.
    pub fn release(&mut self, key: K, value: V, epoch: u64) {
        self.entries.entry(key).or_default().push((value, epoch));
        self.count += 1;
    }

    /// Evict entries older than `gc_latency` epochs (or oldest entries past `max_entries`),
    /// returning evicted values so the caller can retire them through the deferred deletion queue.
    pub fn collect_garbage(&mut self, current_epoch: u64) -> Vec<V> {
        let mut evicted = Vec::new();
        let gc_latency = self.gc_latency;
        self.entries.retain(|_, bucket| {
            let mut i = 0;
            while i < bucket.len() {
                if current_epoch.saturating_sub(bucket[i].1) > gc_latency {
                    let (v, _) = bucket.swap_remove(i);
                    evicted.push(v);
                    self.count -= 1;
                } else {
                    i += 1;
                }
            }
            !bucket.is_empty()
        });
        while self.count > self.max_entries {
            let Some(min_epoch) = self
                .entries
                .values()
                .flat_map(|b| b.iter().map(|(_, e)| *e))
                .min()
            else {
                break;
            };
            let mut removed_one = false;
            self.entries.retain(|_, bucket| {
                if !removed_one && let Some(pos) = bucket.iter().position(|(_, e)| *e == min_epoch)
                {
                    let (v, _) = bucket.swap_remove(pos);
                    evicted.push(v);
                    self.count -= 1;
                    removed_one = true;
                }
                !bucket.is_empty()
            });
            if !removed_one {
                break;
            }
        }
        evicted
    }

    /// Immediately evict all cached entries matching `pred` (e.g. when a physical heap is replaced)
    /// so dead physical heaps are never pinned inside the Placed Resource cache.
    pub fn evict_where(&mut self, mut pred: impl FnMut(&K) -> bool) -> Vec<V> {
        let mut evicted = Vec::new();
        self.entries.retain(|k, bucket| {
            if pred(k) {
                self.count -= bucket.len();
                evicted.extend(bucket.drain(..).map(|(v, _)| v));
                false
            } else {
                true
            }
        });
        evicted
    }

    pub fn drain_all(&mut self) -> Vec<V> {
        self.count = 0;
        self.entries
            .drain()
            .flat_map(|(_, bucket)| bucket.into_iter().map(|(v, _)| v))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}
