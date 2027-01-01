//! Typed access to a single contiguous run of matching entities.
use crate::ecs::{
    Component, ComponentTicks,
    archetype::{Packed, PageContentionMask, values, values_mut},
    resources::ResourceSlot,
    sparse::{SparseSet, TypeErasedSparse},
};
use engine_core::EntityId;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    ops::Range,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum AccessDomain {
    Component,
    Resource,
}

pub(super) type Resource = dyn Any + Send + Sync;

/// Fixed-arity helpers use at most two input columns and two output columns.
/// Filtered pages may yield many short runs, so keep those bindings on the stack.
#[derive(Default)]
pub(super) enum Slots<T> {
    #[default]
    Empty,
    One([T; 1]),
    Pair([T; 2]),
    Many(Vec<T>),
}

impl<T> Slots<T> {
    pub(super) fn collect(mut iter: impl ExactSizeIterator<Item = T>) -> Self {
        match iter.len() {
            0 => Self::Empty,
            1 => Self::One([iter.next().unwrap()]),
            2 => Self::Pair([iter.next().unwrap(), iter.next().unwrap()]),
            _ => Self::Many(iter.collect()),
        }
    }

    fn items(&self) -> &[T] {
        match self {
            Self::Empty => &[],
            Self::One(a) => a,
            Self::Pair(a) => a,
            Self::Many(v) => v,
        }
    }

    fn items_mut(&mut self) -> &mut [T] {
        match self {
            Self::Empty => &mut [],
            Self::One(a) => a,
            Self::Pair(a) => a,
            Self::Many(v) => v,
        }
    }
}

pub(super) enum Read<'a> {
    Table(&'a Packed),
    Sparse(&'a dyn TypeErasedSparse),
}
pub(super) enum Write<'a> {
    Table(&'a mut Packed),
    Sparse(&'a mut dyn TypeErasedSparse),
}

pub(super) struct Slot<T> {
    pub key: TypeId,
    pub rows: Range<usize>,
    pub source: T,
}

impl<'a> Slot<Read<'a>> {
    fn read<T: Component>(&self) -> &'a [T] {
        let all = match self.source {
            Read::Table(c) => values::<T>(&*c.data).as_slice(),
            Read::Sparse(s) => s.as_any().downcast_ref::<SparseSet<T>>().unwrap().values(),
        };
        &all[self.rows.clone()]
    }
}

impl Slot<Write<'_>> {
    fn write<T: Component>(&mut self, tick: u64) -> &mut [T] {
        let all = match &mut self.source {
            Write::Table(c) => {
                c.mark_range_changed(self.rows.clone(), tick);
                values_mut::<T>(&mut *c.data).as_mut_slice()
            }
            Write::Sparse(s) => {
                let set = s.as_any_mut().downcast_mut::<SparseSet<T>>().unwrap();
                set.mark_range_changed(self.rows.clone(), tick);
                set.values_mut()
            }
        };
        &mut all[self.rows.clone()]
    }
}

fn find_slot<T: Component, S>(slots: &[Slot<S>]) -> usize {
    slots
        .iter()
        .position(|s| s.key == TypeId::of::<T>())
        .expect("component not declared with the requested access")
}

impl<'a> Slots<Slot<Read<'a>>> {
    fn read<T: Component>(&self) -> &'a [T] {
        self.items()[find_slot::<T, _>(self.items())].read()
    }
}

impl Slots<Slot<Write<'_>>> {
    fn write<T: Component>(&mut self, tick: u64) -> &mut [T] {
        let i = find_slot::<T, _>(self.items());
        self.items_mut()[i].write(tick)
    }
}

/// A contiguous run where every exposed row matches all filters. One physical page can
/// produce several callbacks. Only mutable slices actually borrowed are stamped changed.
#[derive(Default)]
pub struct PageView<'a> {
    pub(super) ids: &'a [EntityId],
    pub(super) contention: Option<&'a PageContentionMask>,
    pub(super) fragments: Option<&'a HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
    pub(super) last_run_tick: u64,
    pub(super) tick: u64,
    pub(super) reads: Slots<Slot<Read<'a>>>,
    pub(super) writes: Slots<Slot<Write<'a>>>,
    pub(super) res_reads: &'a [(TypeId, &'a Resource)],
    pub(super) res_writes: Vec<(TypeId, &'a mut ResourceSlot)>,
    pub(super) sparse_reads: &'a [(TypeId, &'a dyn TypeErasedSparse)],
}

impl<'a> PageView<'a> {
    #[inline]
    pub fn ids(&self) -> &'a [EntityId] {
        self.ids
    }

    /// World change tick captured on this system's previous execution (zero on first run).
    #[inline]
    pub fn last_run_tick(&self) -> u64 {
        self.last_run_tick
    }

    /// Tick slices borrow this view so a later write cannot invalidate an observed stamp.
    ///
    /// ```compile_fail,E0502
    /// fn edit(mut page: engine_world::PageView<'_>) {
    ///     let ticks = page.component_ticks::<u32>().unwrap();
    ///     page.write::<u32>().fill(1);
    ///     println!("{ticks:?}");
    /// }
    /// ```
    pub fn component_ticks<T: Component>(&self) -> Option<&[ComponentTicks]> {
        let ty = TypeId::of::<T>();
        if let Some(s) = self.reads.items().iter().find(|s| s.key == ty) {
            let ticks = match s.source {
                Read::Table(c) => c.ticks.as_slice(),
                Read::Sparse(set) => set.ids_and_ticks_erased().1,
            };
            return Some(&ticks[s.rows.clone()]);
        }
        let s = self.writes.items().iter().find(|s| s.key == ty)?;
        let ticks = match &s.source {
            Write::Table(c) => c.ticks.as_slice(),
            Write::Sparse(set) => set.ids_and_ticks_erased().1,
        };
        Some(&ticks[s.rows.clone()])
    }

    /// All indices are relative to the current run, including tick and sparse filters.
    pub fn matching_indices(&self) -> Range<usize> {
        0..self.ids.len()
    }

    pub fn changed_indices<T: Component>(&self) -> impl Iterator<Item = usize> + '_ {
        let since = self.last_run_tick;
        let ticks = self.component_ticks::<T>().unwrap_or(&[]);
        (0..ticks.len()).filter(move |&i| ticks[i].changed > since)
    }

    pub fn added_indices<T: Component>(&self) -> impl Iterator<Item = usize> + '_ {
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
    pub fn read<T: Component>(&self) -> &'a [T] {
        self.reads.read()
    }

    #[inline]
    pub fn write<T: Component>(&mut self) -> &mut [T] {
        self.writes.write(self.tick)
    }

    pub fn read_and_write<R: Component, W: Component>(&mut self) -> (&[R], &mut [W]) {
        (self.reads.read(), self.writes.write(self.tick))
    }

    pub fn read2_and_write<R1: Component, R2: Component, W: Component>(
        &mut self,
    ) -> (&[R1], &[R2], &mut [W]) {
        (
            self.reads.read(),
            self.reads.read(),
            self.writes.write(self.tick),
        )
    }

    pub fn read_and_write2<R: Component, W1: Component, W2: Component>(
        &mut self,
    ) -> (&[R], &mut [W1], &mut [W2]) {
        let a = find_slot::<W1, _>(self.writes.items());
        let b = find_slot::<W2, _>(self.writes.items());
        let [w1, w2] = self
            .writes
            .items_mut()
            .get_disjoint_mut([a, b])
            .expect("read_and_write2 requires distinct write types");
        (self.reads.read(), w1.write(self.tick), w2.write(self.tick))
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
        let (_, slot) = self
            .res_writes
            .iter_mut()
            .find(|(k, _)| *k == ty)
            .expect("resource not declared in QueryBuilder::resource_mut");
        slot.ticks.changed = self.tick;
        slot.value.downcast_mut::<R>().unwrap()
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

fn push_unique(list: &mut Vec<TypeId>, ty: TypeId) {
    if !list.contains(&ty) {
        list.push(ty);
    }
}

impl QueryBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    fn record<T: 'static>(&mut self) -> TypeId {
        let ty = TypeId::of::<T>();
        self.names.push((ty, std::any::type_name::<T>()));
        ty
    }

    pub fn read<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        push_unique(&mut self.access.reads, ty);
        self
    }

    pub fn write<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        assert!(
            !self.access.writes.contains(&ty),
            "duplicate write component in QueryBuilder"
        );
        self.access.writes.push(ty);
        self
    }

    /// Filter: matching entities must carry `T` (supports both `Table` and `Sparse` components).
    pub fn with<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        push_unique(&mut self.access.with, ty);
        self
    }

    /// Filter: matching entities must NOT carry `T` (supports both `Table` and `Sparse` components).
    pub fn without<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        push_unique(&mut self.access.without, ty);
        self
    }

    /// Filter: only dispatch pages where component `T` changed since this system's last run.
    pub fn changed<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        push_unique(&mut self.access.changed, ty);
        self
    }

    /// Filter: only dispatch pages where component `T` was added since this system's last run.
    pub fn added<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        push_unique(&mut self.access.added, ty);
        self
    }

    /// Require a present component whose runtime enable bit is on.
    pub fn enabled<T: Component>(mut self) -> Self {
        let ty = self.record::<T>();
        push_unique(&mut self.access.enabled, ty);
        self
    }

    pub fn resource<R: Component>(mut self) -> Self {
        let ty = self.record::<R>();
        push_unique(&mut self.access.res_reads, ty);
        self
    }

    pub fn resource_mut<R: Component>(mut self) -> Self {
        let ty = self.record::<R>();
        assert!(
            !self.access.res_writes.contains(&ty),
            "duplicate resource_mut in QueryBuilder"
        );
        self.access.res_writes.push(ty);
        self
    }

    pub fn sparse_read<S: Component>(mut self) -> Self {
        let ty = self.record::<S>();
        push_unique(&mut self.access.sparse_reads, ty);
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
    pub enabled: Vec<TypeId>,
}

impl Access {
    pub(super) fn prepare(&mut self) {
        for &ty in self.changed.iter().chain(&self.added).chain(&self.enabled) {
            if !self.writes.contains(&ty) {
                push_unique(&mut self.reads, ty);
            }
        }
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
        for ty in &self.sparse_reads {
            assert!(
                !self.writes.contains(ty),
                "sparse_read cannot alias a writable component"
            );
        }
        let has_columns = !self.reads.is_empty() || !self.writes.is_empty();
        assert!(
            !has_columns || self.res_writes.is_empty(),
            "per-page parallel queries cannot combine column iteration with mutable Resource; use Commands or a dedicated system"
        );
    }

    /// Before binding a world, every component may be sparse. Sparse predicates, direct
    /// column reads and sparse_read must fence a writer to the same storage.
    pub(super) fn accesses(&self) -> impl Iterator<Item = (TypeId, AccessDomain, bool)> + '_ {
        self.reads
            .iter()
            .chain(&self.with)
            .chain(&self.without)
            .chain(&self.sparse_reads)
            .filter(|ty| !self.writes.contains(ty))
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
    }

    pub(super) fn is_singleton_only(&self) -> bool {
        self.reads.is_empty()
            && self.writes.is_empty()
            && self.with.is_empty()
            && self.without.is_empty()
    }
}
