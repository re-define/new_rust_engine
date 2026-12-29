//! Change-tracked ECS Resources (`ResourceTicks`, `ResMut<'a, R>`, `is_resource_changed`).
//!
//! Every `insert_resource`, `resource_mut`, `ResMut::deref_mut`, `remove_resource`, or
//! `Schedule` mutable resource access stamps the world's monotonic `change_tick`, eliminating
//! manual cache-invalidation flags on configuration setters.

use super::{Component, ComponentTicks, StructuralEvent};
use crate::World;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    ops::{Deref, DerefMut},
};

pub(crate) struct ResourceSlot {
    pub(crate) value: Box<dyn Any + Send + Sync>,
    pub(crate) ticks: ComponentTicks,
}

/// Resource storage with per-resource `added` / `changed` / `removed` change ticks.
#[derive(Default)]
pub(crate) struct Resources {
    slots: HashMap<TypeId, ResourceSlot>,
    removed_at: HashMap<TypeId, u64>,
}

impl Resources {
    pub(crate) fn resource<R: Component>(&self) -> Option<&R> {
        self.get(&TypeId::of::<R>())?.value.downcast_ref()
    }

    #[inline]
    pub(crate) fn contains_key(&self, ty: &TypeId) -> bool {
        self.slots.contains_key(ty)
    }

    #[inline]
    pub(crate) fn get(&self, ty: &TypeId) -> Option<&ResourceSlot> {
        self.slots.get(ty)
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, ty: &TypeId) -> Option<&mut ResourceSlot> {
        self.slots.get_mut(ty)
    }

    #[inline]
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (&TypeId, &mut ResourceSlot)> {
        self.slots.iter_mut()
    }

    pub(crate) fn insert<R: Component>(&mut self, value: R, tick: u64) -> (Option<R>, bool) {
        let ty = TypeId::of::<R>();
        if let Some(slot) = self.slots.get_mut(&ty) {
            let prev = std::mem::replace(&mut slot.value, Box::new(value));
            slot.ticks.changed = tick;
            (Some(*prev.downcast::<R>().unwrap()), false)
        } else {
            self.slots.insert(
                ty,
                ResourceSlot {
                    value: Box::new(value),
                    ticks: ComponentTicks {
                        added: tick,
                        changed: tick,
                    },
                },
            );
            (None, true)
        }
    }

    pub(crate) fn remove<R: Component>(&mut self, tick: u64) -> Option<R> {
        let ty = TypeId::of::<R>();
        let slot = self.slots.remove(&ty)?;
        self.removed_at.insert(ty, tick);
        Some(*slot.value.downcast::<R>().unwrap())
    }

    #[inline]
    pub(crate) fn removed_tick(&self, ty: TypeId) -> Option<u64> {
        self.removed_at.get(&ty).copied()
    }
}

/// Smart mutable resource handle that only advances `changed` tick when actually mutated via `DerefMut`.
pub struct ResMut<'a, R: Component> {
    value: &'a mut R,
    ticks: &'a mut ComponentTicks,
    change_tick: &'a mut u64,
    mutated: bool,
}

impl<R: Component> ResMut<'_, R> {
    /// True if `DerefMut` was called on this handle.
    #[inline]
    pub fn is_changed(&self) -> bool {
        self.mutated
    }

    /// Current change ticks of this resource.
    #[inline]
    pub fn ticks(&self) -> ComponentTicks {
        *self.ticks
    }

    /// Force-mark the resource changed even without writing through `DerefMut`.
    #[inline]
    pub fn set_changed(&mut self) {
        if !self.mutated {
            *self.change_tick += 1;
            self.ticks.changed = *self.change_tick;
            self.mutated = true;
        }
    }
}

impl<R: Component> Deref for ResMut<'_, R> {
    type Target = R;
    #[inline]
    fn deref(&self) -> &Self::Target {
        self.value
    }
}

impl<R: Component> DerefMut for ResMut<'_, R> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.set_changed();
        self.value
    }
}

impl World {
    /// Insert or replace singleton resource `R`, stamping its `added` / `changed` tick
    /// and emitting `StructuralEvent::ResourceChanged`.
    pub fn insert_resource<R: Component>(&mut self, value: R) -> Option<R> {
        let tick = self.components.changes.advance();
        let (prev, _) = self.resources.insert(value, tick);
        self.emit_structural(StructuralEvent::ResourceChanged {
            resource: TypeId::of::<R>(),
            tick,
        });
        prev
    }

    /// Remove singleton resource `R`, recording its removal tick and emitting `ResourceRemoved`.
    pub fn remove_resource<R: Component>(&mut self) -> Option<R> {
        let tick = self.components.changes.advance();
        let removed = self.resources.remove::<R>(tick)?;
        self.emit_structural(StructuralEvent::ResourceRemoved {
            resource: TypeId::of::<R>(),
            tick,
        });
        Some(removed)
    }

    /// Read singleton resource `R` without marking it changed.
    #[inline]
    pub fn resource<R: Component>(&self) -> Option<&R> {
        self.resources.resource()
    }

    /// Borrow singleton resource `R` mutably, conservatively advancing its `changed` tick.
    pub fn resource_mut<R: Component>(&mut self) -> Option<&mut R> {
        let ty = TypeId::of::<R>();
        if !self.resources.contains_key(&ty) {
            return None;
        }
        let tick = self.components.changes.advance();
        self.emit_structural(StructuralEvent::ResourceChanged { resource: ty, tick });
        let slot = self.resources.get_mut(&ty)?;
        slot.ticks.changed = tick;
        slot.value.downcast_mut()
    }

    /// Borrow singleton resource `R` through a lazy `ResMut<'_, R>` guard that ONLY advances
    /// `changed` tick when `DerefMut` is invoked (avoiding false invalidation on conditional setters).
    pub fn resource_mut_tracked<R: Component>(&mut self) -> Option<ResMut<'_, R>> {
        let slot = self.resources.get_mut(&TypeId::of::<R>())?;
        let value = slot.value.downcast_mut::<R>()?;
        Some(ResMut {
            value,
            ticks: &mut slot.ticks,
            change_tick: &mut self.components.changes.tick,
            mutated: false,
        })
    }

    /// Read the `(added, changed)` ticks of resource `R`, if present.
    #[inline]
    pub fn resource_ticks<R: Component>(&self) -> Option<ComponentTicks> {
        self.resources.get(&TypeId::of::<R>()).map(|s| s.ticks)
    }

    /// True if resource `R` was newly added strictly after `since`.
    #[inline]
    pub fn is_resource_added<R: Component>(&self, since: u64) -> bool {
        self.resource_ticks::<R>().is_some_and(|t| t.added > since)
    }

    /// True if resource `R` was added or mutated strictly after `since`.
    #[inline]
    pub fn is_resource_changed<R: Component>(&self, since: u64) -> bool {
        self.resource_ticks::<R>()
            .is_some_and(|t| t.changed > since)
    }

    /// True if resource `R` was removed strictly after `since`.
    #[inline]
    pub fn is_resource_removed<R: Component>(&self, since: u64) -> bool {
        self.resources
            .removed_tick(TypeId::of::<R>())
            .is_some_and(|t| t > since)
    }

    /// True if resource `R` changed OR was removed strictly after `since`.
    #[inline]
    pub fn resource_changed_or_removed<R: Component>(&self, since: u64) -> bool {
        self.is_resource_changed::<R>(since) || self.is_resource_removed::<R>(since)
    }
}
