//! Zero-migration sparse component & tag storage keyed by generational `EntityId`
//! with full `ComponentTicks` (`added` / `changed`) parity for typed change queries.
//!
//! Attaching or detaching transient gameplay states, tags, or `Relationship` indices
//! (`ChildOf`, `Children`, `BoneSocketChildren`) via `SparseStorage` never relocates
//! entities between archetype tables or 64 KiB spatial blocks.

mod world_ops;
pub(crate) use world_ops::SparseStorage;

use super::{Component, ComponentTicks};
use engine_core::EntityId;
use std::any::Any;

const EMPTY_SLOT: u32 = u32::MAX;
const SPARSE_PAGE_SHIFT: usize = 8;
const SPARSE_PAGE_SIZE: usize = 1 << SPARSE_PAGE_SHIFT;
const SPARSE_PAGE_MASK: usize = SPARSE_PAGE_SIZE - 1;

/// Two-level paged slot array (`256` entries per lazily allocated leaf page).
/// Prevents sparse high `EntityId::index` values from allocating megabytes of empty holes.
struct PagedSlots<T> {
    pages: Vec<Option<Box<Leaf<T>>>>,
}

struct Leaf<T> {
    slots: [T; SPARSE_PAGE_SIZE],
    occupied: u16,
}

impl<T> Default for PagedSlots<T> {
    fn default() -> Self {
        Self { pages: Vec::new() }
    }
}

impl<T: Copy + Eq> PagedSlots<T> {
    #[inline]
    fn get_or(&self, idx: usize, default: T) -> T {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        let Some(Some(page)) = self.pages.get(page_idx) else {
            return default;
        };
        page.slots[idx & SPARSE_PAGE_MASK]
    }

    // Keep occupancy with the allocation. Removing a cell's final index frees
    // its leaf even if unrelated entities keep this component type alive.
    fn set(&mut self, idx: usize, value: T, empty: T) {
        let i = idx >> SPARSE_PAGE_SHIFT;
        if self.pages.len() <= i {
            if value == empty {
                return;
            }
            self.pages.resize_with(i + 1, || None);
        }
        if value == empty && self.pages[i].is_none() {
            return;
        }
        let leaf = self.pages[i].get_or_insert_with(|| {
            Box::new(Leaf {
                slots: [empty; SPARSE_PAGE_SIZE],
                occupied: 0,
            })
        });
        let previous = std::mem::replace(&mut leaf.slots[idx & SPARSE_PAGE_MASK], value);
        match (previous == empty, value == empty) {
            (true, false) => leaf.occupied += 1,
            (false, true) => {
                leaf.occupied -= 1;
                if leaf.occupied == 0 {
                    self.pages[i] = None;
                    while self.pages.last().is_some_and(Option::is_none) {
                        self.pages.pop();
                    }
                    // Hysteresis avoids reallocating the directory on every boundary.
                    if self.pages.capacity() > self.pages.len().saturating_mul(4).max(64) {
                        self.pages.shrink_to(self.pages.len().max(16));
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn allocated_pages(&self) -> usize {
        self.pages.iter().filter(|p| p.is_some()).count()
    }
}

/// Dense-packed sparse set for a single component type `T`, indexed by `EntityId::index`
/// through a two-level paged sparse directory with generational validation and `ComponentTicks`.
pub struct SparseSet<T: Component> {
    sparse: PagedSlots<u32>,
    pub(super) disabled: super::enabled::DisabledRows,
    ids: Vec<EntityId>,
    values: Vec<T>,
    ticks: Vec<ComponentTicks>,
    last: u64,
    last_added: u64,
}

impl<T: Component> Default for SparseSet<T> {
    fn default() -> Self {
        Self {
            sparse: PagedSlots::default(),
            disabled: Default::default(),
            ids: Vec::new(),
            values: Vec::new(),
            ticks: Vec::new(),
            last: 0,
            last_added: 0,
        }
    }
}

impl<T: Component> SparseSet<T> {
    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    #[inline]
    pub fn allocated_sparse_pages(&self) -> usize {
        self.sparse.allocated_pages()
    }

    #[inline]
    pub fn last_tick(&self) -> u64 {
        self.last
    }

    #[inline]
    pub fn last_added_tick(&self) -> u64 {
        self.last_added
    }

    #[inline]
    pub(crate) fn dense_index(&self, id: EntityId) -> Option<usize> {
        let slot = self.sparse.get_or(id.index as usize, EMPTY_SLOT);
        if slot == EMPTY_SLOT {
            return None;
        }
        let idx = slot as usize;
        (self.ids[idx] == id).then_some(idx)
    }

    #[inline]
    pub fn contains(&self, id: EntityId) -> bool {
        self.dense_index(id).is_some()
    }

    #[inline]
    pub fn get(&self, id: EntityId) -> Option<&T> {
        self.dense_index(id).map(|i| &self.values[i])
    }

    #[inline]
    pub fn ticks_of(&self, id: EntityId) -> Option<ComponentTicks> {
        self.dense_index(id).map(|i| self.ticks[i])
    }

    #[inline]
    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut T> {
        self.dense_index(id).map(|i| &mut self.values[i])
    }

    #[inline]
    pub fn get_mut_at_tick(&mut self, id: EntityId, tick: u64) -> Option<&mut T> {
        let i = self.dense_index(id)?;
        self.ticks[i].changed = tick;
        self.last = self.last.max(tick);
        Some(&mut self.values[i])
    }

    /// Inserts or replaces a sparse value for `id` at `self.last`. Returns `(inserted_new, previous_value)`.
    pub fn insert(&mut self, id: EntityId, value: T) -> (bool, Option<T>) {
        self.insert_at_tick(id, value, self.last)
    }

    /// Inserts or replaces a sparse value for `id`, stamping `ComponentTicks`.
    pub fn insert_at_tick(&mut self, id: EntityId, value: T, tick: u64) -> (bool, Option<T>) {
        let idx = id.index as usize;
        self.last = self.last.max(tick);
        let slot = self.sparse.get_or(idx, EMPTY_SLOT);
        if slot != EMPTY_SLOT {
            let dense = slot as usize;
            if self.ids[dense] == id {
                let prev = std::mem::replace(&mut self.values[dense], value);
                self.ticks[dense].changed = tick;
                return (false, Some(prev));
            }
            // Stale generation left behind if an entity was recycled without cleanup.
            self.ids[dense] = id;
            self.disabled.set(dense, false);
            self.values[dense] = value;
            self.ticks[dense] = ComponentTicks {
                added: tick,
                changed: tick,
            };
            self.last_added = self.last_added.max(tick);
            return (true, None);
        }
        let dense = self.ids.len();
        self.sparse.set(idx, dense as u32, EMPTY_SLOT);
        self.ids.push(id);
        self.values.push(value);
        self.ticks.push(ComponentTicks {
            added: tick,
            changed: tick,
        });
        self.last_added = self.last_added.max(tick);
        (true, None)
    }

    pub fn remove(&mut self, id: EntityId) -> Option<T> {
        let dense = self.dense_index(id)?;
        let idx = id.index as usize;
        self.sparse.set(idx, EMPTY_SLOT, EMPTY_SLOT);
        self.ids.swap_remove(dense);
        let removed = self.values.swap_remove(dense);
        self.ticks.swap_remove(dense);
        self.disabled.swap_remove(dense, self.ticks.len());
        if let Some(&moved) = self.ids.get(dense) {
            self.sparse
                .set(moved.index as usize, dense as u32, EMPTY_SLOT);
        }
        Some(removed)
    }

    #[inline]
    pub fn ids(&self) -> &[EntityId] {
        &self.ids
    }

    #[inline]
    pub fn values(&self) -> &[T] {
        &self.values
    }

    #[inline]
    pub fn values_mut(&mut self) -> &mut [T] {
        &mut self.values
    }

    #[inline]
    pub fn ticks(&self) -> &[ComponentTicks] {
        &self.ticks
    }

    #[inline]
    pub fn mark_all_changed(&mut self, tick: u64) {
        self.mark_range_changed(0..self.ticks.len(), tick);
    }

    pub(super) fn mark_range_changed(&mut self, rows: std::ops::Range<usize>, tick: u64) {
        self.last = self.last.max(tick);
        for t in &mut self.ticks[rows] {
            t.changed = tick;
        }
    }

    /// Borrow mutable references to `values` at caller-selected unique `(dense_index, out_slot)`
    /// pairs, stamping `ticks[dense].changed = tick` only for actually yielded entries.
    pub(crate) fn gather_mut_by_dense<'a>(
        &'a mut self,
        entries: &mut [(usize, usize)],
        out_len: usize,
        tick: u64,
    ) -> Vec<Option<&'a mut T>> {
        let mut out = Vec::with_capacity(out_len);
        out.resize_with(out_len, || None);
        if entries.is_empty() {
            return out;
        }
        entries.sort_unstable_by_key(|&(dense, _)| dense);
        self.last = self.last.max(tick);
        for &(dense, _) in entries.iter() {
            self.ticks[dense].changed = tick;
        }
        let mut iter = self.values.iter_mut();
        let mut start = 0usize;
        for &(dense, out_idx) in entries.iter() {
            out[out_idx] = iter.nth(dense - start);
            start = dense + 1;
        }
        out
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.ids.iter().copied().zip(&self.values)
    }

    #[inline]
    pub fn iter_with_ticks(&self) -> impl Iterator<Item = (EntityId, &T, ComponentTicks)> {
        self.ids
            .iter()
            .copied()
            .zip(&self.values)
            .zip(&self.ticks)
            .map(|((id, v), &t)| (id, v, t))
    }

    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        self.ids.iter().copied().zip(&mut self.values)
    }

    pub(super) fn tracked_iter_mut(
        &mut self,
        tick: u64,
    ) -> impl Iterator<Item = (EntityId, &mut T)> {
        let last = &mut self.last;
        self.ids
            .iter()
            .copied()
            .zip(&mut self.values)
            .zip(&mut self.ticks)
            .map(move |(pair, stamp)| {
                stamp.changed = tick;
                *last = tick;
                pair
            })
    }
}

pub(crate) trait TypeErasedSparse: Any + Send + Sync {
    fn dense_row(&self, id: EntityId) -> Option<usize>;
    fn enabled_at(&self, row: usize) -> bool;
    fn contains_erased(&self, id: EntityId) -> bool;
    fn last_tick_erased(&self) -> u64;
    fn last_added_tick_erased(&self) -> u64;
    fn remove_erased(&mut self, id: EntityId) -> bool;
    fn len_erased(&self) -> usize;
    fn ids_and_ticks_erased(&self) -> (&[EntityId], &[ComponentTicks]);
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Component> TypeErasedSparse for SparseSet<T> {
    fn dense_row(&self, id: EntityId) -> Option<usize> {
        self.dense_index(id)
    }
    fn enabled_at(&self, row: usize) -> bool {
        !self.disabled.contains(row)
    }
    fn contains_erased(&self, id: EntityId) -> bool {
        self.contains(id)
    }
    fn last_tick_erased(&self) -> u64 {
        self.last_tick()
    }
    fn last_added_tick_erased(&self) -> u64 {
        self.last_added_tick()
    }
    fn remove_erased(&mut self, id: EntityId) -> bool {
        self.remove(id).is_some()
    }
    fn len_erased(&self) -> usize {
        self.len()
    }
    fn ids_and_ticks_erased(&self) -> (&[EntityId], &[ComponentTicks]) {
        (&self.ids, &self.ticks)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paged_sparse_set_avoids_dense_holes_for_high_entity_indices() {
        let mut set = SparseSet::<u32>::default();
        let hi = EntityId {
            index: 100_000,
            generation: 3,
        };
        let lo = EntityId {
            index: 5,
            generation: 1,
        };
        assert_eq!(set.insert_at_tick(hi, 42, 10), (true, None));
        assert_eq!(set.allocated_sparse_pages(), 1);
        assert_eq!(set.get(hi), Some(&42));
        assert_eq!(set.get(lo), None);

        assert_eq!(set.insert_at_tick(lo, 7, 11), (true, None));
        assert_eq!(set.allocated_sparse_pages(), 2);
        assert_eq!(set.remove(hi), Some(42));
        assert_eq!(set.get(hi), None);
        assert_eq!(set.get(lo), Some(&7));
        assert_eq!(set.allocated_sparse_pages(), 1);
        assert_eq!(set.remove(lo), Some(7));
        assert_eq!(set.allocated_sparse_pages(), 0);
        assert!(set.sparse.pages.is_empty());
    }
}
