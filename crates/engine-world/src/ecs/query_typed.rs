//! Typed ECS queries with `Changed<T>`, `Added<T>`, `With<T>`, `Without<T>`,
//! and unified `ComponentDelta<T>` helpers eliminating manual `query_changed` + `removed_since` boilerplate.

use super::{Component, ComponentTicks, archetype::Table, sparse::SparseSet};
use crate::World;
use engine_core::EntityId;
use std::{any::TypeId, marker::PhantomData};

/// Filter: matches entities where component `T` was newly added after `since`.
pub struct Added<T: Component>(PhantomData<fn() -> T>);
/// Filter: matches entities where component `T` was added or mutated after `since`.
pub struct Changed<T: Component>(PhantomData<fn() -> T>);
/// Filter: matches entities carrying component `T`.
pub struct With<T: Component>(PhantomData<fn() -> T>);
/// Filter: matches entities NOT carrying component `T`.
pub struct Without<T: Component>(PhantomData<fn() -> T>);

/// Opaque archetype page reference used internally by `WorldFilter` and `WorldFetch`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct QueryPage<'a>(pub(super) &'a Table);

/// Sealed/composable filter evaluated over table archetypes, pages, and rows (or sparse sets).
pub trait WorldFilter {
    /// Register archetype-level required and excluded `TypeId`s.
    fn collect_types(required: &mut Vec<TypeId>, excluded: &mut Vec<TypeId>);

    /// Fast archetype-level rejection before scanning pages.
    #[inline]
    fn matches_archetype(_world: &World, _table_idx: usize, _since: u64) -> bool {
        true
    }

    /// Fast page-level rejection before scanning rows.
    #[inline]
    fn matches_page(_page: QueryPage<'_>, _since: u64) -> bool {
        true
    }

    /// Exact row-level predicate inside a matching table page.
    fn matches_row(
        world: &World,
        page: QueryPage<'_>,
        row: usize,
        id: EntityId,
        since: u64,
    ) -> bool;

    /// Row-level predicate when evaluating a single `SparseSet<T>` directly.
    #[inline]
    fn matches_sparse_entity(
        _world: &World,
        _entity: EntityId,
        _ticks: ComponentTicks,
        _since: u64,
    ) -> bool {
        true
    }
}

impl WorldFilter for () {
    fn collect_types(_required: &mut Vec<TypeId>, _excluded: &mut Vec<TypeId>) {}
    #[inline]
    fn matches_row(
        _world: &World,
        _page: QueryPage<'_>,
        _row: usize,
        _id: EntityId,
        _since: u64,
    ) -> bool {
        true
    }
}

impl<T: Component> WorldFilter for With<T> {
    fn collect_types(required: &mut Vec<TypeId>, _excluded: &mut Vec<TypeId>) {
        let ty = TypeId::of::<T>();
        if !required.contains(&ty) {
            required.push(ty);
        }
    }
    #[inline]
    fn matches_row(
        _world: &World,
        _page: QueryPage<'_>,
        _row: usize,
        _id: EntityId,
        _since: u64,
    ) -> bool {
        true
    }
    #[inline]
    fn matches_sparse_entity(
        world: &World,
        entity: EntityId,
        _ticks: ComponentTicks,
        _since: u64,
    ) -> bool {
        world.has_component::<T>(entity)
    }
}

impl<T: Component> WorldFilter for Without<T> {
    fn collect_types(_required: &mut Vec<TypeId>, excluded: &mut Vec<TypeId>) {
        let ty = TypeId::of::<T>();
        if !excluded.contains(&ty) {
            excluded.push(ty);
        }
    }
    #[inline]
    fn matches_row(
        world: &World,
        _page: QueryPage<'_>,
        _row: usize,
        id: EntityId,
        _since: u64,
    ) -> bool {
        if world.meta.is_sparse(TypeId::of::<T>()) {
            !world.has_component::<T>(id)
        } else {
            true
        }
    }
    #[inline]
    fn matches_sparse_entity(
        world: &World,
        entity: EntityId,
        _ticks: ComponentTicks,
        _since: u64,
    ) -> bool {
        !world.has_component::<T>(entity)
    }
}

impl<T: Component> WorldFilter for Changed<T> {
    fn collect_types(required: &mut Vec<TypeId>, _excluded: &mut Vec<TypeId>) {
        let ty = TypeId::of::<T>();
        if !required.contains(&ty) {
            required.push(ty);
        }
    }
    #[inline]
    fn matches_archetype(world: &World, table_idx: usize, since: u64) -> bool {
        let key = TypeId::of::<T>();
        world.components.changes.was_written_after(key, since)
            || world.components.tables[table_idx].entered > since
    }
    #[inline]
    fn matches_page(page: QueryPage<'_>, since: u64) -> bool {
        page.0
            .cols
            .get(TypeId::of::<T>())
            .is_some_and(|col| col.last > since)
    }
    #[inline]
    fn matches_row(
        _world: &World,
        page: QueryPage<'_>,
        row: usize,
        _id: EntityId,
        since: u64,
    ) -> bool {
        page.0
            .cols
            .get(TypeId::of::<T>())
            .is_some_and(|col| col.ticks[row].changed > since)
    }
    #[inline]
    fn matches_sparse_entity(
        world: &World,
        entity: EntityId,
        _ticks: ComponentTicks,
        since: u64,
    ) -> bool {
        world
            .component_ticks::<T>(entity)
            .is_some_and(|t| t.changed > since)
    }
}

impl<T: Component> WorldFilter for Added<T> {
    fn collect_types(required: &mut Vec<TypeId>, _excluded: &mut Vec<TypeId>) {
        let ty = TypeId::of::<T>();
        if !required.contains(&ty) {
            required.push(ty);
        }
    }
    #[inline]
    fn matches_archetype(world: &World, table_idx: usize, since: u64) -> bool {
        world.components.tables[table_idx].entered > since
    }
    #[inline]
    fn matches_page(page: QueryPage<'_>, since: u64) -> bool {
        page.0
            .cols
            .get(TypeId::of::<T>())
            .is_some_and(|col| col.last_added > since)
    }
    #[inline]
    fn matches_row(
        _world: &World,
        page: QueryPage<'_>,
        row: usize,
        _id: EntityId,
        since: u64,
    ) -> bool {
        page.0
            .cols
            .get(TypeId::of::<T>())
            .is_some_and(|col| col.ticks[row].added > since)
    }
    #[inline]
    fn matches_sparse_entity(
        world: &World,
        entity: EntityId,
        _ticks: ComponentTicks,
        since: u64,
    ) -> bool {
        world
            .component_ticks::<T>(entity)
            .is_some_and(|t| t.added > since)
    }
}

impl<A: WorldFilter, B: WorldFilter> WorldFilter for (A, B) {
    fn collect_types(required: &mut Vec<TypeId>, excluded: &mut Vec<TypeId>) {
        A::collect_types(required, excluded);
        B::collect_types(required, excluded);
    }
    #[inline]
    fn matches_archetype(world: &World, table_idx: usize, since: u64) -> bool {
        A::matches_archetype(world, table_idx, since)
            && B::matches_archetype(world, table_idx, since)
    }
    #[inline]
    fn matches_page(page: QueryPage<'_>, since: u64) -> bool {
        A::matches_page(page, since) && B::matches_page(page, since)
    }
    #[inline]
    fn matches_row(
        world: &World,
        page: QueryPage<'_>,
        row: usize,
        id: EntityId,
        since: u64,
    ) -> bool {
        A::matches_row(world, page, row, id, since) && B::matches_row(world, page, row, id, since)
    }
    #[inline]
    fn matches_sparse_entity(
        world: &World,
        entity: EntityId,
        ticks: ComponentTicks,
        since: u64,
    ) -> bool {
        A::matches_sparse_entity(world, entity, ticks, since)
            && B::matches_sparse_entity(world, entity, ticks, since)
    }
}

impl<A: WorldFilter, B: WorldFilter, C: WorldFilter> WorldFilter for (A, B, C) {
    fn collect_types(required: &mut Vec<TypeId>, excluded: &mut Vec<TypeId>) {
        A::collect_types(required, excluded);
        B::collect_types(required, excluded);
        C::collect_types(required, excluded);
    }
    #[inline]
    fn matches_archetype(world: &World, table_idx: usize, since: u64) -> bool {
        A::matches_archetype(world, table_idx, since)
            && B::matches_archetype(world, table_idx, since)
            && C::matches_archetype(world, table_idx, since)
    }
    #[inline]
    fn matches_page(page: QueryPage<'_>, since: u64) -> bool {
        A::matches_page(page, since) && B::matches_page(page, since) && C::matches_page(page, since)
    }
    #[inline]
    fn matches_row(
        world: &World,
        page: QueryPage<'_>,
        row: usize,
        id: EntityId,
        since: u64,
    ) -> bool {
        A::matches_row(world, page, row, id, since)
            && B::matches_row(world, page, row, id, since)
            && C::matches_row(world, page, row, id, since)
    }
    #[inline]
    fn matches_sparse_entity(
        world: &World,
        entity: EntityId,
        ticks: ComponentTicks,
        since: u64,
    ) -> bool {
        A::matches_sparse_entity(world, entity, ticks, since)
            && B::matches_sparse_entity(world, entity, ticks, since)
            && C::matches_sparse_entity(world, entity, ticks, since)
    }
}

/// Typed fetch descriptor for `World::query_filtered`.
pub trait WorldFetch<'a> {
    type Item;
    fn collect_required(required: &mut Vec<TypeId>);
    fn fetch_row(
        world: &'a World,
        page: QueryPage<'a>,
        row: usize,
        id: EntityId,
    ) -> Option<Self::Item>;
    fn fetch_entity(world: &'a World, id: EntityId) -> Option<Self::Item>;
}

impl<'a, T: Component> WorldFetch<'a> for &'a T {
    type Item = &'a T;
    fn collect_required(required: &mut Vec<TypeId>) {
        let ty = TypeId::of::<T>();
        if !required.contains(&ty) {
            required.push(ty);
        }
    }
    #[inline]
    fn fetch_row(
        _world: &'a World,
        page: QueryPage<'a>,
        row: usize,
        _id: EntityId,
    ) -> Option<&'a T> {
        page.0.get::<T>()?.get(row)
    }
    #[inline]
    fn fetch_entity(world: &'a World, id: EntityId) -> Option<&'a T> {
        world.component::<T>(id)
    }
}

impl<'a, T: Component> WorldFetch<'a> for Option<&'a T> {
    type Item = Option<&'a T>;
    fn collect_required(_required: &mut Vec<TypeId>) {}
    #[inline]
    fn fetch_row(
        world: &'a World,
        page: QueryPage<'a>,
        row: usize,
        id: EntityId,
    ) -> Option<Option<&'a T>> {
        if let Some(col) = page.0.get::<T>() {
            Some(col.get(row))
        } else {
            Some(world.component::<T>(id))
        }
    }
    #[inline]
    fn fetch_entity(world: &'a World, id: EntityId) -> Option<Option<&'a T>> {
        Some(world.component::<T>(id))
    }
}

impl<'a> WorldFetch<'a> for EntityId {
    type Item = EntityId;
    fn collect_required(_required: &mut Vec<TypeId>) {}
    #[inline]
    fn fetch_row(
        _world: &'a World,
        _page: QueryPage<'a>,
        _row: usize,
        id: EntityId,
    ) -> Option<EntityId> {
        Some(id)
    }
    #[inline]
    fn fetch_entity(_world: &'a World, id: EntityId) -> Option<EntityId> {
        Some(id)
    }
}

impl<'a, A: WorldFetch<'a>, B: WorldFetch<'a>> WorldFetch<'a> for (A, B) {
    type Item = (A::Item, B::Item);
    fn collect_required(required: &mut Vec<TypeId>) {
        A::collect_required(required);
        B::collect_required(required);
    }
    #[inline]
    fn fetch_row(
        world: &'a World,
        page: QueryPage<'a>,
        row: usize,
        id: EntityId,
    ) -> Option<Self::Item> {
        Some((
            A::fetch_row(world, page, row, id)?,
            B::fetch_row(world, page, row, id)?,
        ))
    }
    #[inline]
    fn fetch_entity(world: &'a World, id: EntityId) -> Option<Self::Item> {
        Some((A::fetch_entity(world, id)?, B::fetch_entity(world, id)?))
    }
}

impl<'a, A: WorldFetch<'a>, B: WorldFetch<'a>, C: WorldFetch<'a>> WorldFetch<'a> for (A, B, C) {
    type Item = (A::Item, B::Item, C::Item);
    fn collect_required(required: &mut Vec<TypeId>) {
        A::collect_required(required);
        B::collect_required(required);
        C::collect_required(required);
    }
    #[inline]
    fn fetch_row(
        world: &'a World,
        page: QueryPage<'a>,
        row: usize,
        id: EntityId,
    ) -> Option<Self::Item> {
        Some((
            A::fetch_row(world, page, row, id)?,
            B::fetch_row(world, page, row, id)?,
            C::fetch_row(world, page, row, id)?,
        ))
    }
    #[inline]
    fn fetch_entity(world: &'a World, id: EntityId) -> Option<Self::Item> {
        Some((
            A::fetch_entity(world, id)?,
            B::fetch_entity(world, id)?,
            C::fetch_entity(world, id)?,
        ))
    }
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
