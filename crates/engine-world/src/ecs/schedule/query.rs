//! Typed per-page borrow view (`PageView`), declarative `QueryBuilder`, and `Access` descriptors.

use crate::ecs::{
    Component, ComponentTicks, Components,
    archetype::{Column, PageContentionMask, values, values_mut},
    pages,
    sparse::{SparseSet, TypeErasedSparse},
};
use engine_core::EntityId;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum AccessDomain {
    Component,
    Resource,
    Sparse,
}

pub(super) type Resource = dyn Any + Send + Sync;

#[inline]
fn read_slice<'a, T: Component>(reads: &[(TypeId, &'a dyn Column)]) -> &'a [T] {
    let ty = TypeId::of::<T>();
    let col = reads
        .iter()
        .find_map(|&(k, c)| (k == ty).then_some(c))
        .expect("component not declared in QueryBuilder::read");
    values::<T>(col).as_slice()
}

#[inline]
fn write_slice<'b, T: Component>(writes: &'b mut [(TypeId, &mut dyn Column)]) -> &'b mut [T] {
    let ty = TypeId::of::<T>();
    let col = writes
        .iter_mut()
        .find_map(|(k, c)| (*k == ty).then_some(&mut **c))
        .expect("component not declared in QueryBuilder::write");
    values_mut::<T>(col).as_mut_slice()
}

#[inline]
fn write_index(writes: &[(TypeId, &mut dyn Column)], ty: TypeId) -> usize {
    writes
        .iter()
        .position(|(k, _)| *k == ty)
        .expect("component not declared in QueryBuilder::write")
}

/// Per-page typed borrow view passed into parallel `Schedule` kernels.
#[derive(Default)]
pub struct PageView<'a> {
    pub(super) ids: &'a [EntityId],
    pub(super) active: Option<&'a pages::RowMask>,
    /// Exact row-level intersection of domain `active` + `QueryBuilder::{changed, added}` filters.
    pub(super) filter_mask: Option<pages::RowMask>,
    pub(super) contention: Option<&'a PageContentionMask>,
    pub(super) fragments: Option<&'a HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
    pub(super) last_run_tick: u64,
    pub(super) ticks: Vec<(TypeId, &'a [ComponentTicks])>,
    pub(super) reads: Vec<(TypeId, &'a dyn Column)>,
    pub(super) writes: Vec<(TypeId, &'a mut dyn Column)>,
    pub(super) res_reads: Vec<(TypeId, &'a Resource)>,
    pub(super) res_writes: Vec<(TypeId, &'a mut Resource)>,
    pub(super) sparse_reads: Vec<(TypeId, &'a dyn TypeErasedSparse)>,
}

impl<'a> PageView<'a> {
    #[inline]
    pub fn ids(&self) -> &'a [EntityId] {
        self.ids
    }

    /// World change tick captured on this system's previous execution (`0` on first run).
    #[inline]
    pub fn last_run_tick(&self) -> u64 {
        self.last_run_tick
    }

    /// Per-row `ComponentTicks` slice for `T` (available for any read/changed/added component).
    pub fn component_ticks<T: Component>(&self) -> Option<&'a [ComponentTicks]> {
        let ty = TypeId::of::<T>();
        self.ticks.iter().find_map(|&(k, t)| (k == ty).then_some(t))
    }

    /// Iterate exact row indices matching this system's domain `active` mask AND every
    /// `QueryBuilder::changed` / `QueryBuilder::added` filter declared on the query.
    pub fn matching_indices(&self) -> impl Iterator<Item = usize> + '_ {
        let len = self.ids.len();
        let (mask, all) = match (&self.filter_mask, self.active) {
            (Some(m), _) => (*m, false),
            (None, Some(a)) if !a.full(len) => (*a, false),
            _ => (pages::RowMask::all(), true),
        };
        let mut word_idx = 0usize;
        let words = len.div_ceil(64);
        let mut bits = if words > 0 {
            if all { u64::MAX } else { mask.word(0) }
        } else {
            0
        };
        std::iter::from_fn(move || {
            loop {
                if bits != 0 {
                    let row = 64 * word_idx + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if row < len {
                        return Some(row);
                    }
                    bits = 0;
                }
                word_idx += 1;
                if word_idx >= words {
                    return None;
                }
                bits = if all { u64::MAX } else { mask.word(word_idx) };
            }
        })
    }

    /// Iterate row indices on this page where `T` changed since `last_run_tick()`.
    pub fn changed_indices<T: Component>(&self) -> impl Iterator<Item = usize> + 'a {
        let since = self.last_run_tick;
        let ticks = self.component_ticks::<T>().unwrap_or(&[]);
        (0..ticks.len()).filter(move |&i| ticks[i].changed > since)
    }

    /// Iterate row indices on this page where `T` was added since `last_run_tick()`.
    pub fn added_indices<T: Component>(&self) -> impl Iterator<Item = usize> + 'a {
        let since = self.last_run_tick;
        let ticks = self.component_ticks::<T>().unwrap_or(&[]);
        (0..ticks.len()).filter(move |&i| ticks[i].added > since)
    }

    /// Snapshot of the page's live contention bitmask summary (non-zero whenever any worker is active).
    #[inline]
    pub fn contention_mask(&self) -> u64 {
        self.contention.map_or(0, PageContentionMask::summary_u64)
    }

    /// Full 256-bit non-aliasing contention bitset snapshot for slots `0..256`.
    #[inline]
    pub fn contention_words(&self) -> [u64; 4] {
        self.contention.map_or([0; 4], PageContentionMask::words)
    }

    /// Exact number of concurrent systems currently accessing this archetype page.
    #[inline]
    pub fn active_system_count(&self) -> u32 {
        self.contention.map_or(0, PageContentionMask::active_count)
    }

    /// Read a per-page `ChunkFragment` attached to this archetype page.
    pub fn page_fragment<F: Component>(&self) -> Option<&'a F> {
        self.fragments?.get(&TypeId::of::<F>())?.downcast_ref::<F>()
    }

    #[inline]
    pub fn read<T: Component>(&self) -> &[T] {
        read_slice(&self.reads)
    }

    #[inline]
    pub fn write<T: Component>(&mut self) -> &mut [T] {
        write_slice(&mut self.writes)
    }

    /// Split borrows into `(reads_ref, writes_mut)` cleanly when combining read & write columns.
    pub fn read_and_write<R: Component, W: Component>(&mut self) -> (&[R], &mut [W]) {
        (read_slice(&self.reads), write_slice(&mut self.writes))
    }

    pub fn read2_and_write<R1: Component, R2: Component, W: Component>(
        &mut self,
    ) -> (&[R1], &[R2], &mut [W]) {
        (
            read_slice(&self.reads),
            read_slice(&self.reads),
            write_slice(&mut self.writes),
        )
    }

    pub fn read_and_write2<R: Component, W1: Component, W2: Component>(
        &mut self,
    ) -> (&[R], &mut [W1], &mut [W2]) {
        let t1 = TypeId::of::<W1>();
        let t2 = TypeId::of::<W2>();
        assert_ne!(t1, t2, "read_and_write2 requires distinct write types");
        let i1 = write_index(&self.writes, t1);
        let i2 = write_index(&self.writes, t2);
        let [w1, w2] = self.writes.get_disjoint_mut([i1, i2]).unwrap();
        (
            read_slice(&self.reads),
            values_mut::<W1>(&mut *w1.1).as_mut_slice(),
            values_mut::<W2>(&mut *w2.1).as_mut_slice(),
        )
    }

    #[inline]
    pub fn resource<R: Component>(&self) -> &'a R {
        let ty = TypeId::of::<R>();
        self.res_reads
            .iter()
            .find_map(|&(k, r)| (k == ty).then_some(r))
            .expect("resource not declared in QueryBuilder::resource")
            .downcast_ref::<R>()
            .unwrap()
    }

    #[inline]
    pub fn resource_mut<R: Component>(&mut self) -> &mut R {
        let ty = TypeId::of::<R>();
        self.res_writes
            .iter_mut()
            .find_map(|(k, r)| (*k == ty).then_some(&mut **r))
            .expect("resource not declared in QueryBuilder::resource_mut")
            .downcast_mut::<R>()
            .unwrap()
    }

    #[inline]
    pub fn sparse<S: Component>(&self) -> Option<&'a SparseSet<S>> {
        let ty = TypeId::of::<S>();
        self.sparse_reads
            .iter()
            .find_map(|&(k, s)| (k == ty).then_some(s))?
            .as_any()
            .downcast_ref::<SparseSet<S>>()
    }
}

/// Declarative multi-component / resource / sparse access descriptor for `Schedule::add_page_query`.
#[derive(Clone, Default)]
pub struct QueryBuilder {
    pub(super) access: Access,
    pub(super) names: Vec<(TypeId, &'static str)>,
}

impl QueryBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn record<T: 'static>(&mut self) {
        self.names
            .push((TypeId::of::<T>(), std::any::type_name::<T>()));
    }

    pub fn read<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.reads.contains(&ty) {
            self.access.reads.push(ty);
        }
        self
    }

    pub fn write<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        assert!(
            !self.access.writes.contains(&ty),
            "duplicate write component in QueryBuilder"
        );
        self.access.writes.push(ty);
        self
    }

    /// Filter: matching entities must carry `T` (supports both `Table` and `Sparse` components).
    pub fn with<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.with.contains(&ty) {
            self.access.with.push(ty);
        }
        self
    }

    /// Filter: matching entities must NOT carry `T` (supports both `Table` and `Sparse` components).
    pub fn without<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.without.contains(&ty) {
            self.access.without.push(ty);
        }
        self
    }

    /// Filter: only dispatch pages where component `T` changed since this system's last run.
    pub fn changed<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.reads.contains(&ty) && !self.access.writes.contains(&ty) {
            self.access.reads.push(ty);
        }
        if !self.access.changed.contains(&ty) {
            self.access.changed.push(ty);
        }
        self
    }

    /// Filter: only dispatch pages where component `T` was added since this system's last run.
    pub fn added<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.reads.contains(&ty) && !self.access.writes.contains(&ty) {
            self.access.reads.push(ty);
        }
        if !self.access.added.contains(&ty) {
            self.access.added.push(ty);
        }
        self
    }

    pub fn resource<R: Component>(mut self) -> Self {
        let ty = TypeId::of::<R>();
        self.record::<R>();
        if !self.access.res_reads.contains(&ty) {
            self.access.res_reads.push(ty);
        }
        self
    }

    pub fn resource_mut<R: Component>(mut self) -> Self {
        let ty = TypeId::of::<R>();
        self.record::<R>();
        assert!(
            !self.access.res_writes.contains(&ty),
            "duplicate resource_mut in QueryBuilder"
        );
        self.access.res_writes.push(ty);
        self
    }

    pub fn sparse_read<S: Component>(mut self) -> Self {
        let ty = TypeId::of::<S>();
        self.record::<S>();
        if !self.access.sparse_reads.contains(&ty) {
            self.access.sparse_reads.push(ty);
        }
        self
    }
}

#[derive(Clone, Default)]
pub struct Access {
    pub reads: Vec<TypeId>,
    pub writes: Vec<TypeId>,
    pub with: Vec<TypeId>,
    pub without: Vec<TypeId>,
    pub changed: Vec<TypeId>,
    pub added: Vec<TypeId>,
    pub res_reads: Vec<TypeId>,
    pub res_writes: Vec<TypeId>,
    pub sparse_reads: Vec<TypeId>,
    pub sparse_writes: Vec<TypeId>,
}

impl Access {
    pub(super) fn validate(&self) {
        for &ty in &self.writes {
            assert!(
                !self.reads.contains(&ty),
                "component cannot be both read and written in the same system"
            );
        }
        for &ty in &self.res_writes {
            assert!(
                !self.res_reads.contains(&ty),
                "resource cannot be both read and written in the same system"
            );
        }
        for &ty in &self.sparse_writes {
            assert!(
                !self.sparse_reads.contains(&ty),
                "sparse component cannot be both read and written in the same system"
            );
        }
        let has_columns = !self.reads.is_empty() || !self.writes.is_empty();
        let has_singleton_write = !self.res_writes.is_empty() || !self.sparse_writes.is_empty();
        assert!(
            !(has_columns && has_singleton_write),
            "per-page parallel queries cannot combine column iteration with mutable Resource/SparseSet; use Commands or a dedicated system"
        );
    }

    pub(super) fn accesses(&self) -> impl Iterator<Item = (TypeId, AccessDomain, bool)> + '_ {
        self.reads
            .iter()
            .map(|&ty| (ty, AccessDomain::Component, false))
            .chain(
                self.writes
                    .iter()
                    .map(|&ty| (ty, AccessDomain::Component, true)),
            )
            .chain(
                self.res_reads
                    .iter()
                    .map(|&ty| (ty, AccessDomain::Resource, false)),
            )
            .chain(
                self.res_writes
                    .iter()
                    .map(|&ty| (ty, AccessDomain::Resource, true)),
            )
            .chain(
                self.sparse_reads
                    .iter()
                    .map(|&ty| (ty, AccessDomain::Sparse, false)),
            )
            .chain(
                self.sparse_writes
                    .iter()
                    .map(|&ty| (ty, AccessDomain::Sparse, true)),
            )
    }

    pub(super) fn is_singleton_only(&self) -> bool {
        self.reads.is_empty() && self.writes.is_empty() && self.with.is_empty()
    }

    pub(super) fn tables(
        &self,
        c: &Components,
        meta: &crate::ecs::ComponentRegistry,
    ) -> Arc<[usize]> {
        let mut required =
            Vec::with_capacity(self.reads.len() + self.writes.len() + self.with.len());
        for &ty in self.writes.iter().chain(&self.reads).chain(&self.with) {
            if !meta.is_sparse(ty) && !required.contains(&ty) {
                required.push(ty);
            }
        }
        if required.is_empty() {
            return Arc::default();
        }
        let excluded: Vec<TypeId> = self
            .without
            .iter()
            .copied()
            .filter(|&ty| !meta.is_sparse(ty))
            .collect();
        c.plan_filtered(&required, &excluded)
    }
}

pub(super) fn for_rows(
    ids: &[EntityId],
    active: Option<&pages::RowMask>,
    mut f: impl FnMut(usize, EntityId),
) {
    if let Some(active) = active
        && !active.full(ids.len())
    {
        for i in active.indices(ids.len(), false) {
            f(i, ids[i]);
        }
    } else {
        for (i, &id) in ids.iter().enumerate() {
            f(i, id);
        }
    }
}
