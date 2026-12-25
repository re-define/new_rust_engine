//! Zero-migration sparse component & tag storage keyed by generational `EntityId`
//! with full `ComponentTicks` (`added` / `changed`) parity for typed change queries.
//!
//! Attaching or detaching transient gameplay states, tags, or `Relationship` indices
//! (`ChildOf`, `Children`, `BoneSocketChildren`) via `SparseStorage` never relocates
//! entities between archetype tables or 64 KiB spatial blocks.

use super::{
    Component, ComponentTicks, StructuralEvent,
    messages::{OnAdd, OnInsert, OnRemove, OnReplace},
    metadata::HookKind,
};
use crate::World;
use engine_core::EntityId;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
};

const EMPTY_SLOT: u32 = u32::MAX;
const SPARSE_PAGE_SHIFT: usize = 8;
const SPARSE_PAGE_SIZE: usize = 1 << SPARSE_PAGE_SHIFT;
const SPARSE_PAGE_MASK: usize = SPARSE_PAGE_SIZE - 1;

/// Two-level paged sparse index (`256` slots / `1 KiB` per allocated leaf page).
/// Prevents sparse high `EntityId::index` values from allocating megabytes of empty `EMPTY_SLOT` holes.
#[derive(Default)]
struct PagedSparseIndex {
    pages: Vec<Option<Box<[u32; SPARSE_PAGE_SIZE]>>>,
}

impl PagedSparseIndex {
    #[inline]
    fn get(&self, idx: usize) -> u32 {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        let Some(Some(page)) = self.pages.get(page_idx) else {
            return EMPTY_SLOT;
        };
        page[idx & SPARSE_PAGE_MASK]
    }

    #[inline]
    fn set(&mut self, idx: usize, slot: u32) {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        if page_idx >= self.pages.len() {
            self.pages.resize_with(page_idx + 1, || None);
        }
        let page = self.pages[page_idx]
            .get_or_insert_with(|| Box::new([EMPTY_SLOT; SPARSE_PAGE_SIZE]));
        page[idx & SPARSE_PAGE_MASK] = slot;
    }

    #[inline]
    fn clear(&mut self, idx: usize) {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        if let Some(Some(page)) = self.pages.get_mut(page_idx) {
            page[idx & SPARSE_PAGE_MASK] = EMPTY_SLOT;
        }
    }

    #[inline]
    fn allocated_pages(&self) -> usize {
        self.pages.iter().filter(|p| p.is_some()).count()
    }
}

/// Two-level paged per-entity sparse attachment counters (`256` slots / `512 B` per leaf page).
#[derive(Default)]
struct PagedAttachCounts {
    pages: Vec<Option<Box<[u16; SPARSE_PAGE_SIZE]>>>,
}

impl PagedAttachCounts {
    #[inline]
    fn get(&self, idx: usize) -> u16 {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        let Some(Some(page)) = self.pages.get(page_idx) else {
            return 0;
        };
        page[idx & SPARSE_PAGE_MASK]
    }

    #[inline]
    fn inc(&mut self, idx: usize) {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        if page_idx >= self.pages.len() {
            self.pages.resize_with(page_idx + 1, || None);
        }
        let page = self.pages[page_idx].get_or_insert_with(|| Box::new([0u16; SPARSE_PAGE_SIZE]));
        let slot = &mut page[idx & SPARSE_PAGE_MASK];
        *slot = slot.saturating_add(1);
    }

    #[inline]
    fn dec(&mut self, idx: usize) {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        if let Some(Some(page)) = self.pages.get_mut(page_idx) {
            let slot = &mut page[idx & SPARSE_PAGE_MASK];
            *slot = slot.saturating_sub(1);
        }
    }

    #[inline]
    fn take(&mut self, idx: usize) -> u16 {
        let page_idx = idx >> SPARSE_PAGE_SHIFT;
        let Some(Some(page)) = self.pages.get_mut(page_idx) else {
            return 0;
        };
        std::mem::take(&mut page[idx & SPARSE_PAGE_MASK])
    }
}

/// Dense-packed sparse set for a single component type `T`, indexed by `EntityId::index`
/// through a two-level paged sparse directory with generational validation and `ComponentTicks`.
pub struct SparseSet<T: Component> {
    sparse: PagedSparseIndex,
    ids: Vec<EntityId>,
    values: Vec<T>,
    ticks: Vec<ComponentTicks>,
    last: u64,
    last_added: u64,
}

impl<T: Component> Default for SparseSet<T> {
    fn default() -> Self {
        Self {
            sparse: PagedSparseIndex::default(),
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
        let slot = self.sparse.get(id.index as usize);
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

    /// Inserts or replaces a sparse value for `id` at tick `0`. Returns `(inserted_new, previous_value)`.
    pub fn insert(&mut self, id: EntityId, value: T) -> (bool, Option<T>) {
        self.insert_at_tick(id, value, self.last)
    }

    /// Inserts or replaces a sparse value for `id`, stamping `ComponentTicks`.
    pub fn insert_at_tick(&mut self, id: EntityId, value: T, tick: u64) -> (bool, Option<T>) {
        let idx = id.index as usize;
        self.last = self.last.max(tick);
        let slot = self.sparse.get(idx);
        if slot != EMPTY_SLOT {
            let dense = slot as usize;
            if self.ids[dense] == id {
                let prev = std::mem::replace(&mut self.values[dense], value);
                self.ticks[dense].changed = tick;
                return (false, Some(prev));
            }
            // Stale generation left behind if an entity was recycled without cleanup.
            self.ids[dense] = id;
            self.values[dense] = value;
            self.ticks[dense] = ComponentTicks {
                added: tick,
                changed: tick,
            };
            self.last_added = self.last_added.max(tick);
            return (true, None);
        }
        let dense = self.ids.len();
        self.sparse.set(idx, dense as u32);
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
        self.sparse.clear(idx);
        self.ids.swap_remove(dense);
        let removed = self.values.swap_remove(dense);
        self.ticks.swap_remove(dense);
        if let Some(&moved) = self.ids.get(dense) {
            self.sparse.set(moved.index as usize, dense as u32);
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
        self.last = self.last.max(tick);
        for t in &mut self.ticks {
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
}

pub(crate) trait TypeErasedSparse: Any + Send + Sync {
    fn contains_erased(&self, id: EntityId) -> bool;
    fn ticks_of_erased(&self, id: EntityId) -> Option<ComponentTicks>;
    fn last_tick_erased(&self) -> u64;
    fn last_added_tick_erased(&self) -> u64;
    fn remove_erased(&mut self, id: EntityId) -> bool;
    fn len_erased(&self) -> usize;
    fn ids_and_ticks_erased(&self) -> Vec<(EntityId, ComponentTicks)>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Component> TypeErasedSparse for SparseSet<T> {
    fn contains_erased(&self, id: EntityId) -> bool {
        self.contains(id)
    }
    fn ticks_of_erased(&self, id: EntityId) -> Option<ComponentTicks> {
        self.ticks_of(id)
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
    fn ids_and_ticks_erased(&self) -> Vec<(EntityId, ComponentTicks)> {
        self.ids
            .iter()
            .copied()
            .zip(self.ticks.iter().copied())
            .collect()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// World-owned container of type-erased sparse sets with per-entity attachment counts so
/// despawning entities with zero sparse attachments incurs O(1) cost (a single zero check).
#[derive(Default)]
pub(crate) struct SparseStorage {
    pub(super) sets: HashMap<TypeId, Box<dyn TypeErasedSparse>>,
    /// Paged number of sparse components currently attached to `entity.index`.
    attached_counts: PagedAttachCounts,
}

impl SparseStorage {
    pub(crate) fn insert_at_tick<T: Component>(
        &mut self,
        id: EntityId,
        value: T,
        tick: u64,
    ) -> (bool, Option<T>) {
        let set = self
            .sets
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(SparseSet::<T>::default()))
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()
            .unwrap();
        let (is_new, prev) = set.insert_at_tick(id, value, tick);
        if is_new {
            self.attached_counts.inc(id.index as usize);
        }
        (is_new, prev)
    }

    pub(crate) fn remove<T: Component>(&mut self, id: EntityId) -> Option<T> {
        let set = self
            .sets
            .get_mut(&TypeId::of::<T>())?
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()?;
        let removed = set.remove(id)?;
        self.attached_counts.dec(id.index as usize);
        Some(removed)
    }

    pub(crate) fn set<T: Component>(&self) -> Option<&SparseSet<T>> {
        self.sets
            .get(&TypeId::of::<T>())?
            .as_any()
            .downcast_ref::<SparseSet<T>>()
    }

    pub(crate) fn set_mut<T: Component>(&mut self) -> Option<&mut SparseSet<T>> {
        self.sets
            .get_mut(&TypeId::of::<T>())?
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()
    }

    /// Borrow two distinct `SparseSet`s mutably in one safe pass (zero `unsafe`).
    pub(crate) fn sets_pair_mut<A: Component, B: Component>(
        &mut self,
    ) -> (Option<&mut SparseSet<A>>, Option<&mut SparseSet<B>>) {
        let ta = TypeId::of::<A>();
        let tb = TypeId::of::<B>();
        debug_assert_ne!(ta, tb);
        let (mut a, mut b) = (None, None);
        for (&ty, set) in &mut self.sets {
            if ty == ta {
                a = set.as_any_mut().downcast_mut::<SparseSet<A>>();
            } else if ty == tb {
                b = set.as_any_mut().downcast_mut::<SparseSet<B>>();
            }
        }
        (a, b)
    }

    /// Borrow three distinct `SparseSet`s mutably in one safe pass (zero `unsafe`).
    #[allow(clippy::type_complexity)]
    pub(crate) fn sets_triple_mut<A: Component, B: Component, C: Component>(
        &mut self,
    ) -> (
        Option<&mut SparseSet<A>>,
        Option<&mut SparseSet<B>>,
        Option<&mut SparseSet<C>>,
    ) {
        let ta = TypeId::of::<A>();
        let tb = TypeId::of::<B>();
        let tc = TypeId::of::<C>();
        debug_assert!(ta != tb && ta != tc && tb != tc);
        let (mut a, mut b, mut c) = (None, None, None);
        for (&ty, set) in &mut self.sets {
            if ty == ta {
                a = set.as_any_mut().downcast_mut::<SparseSet<A>>();
            } else if ty == tb {
                b = set.as_any_mut().downcast_mut::<SparseSet<B>>();
            } else if ty == tc {
                c = set.as_any_mut().downcast_mut::<SparseSet<C>>();
            }
        }
        (a, b, c)
    }

    pub(crate) fn ensure_set<T: Component>(&mut self) -> &mut SparseSet<T> {
        self.sets
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(SparseSet::<T>::default()))
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()
            .unwrap()
    }

    pub(crate) fn ids_and_ticks_erased(
        &self,
        ty: TypeId,
    ) -> Option<Vec<(EntityId, ComponentTicks)>> {
        Some(self.sets.get(&ty)?.ids_and_ticks_erased())
    }

    /// Collect all sparse component `TypeId`s currently attached to `id` (empty fast-path when count == 0).
    pub(crate) fn attached_types_for(&self, id: EntityId) -> Vec<TypeId> {
        let count = self.attached_counts.get(id.index as usize);
        if count == 0 {
            return Vec::new();
        }
        let mut types = Vec::with_capacity(count as usize);
        for (&ty, set) in &self.sets {
            if set.contains_erased(id) {
                types.push(ty);
                if types.len() == count as usize {
                    break;
                }
            }
        }
        types
    }

    /// Remove all sparse components belonging to `id` and return removed `TypeId`s.
    /// O(1) fast-path when `id` has none.
    pub(crate) fn clear_entity(&mut self, id: EntityId) -> Vec<TypeId> {
        let mut remaining = self.attached_counts.take(id.index as usize);
        if remaining == 0 {
            return Vec::new();
        }
        let mut removed = Vec::with_capacity(remaining as usize);
        for (&ty, set) in &mut self.sets {
            if set.remove_erased(id) {
                removed.push(ty);
                remaining = remaining.saturating_sub(1);
                if remaining == 0 {
                    break;
                }
            }
        }
        removed
    }

    pub(crate) fn total_entries(&self) -> usize {
        self.sets.values().map(|s| s.len_erased()).sum()
    }
}

impl World {
    pub(crate) fn insert_sparse_internal<T: Component>(&mut self, id: EntityId, value: T) -> bool {
        if !self.is_alive(id) {
            return false;
        }
        let ty = TypeId::of::<T>();
        self.begin_structural_scope();
        let existed = self.sparse.set::<T>().is_some_and(|s| s.contains(id));
        let tick = self.components.changes.advance();
        if existed {
            self.run_component_hooks(id, ty, HookKind::OnReplace, tick);
            self.emit_structural(StructuralEvent::ComponentReplaced {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(OnReplace::<T>::new(id, tick));
        } else {
            self.ensure_component_requirements(id, ty);
        }
        self.components.changes.write(ty);
        self.sparse.insert_at_tick(id, value, tick);
        if !existed {
            self.run_component_hooks(id, ty, HookKind::OnAdd, tick);
            self.emit_structural(StructuralEvent::ComponentAdded {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(OnAdd::<T>::new(id, tick));
        }
        self.run_component_hooks(id, ty, HookKind::OnInsert, tick);
        self.emit_structural(StructuralEvent::ComponentInserted {
            entity: id,
            component: ty,
            tick,
        });
        self.emit_lifecycle_observer(OnInsert::<T>::new(id, tick));
        self.end_structural_scope();
        true
    }

    pub(crate) fn remove_sparse_internal<T: Component>(&mut self, id: EntityId) -> Option<T> {
        if !self.is_alive(id) {
            return None;
        }
        let ty = TypeId::of::<T>();
        if !self.sparse.set::<T>().is_some_and(|s| s.contains(id)) {
            return None;
        }
        self.begin_structural_scope();
        let tick = self.components.changes.advance();
        self.run_component_hooks(id, ty, HookKind::OnRemove, tick);
        let removed = self.sparse.remove::<T>(id);
        if removed.is_some() {
            self.components.changes.remove(ty, id, tick);
            self.emit_structural(StructuralEvent::ComponentRemoved {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(OnRemove::<T>::new(id, tick));
        }
        self.end_structural_scope();
        removed
    }

    /// Attach or overwrite a zero-migration sparse component or tag on `id`.
    /// Never moves `id` between archetype tables or 64 KiB arena blocks.
    pub fn insert_sparse<T: Component>(&mut self, id: EntityId, value: T) -> bool {
        self.insert_sparse_internal(id, value)
    }

    /// Detach a sparse component or tag from `id` without moving its archetype row.
    pub fn remove_sparse<T: Component>(&mut self, id: EntityId) -> Option<T> {
        self.remove_sparse_internal::<T>(id)
    }

    /// Read a sparse component attached to `id`.
    pub fn sparse<T: Component>(&self, id: EntityId) -> Option<&T> {
        if !self.is_alive(id) {
            return None;
        }
        self.sparse.set::<T>()?.get(id)
    }

    /// Mutably access a sparse component attached to `id`, advancing change ticks.
    pub fn sparse_mut<T: Component>(&mut self, id: EntityId) -> Option<&mut T> {
        if !self.is_alive(id) {
            return None;
        }
        if !self.sparse.set::<T>().is_some_and(|s| s.contains(id)) {
            return None;
        }
        let tick = self.components.changes.advance();
        self.components.changes.write(TypeId::of::<T>());
        self.sparse.set_mut::<T>()?.get_mut_at_tick(id, tick)
    }

    /// Test whether a sparse component or zero-byte tag is present on `id`.
    pub fn has_sparse<T: Component>(&self, id: EntityId) -> bool {
        self.is_alive(id) && self.sparse.set::<T>().is_some_and(|s| s.contains(id))
    }

    /// Direct immutable access to the underlying dense `SparseSet<T>` if any values exist.
    pub fn sparse_set<T: Component>(&self) -> Option<&SparseSet<T>> {
        self.sparse.set::<T>()
    }

    /// Iterate all live entities carrying sparse component `T`.
    pub fn query_sparse<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.sparse.set::<T>().into_iter().flat_map(SparseSet::iter)
    }

    /// Mutably iterate all live entities carrying sparse component `T` (marks all changed).
    pub fn query_sparse_mut<T: Component>(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        let tick = self.components.changes.advance();
        self.components.changes.write(TypeId::of::<T>());
        self.sparse.set_mut::<T>().into_iter().flat_map(move |set| {
            set.mark_all_changed(tick);
            set.iter_mut()
        })
    }

    /// Total number of sparse component attachments across all types.
    pub fn sparse_entry_count(&self) -> usize {
        self.sparse.total_entries()
    }

    /// Ensure an empty `SparseSet<T>` exists (useful before scheduling sparse readers).
    pub fn register_sparse<T: Component>(&mut self) {
        self.sparse.ensure_set::<T>();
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
    }
}
