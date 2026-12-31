//! Dense reusable slot & static page ID allocators for zero-entity `FastGeoPage` batches.

use engine_render_api::snapshot::FAST_GEO_GEN_BIT;

/// Compact, collision-free surrogate `EntityId` allocator for mounted `FastGeoPage` batches.
/// Uses `FAST_GEO_GEN_BIT` so indices start at `0` in a dedicated `FrameColumn` namespace,
/// avoiding both random-hash collisions and huge sparse directory allocations while keeping
/// GPU instance slots 100% stable across frames.
#[derive(Default)]
pub(in crate::extract) struct FastGeoSlotAllocator {
    next_index: u32,
    next_gen: u32,
    free: Vec<(u32, u32)>,
}

impl FastGeoSlotAllocator {
    pub(in crate::extract) fn reset(&mut self) {
        self.next_index = 0;
        self.free.clear();
        self.next_gen = self.next_gen.wrapping_add(1);
    }

    pub(super) fn alloc(&mut self, count: u32) -> ((u32, u32), u32) {
        self.next_gen = self.next_gen.wrapping_add(1);
        if self.next_gen == 0 || self.next_gen >= engine_core::EntityId::SYNTHETIC_PHYSICS_BIT {
            self.next_gen = 1;
        }
        let gen_id = self.next_gen | FAST_GEO_GEN_BIT;
        if count == 0 {
            return ((0, 0), gen_id);
        }
        if let Some(pos) = self.free.iter().position(|&(_, len)| len >= count) {
            let (start, len) = self.free[pos];
            if len == count {
                self.free.swap_remove(pos);
            } else {
                self.free[pos] = (start + count, len - count);
            }
            return ((start, count), gen_id);
        }
        let start = self.next_index;
        self.next_index = self
            .next_index
            .checked_add(count)
            .expect("FastGeo surrogate index space exhausted");
        ((start, count), gen_id)
    }

    pub(super) fn free(&mut self, range: (u32, u32)) {
        let (start, len) = range;
        if len == 0 {
            return;
        }
        self.free.push((start, len));
        self.free.sort_unstable_by_key(|&(s, _)| s);
        let mut write = 0usize;
        for read in 0..self.free.len() {
            let (s, l) = self.free[read];
            if write > 0 {
                let (ps, pl) = self.free[write - 1];
                if ps + pl == s {
                    self.free[write - 1].1 = pl + l;
                    continue;
                }
            }
            self.free[write] = (s, l);
            write += 1;
        }
        self.free.truncate(write);
        while let Some(&(s, l)) = self.free.last() {
            if s + l == self.next_index {
                self.next_index = s;
                self.free.pop();
            } else {
                break;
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
