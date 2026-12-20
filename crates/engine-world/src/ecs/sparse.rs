//! Zero-migration sparse component & tag storage keyed by generational `EntityId`.
//!
//! Attaching or detaching transient gameplay states (e.g. `Burning`, `Selected`,
//! `Alerted`, `RagdollBlending`, zero-byte marker tags) via `SparseStorage` never
//! relocates entities between archetype tables or 64 KiB spatial blocks.

use super::Component;
use crate::World;
use engine_core::EntityId;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
};

const EMPTY_SLOT: u32 = u32::MAX;

/// Dense-packed sparse set for a single component type `T`, indexed by `EntityId::index`
/// with generational validation.
pub struct SparseSet<T: Component> {
    sparse: Vec<u32>,
    ids: Vec<EntityId>,
    values: Vec<T>,
}

impl<T: Component> Default for SparseSet<T> {
    fn default() -> Self {
        Self {
            sparse: Vec::new(),
            ids: Vec::new(),
            values: Vec::new(),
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
    fn dense_index(&self, id: EntityId) -> Option<usize> {
        let slot = *self.sparse.get(id.index as usize)?;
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
    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut T> {
        self.dense_index(id).map(|i| &mut self.values[i])
    }

    /// Inserts or replaces a sparse value for `id`. Returns `(inserted_new, previous_value)`.
    pub fn insert(&mut self, id: EntityId, value: T) -> (bool, Option<T>) {
        let idx = id.index as usize;
        if idx >= self.sparse.len() {
            self.sparse.resize(idx + 1, EMPTY_SLOT);
        }
        let slot = self.sparse[idx];
        if slot != EMPTY_SLOT {
            let dense = slot as usize;
            if self.ids[dense] == id {
                let prev = std::mem::replace(&mut self.values[dense], value);
                return (false, Some(prev));
            }
            // Stale generation left behind if an entity was recycled without cleanup.
            self.ids[dense] = id;
            self.values[dense] = value;
            return (true, None);
        }
        let dense = self.ids.len();
        self.sparse[idx] = dense as u32;
        self.ids.push(id);
        self.values.push(value);
        (true, None)
    }

    pub fn remove(&mut self, id: EntityId) -> Option<T> {
        let dense = self.dense_index(id)?;
        let idx = id.index as usize;
        self.sparse[idx] = EMPTY_SLOT;
        self.ids.swap_remove(dense);
        let removed = self.values.swap_remove(dense);
        if let Some(&moved) = self.ids.get(dense) {
            self.sparse[moved.index as usize] = dense as u32;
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
    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.ids.iter().copied().zip(&self.values)
    }

    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        self.ids.iter().copied().zip(&mut self.values)
    }
}

pub(crate) trait TypeErasedSparse: Any + Send + Sync {
    fn remove_erased(&mut self, id: EntityId) -> bool;
    fn len_erased(&self) -> usize;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Component> TypeErasedSparse for SparseSet<T> {
    fn remove_erased(&mut self, id: EntityId) -> bool {
        self.remove(id).is_some()
    }
    fn len_erased(&self) -> usize {
        self.len()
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
    /// Number of sparse components currently attached to `entity.index`.
    attached_counts: Vec<u16>,
}

impl SparseStorage {
    pub(crate) fn insert<T: Component>(&mut self, id: EntityId, value: T) -> Option<T> {
        let set = self
            .sets
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(SparseSet::<T>::default()))
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()
            .unwrap();
        let (is_new, prev) = set.insert(id, value);
        if is_new {
            let idx = id.index as usize;
            if idx >= self.attached_counts.len() {
                self.attached_counts.resize(idx + 1, 0);
            }
            self.attached_counts[idx] = self.attached_counts[idx].saturating_add(1);
        }
        prev
    }

    pub(crate) fn remove<T: Component>(&mut self, id: EntityId) -> Option<T> {
        let set = self
            .sets
            .get_mut(&TypeId::of::<T>())?
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()?;
        let removed = set.remove(id)?;
        if let Some(c) = self.attached_counts.get_mut(id.index as usize) {
            *c = c.saturating_sub(1);
        }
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

    pub(crate) fn ensure_set<T: Component>(&mut self) -> &mut SparseSet<T> {
        self.sets
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(SparseSet::<T>::default()))
            .as_any_mut()
            .downcast_mut::<SparseSet<T>>()
            .unwrap()
    }

    pub(crate) fn ensure_type(&mut self, ty: TypeId, factory: fn() -> Box<dyn TypeErasedSparse>) {
        self.sets.entry(ty).or_insert_with(factory);
    }

    /// Remove all sparse components belonging to `id`. O(1) fast-path when `id` has none.
    pub(crate) fn clear_entity(&mut self, id: EntityId) {
        let idx = id.index as usize;
        let Some(count) = self.attached_counts.get_mut(idx) else {
            return;
        };
        if *count == 0 {
            return;
        }
        let mut remaining = *count;
        *count = 0;
        for set in self.sets.values_mut() {
            if set.remove_erased(id) {
                remaining = remaining.saturating_sub(1);
                if remaining == 0 {
                    break;
                }
            }
        }
    }

    pub(crate) fn total_entries(&self) -> usize {
        self.sets.values().map(|s| s.len_erased()).sum()
    }
}

impl World {
    /// Attach or overwrite a zero-migration sparse component or tag on `id`.
    /// Never moves `id` between archetype tables or 64 KiB arena blocks.
    pub fn insert_sparse<T: Component>(&mut self, id: EntityId, value: T) -> bool {
        if !self.is_alive(id) {
            return false;
        }
        self.sparse.insert(id, value);
        true
    }

    /// Detach a sparse component or tag from `id` without moving its archetype row.
    pub fn remove_sparse<T: Component>(&mut self, id: EntityId) -> Option<T> {
        if !self.is_alive(id) {
            return None;
        }
        self.sparse.remove::<T>(id)
    }

    /// Read a sparse component attached to `id`.
    pub fn sparse<T: Component>(&self, id: EntityId) -> Option<&T> {
        if !self.is_alive(id) {
            return None;
        }
        self.sparse.set::<T>()?.get(id)
    }

    /// Mutably access a sparse component attached to `id`.
    pub fn sparse_mut<T: Component>(&mut self, id: EntityId) -> Option<&mut T> {
        if !self.is_alive(id) {
            return None;
        }
        self.sparse.set_mut::<T>()?.get_mut(id)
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

    /// Mutably iterate all live entities carrying sparse component `T`.
    pub fn query_sparse_mut<T: Component>(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        self.sparse
            .set_mut::<T>()
            .into_iter()
            .flat_map(SparseSet::iter_mut)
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
