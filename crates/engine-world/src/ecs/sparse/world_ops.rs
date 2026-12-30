//! World-owned `SparseStorage` container and `World` sparse component / tag APIs.

use super::{PagedSlots, SparseSet, TypeErasedSparse};
use crate::{
    World,
    ecs::{
        Component, HookKind, OnAdd, OnInsert, OnRemove, OnReplace, StoragePolicy, StructuralEvent,
    },
};
use engine_core::EntityId;
use std::{any::TypeId, collections::HashMap};

pub(crate) type SparseTripleMut<'a, A, B, C> = (
    Option<&'a mut SparseSet<A>>,
    Option<&'a mut SparseSet<B>>,
    Option<&'a mut SparseSet<C>>,
);

/// World-owned container of type-erased sparse sets with per-entity attachment counts so
/// despawning entities with zero sparse attachments incurs O(1) cost (a single zero check).
#[derive(Default)]
pub(crate) struct SparseStorage {
    pub(crate) sets: HashMap<TypeId, Box<dyn TypeErasedSparse>>,
    /// Paged number of sparse components currently attached to `entity.index`.
    attached_counts: PagedSlots<u16>,
}

impl SparseStorage {
    pub(crate) fn insert_at_tick<T: Component>(
        &mut self,
        id: EntityId,
        value: T,
        tick: u64,
    ) -> (bool, Option<T>) {
        let (is_new, prev) = self.ensure_set::<T>().insert_at_tick(id, value, tick);
        if is_new {
            let idx = id.index as usize;
            let count = self.attached_counts.get_or(idx, 0);
            self.attached_counts.set(
                idx,
                count
                    .checked_add(1)
                    .expect("sparse attachment count overflow"),
                0,
            );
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
        let idx = id.index as usize;
        let count = self.attached_counts.get_or(idx, 0);
        debug_assert!(count > 0);
        self.attached_counts.set(idx, count.saturating_sub(1), 0);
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
    pub(crate) fn sets_triple_mut<A: Component, B: Component, C: Component>(
        &mut self,
    ) -> SparseTripleMut<'_, A, B, C> {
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

    pub(crate) fn has_attachments(&self, id: EntityId) -> bool {
        self.attached_counts.get_or(id.index as usize, 0) != 0
    }

    /// Collect all sparse component `TypeId`s currently attached to `id` (empty fast-path when count == 0).
    pub(crate) fn attached_types_for(&self, id: EntityId) -> impl Iterator<Item = TypeId> + '_ {
        self.sets
            .iter()
            .filter_map(move |(&ty, set)| set.contains_erased(id).then_some(ty))
            .take(self.attached_counts.get_or(id.index as usize, 0) as usize)
    }

    /// Stream removals into the journal without allocating a vector for each despawn.
    pub(crate) fn clear_entity(&mut self, id: EntityId, mut removed: impl FnMut(TypeId)) {
        let idx = id.index as usize;
        let mut remaining = self.attached_counts.get_or(idx, 0);
        if remaining == 0 {
            return;
        }
        self.attached_counts.set(idx, 0, 0);
        for (&ty, set) in &mut self.sets {
            if set.remove_erased(id) {
                removed(ty);
                remaining -= 1;
                if remaining == 0 {
                    return;
                }
            }
        }
        debug_assert_eq!(remaining, 0);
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
        if !self.meta.is_sparse(TypeId::of::<T>()) {
            self.register_component::<T>()
                .storage(StoragePolicy::Sparse);
        }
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
        self.register_component::<T>()
            .storage(StoragePolicy::Sparse);
        self.sparse.ensure_set::<T>();
    }
}
