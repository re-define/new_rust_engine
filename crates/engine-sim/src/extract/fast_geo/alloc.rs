//! Dense reusable slot & static page ID allocators for zero-entity `FastGeoPage` batches.

use engine_core::EntityId;
use engine_render_api::snapshot::FAST_GEO_GEN_BIT;
use std::collections::{BTreeMap, BTreeSet};

use engine_telemetry::FastGeoSlotStats;

/// Index by both start (coalescing) and size (one-span best fit). A batch
/// can consume several smaller gaps before extending the live directory.
#[derive(Default)]
pub(in crate::extract) struct FastGeoSlotAllocator {
    end: u32,
    next_gen: u32,
    by_start: BTreeMap<u32, u32>,
    by_size: BTreeSet<(u32, u32)>,
    free: u32,
    peak: u32,
    merges: u32,
}

impl FastGeoSlotAllocator {
    pub(in crate::extract) fn reset(&mut self) {
        self.by_start.clear();
        self.by_size.clear();
        self.free = 0;
        self.peak = 0;
        self.end = 0;
        self.merges = 0;
    }

    pub(super) fn begin_frame(&mut self) {
        self.merges = 0;
    }

    pub(in crate::extract) fn stats(&self) -> FastGeoSlotStats {
        FastGeoSlotStats {
            live: self.end - self.free,
            free: self.free,
            largest_hole: self.by_size.last().map_or(0, |&(n, _)| n),
            end: self.end,
            peak: self.peak,
            merges_this_frame: self.merges,
        }
    }

    fn add_hole(&mut self, start: u32, len: u32) {
        debug_assert!(len != 0 && start + len < self.end);
        self.by_start.insert(start, len);
        self.by_size.insert((len, start));
        self.free += len;
    }

    fn remove_hole(&mut self, start: u32, len: u32) {
        self.by_start.remove(&start);
        self.by_size.remove(&(len, start));
        self.free -= len;
    }

    pub(super) fn allocate(&mut self, count: usize, ids: &mut Vec<EntityId>) {
        debug_assert!(ids.is_empty());
        if count == 0 {
            return;
        }
        let mut remaining = u32::try_from(count).expect("FastGeo column count overflow");
        self.end
            .checked_add(remaining.saturating_sub(self.free))
            .expect("FastGeo surrogate index space exhausted");
        self.next_gen += 1;
        if self.next_gen == EntityId::SYNTHETIC_PHYSICS_BIT {
            self.next_gen = 1;
        }
        let generation = self.next_gen | FAST_GEO_GEN_BIT;
        ids.reserve(count);
        // Choose one fitting span if possible. Otherwise consume holes in
        // ascending order so the emitted column itself is the retirement list.
        let single = self.by_size.range((remaining, 0)..).next().copied();
        while remaining > 0 {
            let Some((len, start)) = single.or_else(|| {
                self.by_start
                    .first_key_value()
                    .map(|(&start, &len)| (len, start))
            }) else {
                let start = self.end;
                self.end += remaining;
                self.peak = self.peak.max(self.end);
                ids.extend((start..self.end).map(|i| EntityId::new(i, generation)));
                break;
            };
            self.remove_hole(start, len);
            let used = remaining.min(len);
            ids.extend((start..start + used).map(|i| EntityId::new(i, generation)));
            if len > used {
                self.add_hole(start + used, len - used);
            }
            remaining -= used;
        }
    }

    pub(super) fn free(&mut self, ids: &[EntityId]) {
        for run in ids.chunk_by(|a, b| b.index == a.index + 1) {
            let mut start = run[0].index;
            let mut end = start + run.len() as u32;
            if let Some((&left, &len)) = self.by_start.range(..start).next_back()
                && left + len == start
            {
                self.remove_hole(left, len);
                start = left;
                self.merges += 1;
            }
            if let Some(&len) = self.by_start.get(&end) {
                self.remove_hole(end, len);
                end += len;
                self.merges += 1;
            }
            if end == self.end {
                self.end = start;
            } else {
                self.add_hole(start, end - start);
            }
        }
    }
}

/// Dense reusable ID allocator for zero-entity `FastGeoStaticCluster` pages mounted directly
/// into `StaticFrame::fast_geo_pages` (`id | FAST_GEO_PAGE_BIT`).
#[derive(Default)]
pub(in crate::extract) struct FastGeoPageIdAllocator {
    next_id: u32,
    free: Vec<u32>,
}

impl FastGeoPageIdAllocator {
    pub(in crate::extract) fn reset(&mut self) {
        self.next_id = 0;
        self.free.clear();
    }

    pub(super) fn alloc(&mut self) -> u32 {
        let raw = if let Some(id) = self.free.pop() {
            id
        } else {
            let id = self.next_id;
            self.next_id = self
                .next_id
                .checked_add(1)
                .expect("FastGeo static page ID space exhausted");
            debug_assert!(id < engine_world::static_scene::FAST_GEO_PAGE_BIT);
            id
        };
        raw | engine_world::static_scene::FAST_GEO_PAGE_BIT
    }

    pub(super) fn free_all(&mut self, ids: &[u32]) {
        for &id in ids {
            self.free
                .push(id & !engine_world::static_scene::FAST_GEO_PAGE_BIT);
        }
    }
}
