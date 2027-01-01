//! Change-cursor views (`RemovedEvents`, `ComponentDelta`) and `World` typed filtered queries.

use super::{QueryPage, WorldFetch, WorldFilter};
use crate::{
    World,
    ecs::{Component, ComponentTicks, SparseSet},
};
use engine_core::EntityId;
use std::{any::TypeId, marker::PhantomData};

/// Per-consumer checkpoint. Keep the old cursor if processing a window fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeltaCursor {
    source: u64,
    tick: u64,
}

/// A single immutable cut across all watched journals and message channels.
/// A gap in any input switches the entire projection to a full live scan.
#[must_use]
pub struct DeltaWindow<'w> {
    world: &'w World,
    since: u64,
    rebuild: bool,
}

impl DeltaCursor {
    pub fn source(self) -> Option<u64> {
        (self.source != 0).then_some(self.source)
    }

    pub fn poll(self, world: &World) -> DeltaWindow<'_> {
        DeltaWindow {
            world,
            since: self.tick,
            rebuild: self.source != world.world_id() || self.tick > world.change_tick(),
        }
    }
}

impl<'w> DeltaWindow<'w> {
    pub fn watch<T: Component>(mut self) -> Self {
        self.rebuild = self.rebuild || self.world.removed_since::<T>(self.since).is_none();
        self
    }

    pub fn messages<M: Component>(mut self, cursor: &crate::MessageCursor<M>) -> Self {
        self.rebuild |= self.world.messages_missed(cursor);
        self
    }

    pub fn rebuild(&self) -> bool {
        self.rebuild
    }

    pub fn since(&self) -> u64 {
        if self.rebuild { 0 } else { self.since }
    }

    pub fn delta<T: Component>(&self) -> ComponentDelta<'w, T> {
        self.world.delta(self.since())
    }

    /// Install this value only after all derived data has been updated.
    #[must_use]
    pub fn commit(self) -> DeltaCursor {
        DeltaCursor {
            source: self.world.world_id(),
            tick: self.world.change_tick(),
        }
    }
}

#[test]
fn delta_window_retries_gaps_and_distinguishes_equal_ticks_in_two_worlds() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 1)?;
    let mut other = World::new(Default::default(), 1)?;
    let mut messages = crate::MessageCursor::<u32>::new();
    world.send_message(1u32);
    let first = DeltaCursor::default().poll(&world).messages(&messages);
    assert!(first.rebuild());
    assert_eq!(world.read_messages(&mut messages).count(), 1);
    let cursor = first.commit();
    // Rebind before the new world has this channel. Its first unread message
    // can expire even though the old world's cursor already reached sequence 1.
    let rebound = cursor.poll(&other).messages(&messages);
    assert!(rebound.rebuild());
    assert_eq!(other.read_messages(&mut messages).count(), 0);
    let rebound = rebound.commit();
    other.send_message(2u32);
    assert!(!rebound.poll(&other).messages(&messages).rebuild());
    for _ in 0..3 {
        other.advance_message_epoch();
    }
    assert!(rebound.poll(&other).messages(&messages).rebuild());
    assert_eq!(other.read_messages(&mut messages).count(), 0);
    assert!(!rebound.poll(&other).messages(&messages).rebuild());

    assert!(!cursor.poll(&world).rebuild());
    let changes = &mut world.components.changes;
    let tick = changes.advance();
    let rows: Vec<_> = (0..5000).map(|i| EntityId::new(i, 1)).collect();
    changes.remove_batch(TypeId::of::<u32>(), &rows, tick);
    assert!(!cursor.poll(&world).watch::<u64>().rebuild());
    for _ in 0..2 {
        assert!(cursor.poll(&world).watch::<u64>().watch::<u32>().rebuild());
    }
    let next = cursor.poll(&world).watch::<u32>().commit();
    assert!(!next.poll(&world).watch::<u32>().rebuild());
    Ok(())
}

/// Typed result of querying `Removed<T>` since a tick cursor.
pub enum RemovedEvents<'a> {
    /// Exact sequence of entities whose `T` was removed after `since`.
    Exact(Vec<EntityId>, PhantomData<&'a ()>),
    /// Removal ring buffer overflowed before `since`; consumer must rebuild from live state.
    Overflowed,
}

impl RemovedEvents<'_> {
    #[inline]
    pub fn is_overflowed(&self) -> bool {
        matches!(self, Self::Overflowed)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Exact(v, _) => v.is_empty(),
            Self::Overflowed => false,
        }
    }

    #[inline]
    pub fn any(&self, pred: impl Fn(EntityId) -> bool) -> bool {
        match self {
            Self::Exact(v, _) => v.iter().copied().any(pred),
            Self::Overflowed => true,
        }
    }

    #[inline]
    pub fn iter(&self) -> Option<std::iter::Copied<std::slice::Iter<'_, EntityId>>> {
        match self {
            Self::Exact(v, _) => Some(v.iter().copied()),
            Self::Overflowed => None,
        }
    }
}

/// Unified typed view of both `Changed<T>` and `Removed<T>` since a tick cursor.
/// Replaces boilerplate combinations of `query_changed::<T>` + `removed_since::<T>` + `has_removed_since::<T>`.
pub struct ComponentDelta<'a, T: Component> {
    world: &'a World,
    since: u64,
    _marker: PhantomData<fn() -> T>,
}

impl<'a, T: Component> ComponentDelta<'a, T> {
    /// True if the removal journal overflowed since `since` (consumer should perform a full rebuild).
    #[inline]
    pub fn is_overflowed(&self) -> bool {
        self.since != 0 && self.world.removed_since::<T>(self.since).is_none()
    }

    /// True if any `T` was added, modified, removed, or the removal journal overflowed after `since`.
    pub fn has_any(&self) -> bool {
        self.world.has_removed_since::<T>(self.since) || self.world.any_changed::<T>(self.since)
    }

    /// True if any removed or changed `T` matches `pred` (returns `true` conservatively on overflow).
    pub fn has_any_matching(&self, pred: impl Fn(EntityId) -> bool) -> bool {
        self.world
            .removed_since::<T>(self.since)
            .is_none_or(|mut r| r.any(&pred))
            || self
                .world
                .query_changed::<T>(self.since)
                .any(|(id, _)| pred(id))
    }

    /// True if any `T` was newly added after `since`.
    #[inline]
    pub fn has_added(&self) -> bool {
        self.world.any_added::<T>(self.since)
    }

    /// True if any `T` was removed after `since` (or the removal journal overflowed).
    #[inline]
    pub fn has_removed(&self) -> bool {
        self.world.has_removed_since::<T>(self.since)
    }

    /// True if any `T` was newly added or removed after `since` (membership changed).
    #[inline]
    pub fn has_added_or_removed(&self) -> bool {
        self.has_removed() || self.has_added()
    }

    /// Iterate all entities whose `T` changed after `since`.
    pub fn changed(&self) -> impl Iterator<Item = (EntityId, &'a T)> {
        self.world.query_changed::<T>(self.since)
    }

    /// Iterate all entities whose `T` was added after `since`.
    pub fn added(&self) -> impl Iterator<Item = (EntityId, &'a T)> {
        self.world.query_added::<T>(self.since)
    }

    /// Exact removed entities since `since`, or `None` on overflow.
    pub fn removed(&self) -> Option<impl Iterator<Item = EntityId> + 'a> {
        self.world.removed_since::<T>(self.since)
    }

    /// Visit every removed entity (`None`) and every changed entity (`Some(&T)`).
    /// When `since == 0`, performs an initial full scan without consulting past removals.
    /// Returns `false` without visiting if the removal journal overflowed (signaling full rebuild).
    pub fn apply(&self, mut f: impl FnMut(EntityId, Option<&'a T>)) -> bool {
        if self.since != 0 {
            let Some(removed) = self.world.removed_since::<T>(self.since) else {
                return false;
            };
            for id in removed {
                f(id, None);
            }
        }
        for (id, value) in self.world.query_changed::<T>(self.since) {
            f(id, Some(value));
        }
        true
    }
}

impl World {
    /// Typed filtered query supporting `Changed<T>`, `Added<T>`, `With<T>`, `Without<T>`,
    /// tuple combinations, and seamless `Table` / `Sparse` storage dispatch.
    pub fn query_filtered<'a, Q: WorldFetch<'a>, F: WorldFilter>(
        &'a self,
        since: u64,
    ) -> Vec<(EntityId, Q::Item)> {
        let mut required = Vec::new();
        let mut excluded = Vec::new();
        Q::collect_required(&mut required);
        F::collect_types(&mut required, &mut excluded);

        // No required columns: empty archetypes and sparse-only entities have
        // no table row. Spatial blocks contain exactly the published live IDs.
        let mut out = Vec::new();
        if required.is_empty() {
            self.for_each_block(|bid, _, _, _| {
                for &id in crate::block_soa::ids(self.arena().block_bytes(bid)) {
                    let ticks = ComponentTicks {
                        added: 0,
                        changed: 0,
                    };
                    if F::matches_sparse_entity(self, id, ticks, since)
                        && let Some(item) = Q::fetch_entity(self, id)
                    {
                        out.push((id, item));
                    }
                }
            });
            return out;
        }

        // If any required type lives in SparseStorage, iterate the smallest sparse set and
        // validate remaining components & filters directly per entity.
        if let Some(set) = required
            .iter()
            .filter(|&&ty| self.meta.is_sparse(ty))
            .map(|ty| self.sparse.sets.get(ty))
            .min_by_key(|set| set.map_or(0, |s| s.len_erased()))
        {
            let Some(set) = set else {
                return out;
            };
            let (ids, ticks) = set.ids_and_ticks_erased();
            for (&id, &ticks) in ids.iter().zip(ticks) {
                if F::matches_sparse_entity(self, id, ticks, since)
                    && let Some(item) = Q::fetch_entity(self, id)
                {
                    out.push((id, item));
                }
            }
            return out;
        }

        // Pure Table fast path: filter at archetype -> page -> row granularity.
        let plan = self.components.plan_filtered(&required, &excluded);
        for &arch_idx in plan.iter() {
            if !F::matches_archetype(self, arch_idx, since) {
                continue;
            }
            for page in self.components.tables[arch_idx].live_pages() {
                let qpage = QueryPage(page);
                if !F::matches_page(qpage, since) {
                    continue;
                }
                for (row, &id) in page.ids.iter().enumerate() {
                    if F::matches_row(self, qpage, row, id, since)
                        && let Some(item) = Q::fetch_row(self, qpage, row, id)
                    {
                        out.push((id, item));
                    }
                }
            }
        }
        out
    }

    /// Typed `Removed<T>` reader since `since`.
    pub fn removed<T: Component>(&self, since: u64) -> RemovedEvents<'_> {
        match self.removed_since::<T>(since) {
            Some(iter) => RemovedEvents::Exact(iter.collect(), PhantomData),
            None => RemovedEvents::Overflowed,
        }
    }

    /// Unified `ComponentDelta<T>` handle for querying `Changed<T>` + `Removed<T>` + overflow in one type.
    #[inline]
    pub fn delta<T: Component>(&self, since: u64) -> ComponentDelta<'_, T> {
        ComponentDelta {
            world: self,
            since,
            _marker: PhantomData,
        }
    }

    /// True if any entity has component `T` changed after `since` (works for both Table & Sparse).
    #[inline]
    pub fn any_changed<T: Component>(&self, since: u64) -> bool {
        self.query_changed::<T>(since).next().is_some()
    }

    /// True if any entity has component `T` added after `since` (works for both Table & Sparse).
    #[inline]
    pub fn any_added<T: Component>(&self, since: u64) -> bool {
        self.query_added::<T>(since).next().is_some()
    }

    /// Inspect `ComponentTicks` for `(entity, T)` across both `Table` and `Sparse` storage.
    pub fn component_ticks<T: Component>(&self, entity: EntityId) -> Option<ComponentTicks> {
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            return self.sparse.set::<T>()?.ticks_of(entity);
        }
        let loc = self.registry.location(entity)?;
        let col = self.components.page(loc)?.cols.get(ty)?;
        col.ticks.get(loc.table_row as usize).copied()
    }
}

/// Helper used by `SparseStorage` queries when filtering sparse sets by tick.
pub(crate) fn sparse_changed_iter<T: Component>(
    set: &SparseSet<T>,
    since: u64,
    added: bool,
) -> impl Iterator<Item = (EntityId, &T)> {
    let skip = if added {
        set.last_added_tick() <= since
    } else {
        set.last_tick() <= since
    };
    set.iter_with_ticks()
        .take(if skip { 0 } else { set.len() })
        .filter_map(move |(id, val, ticks)| {
            let stamp = if added { ticks.added } else { ticks.changed };
            (stamp > since).then_some((id, val))
        })
}
