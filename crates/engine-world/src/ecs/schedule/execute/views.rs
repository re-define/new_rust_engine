//! Resolve this region's pages into disjoint work units. A callback can see only
//! contiguous runs in which its table and sparse columns have identical entity order.
use super::{NodeSlice, PageStorage, RegionStorage};
use crate::{
    SimulationDomain,
    ecs::{
        Commands, SystemContext,
        archetype::{Packed, PageContentionMask},
        pages::{MAX_ROWS, RowMask},
        schedule::{
            Kernel, PageView,
            binding::{Columns, Driver, Predicate, QueryPlan, TableBinding},
            query::{Read, Resource, Slot, Slots, Write},
        },
        sparse::TypeErasedSparse,
    },
};
use engine_core::EntityId;
use std::{any::TypeId, borrow::Cow, ops::Range};

/// A callback can panic. Always release the contention slot, once per physical
/// page even if an alternating mask causes hundreds of short runs.
struct Visit<'a>(&'a PageContentionMask, usize);
impl Drop for Visit<'_> {
    fn drop(&mut self) {
        self.0.leave(self.1)
    }
}

pub(super) struct Batch<'a> {
    pub ids: Cow<'a, [EntityId]>,
    page: Option<&'a PageStorage<'a>>,
    columns: &'a Columns,
    mask: RowMask,
}

pub(super) struct Run<'a> {
    storage: &'a RegionStorage<'a>,
    plan: &'a QueryPlan,
    kernel: &'a Kernel,
    slot: usize,
    ctx: SystemContext,
    tick: u64,
    since: u64,
    resources: Vec<(TypeId, &'a Resource)>,
    resource_writes: &'a [TypeId],
    sparse_reads: Vec<(TypeId, &'a dyn TypeErasedSparse)>,
}

impl<'a> Run<'a> {
    /// # Safety
    /// The schedule must exclude conflicting access for the lifetime of this run.
    pub(super) unsafe fn new(
        storage: &'a RegionStorage<'a>,
        slice: &NodeSlice<'a>,
        tick: u64,
        ctx: SystemContext,
    ) -> Self {
        let resources = slice
            .access
            .res_reads
            .iter()
            .map(|key| {
                let slot = unsafe { &*storage.resources[key].0 };
                (*key, &*slot.value)
            })
            .collect();
        let sparse_reads = slice
            .binding
            .sparse_reads
            .iter()
            .filter_map(|key| {
                let ptr = storage.sparse.get(key)?;
                Some((*key, unsafe { &*ptr.0 }))
            })
            .collect();
        Self {
            storage,
            plan: slice.binding,
            kernel: slice.kernel,
            slot: slice.slot_index,
            ctx,
            tick,
            since: slice.last_run_tick,
            resources,
            resource_writes: &slice.access.res_writes,
            sparse_reads,
        }
    }

    // Predicate reads happen before any mutable borrow of this node. The DAG
    // protects these lookups even when only with/without mentions the type.
    fn pool(&self, key: TypeId) -> Option<&dyn TypeErasedSparse> {
        self.storage.sparse.get(&key).map(|p| unsafe { &*p.0 })
    }

    fn matches_sparse(&self, id: EntityId) -> bool {
        self.plan.sparse.iter().all(|&(key, ref filter)| {
            let Some(pool) = self.pool(key) else {
                return false;
            };
            let Some(row) = pool.dense_row(id) else {
                return false;
            };
            let ticks = pool.ids_and_ticks_erased().1[row];
            (!filter.enabled || pool.enabled_at(row))
                && (!filter.changed || ticks.changed > self.since)
                && (!filter.added || ticks.added > self.since)
        }) && !self
            .plan
            .excluded_sparse
            .iter()
            .any(|&key| self.pool(key).is_some_and(|s| s.contains_erased(id)))
    }

    fn matches_registry(&self, id: EntityId, domain: Option<SimulationDomain>) -> bool {
        self.storage.registry.location(id).is_some_and(|loc| {
            domain.is_none_or(|d| loc.activity().contains(d))
                && !self
                    .plan
                    .excluded_tables
                    .get(loc.table as usize)
                    .copied()
                    .unwrap_or(false)
        }) && self.matches_sparse(id)
    }

    fn dense_mask(
        &self,
        page: &PageStorage<'_>,
        table: &TableBinding,
        domain: Option<SimulationDomain>,
    ) -> Option<RowMask> {
        let len = page.ids.len();
        let mut mask = domain.map_or_else(RowMask::all, |d| *page.active.get(d));
        if !mask.any() {
            return None;
        }
        mask.truncate(len);
        let cols = &self.storage.cols[page.cols.clone()];
        for (slot, filter) in &table.filters {
            // SAFETY: slots are compiled from this immutable signature and their
            // read/write access participates in the node's dependency set.
            let col = unsafe { &*cols[slot.0].0 };
            if !filter.apply(&mut mask, col, self.since) {
                return None;
            }
        }
        if !self.plan.sparse.is_empty() || !self.plan.excluded_sparse.is_empty() {
            for i in mask.indices(len, false) {
                if !self.matches_sparse(page.ids[i]) {
                    mask.set(i, false)
                }
            }
        }
        mask.any().then_some(mask)
    }

    /// # Safety
    /// Complete filtering before dispatch and do not dispatch the same batch twice.
    pub(super) unsafe fn batches(&self, domain: Option<SimulationDomain>) -> Vec<Batch<'_>> {
        let mut batches = Vec::new();
        // Reject empty pools and unchanged sparse filters before scanning table pages.
        let mut smallest: Option<&[EntityId]> = None;
        for (key, filter) in &self.plan.sparse {
            let Some(pool) = self.pool(*key) else {
                return batches;
            };
            if pool.len_erased() == 0
                || (filter.changed && pool.last_tick_erased() <= self.since)
                || (filter.added && pool.last_added_tick_erased() <= self.since)
            {
                return batches;
            }
            if smallest.is_none_or(|s| pool.len_erased() < s.len()) {
                smallest = Some(pool.ids_and_ticks_erased().0);
            }
        }
        match self.plan.driver {
            Driver::Singleton => batches.push(Batch {
                ids: Cow::Borrowed(&[]),
                page: None,
                columns: &self.plan.tableless,
                mask: RowMask::default(),
            }),
            Driver::Tables => {
                for table in &self.plan.tables {
                    for page in &self.storage.pages[self.storage.tables[table.table].clone()] {
                        if let Some(mask) = self.dense_mask(page, table, domain) {
                            batches.push(Batch {
                                ids: Cow::Borrowed(page.ids),
                                page: Some(page),
                                columns: &table.columns,
                                mask,
                            });
                        }
                    }
                }
            }
            Driver::Sparse => {
                for ids in smallest
                    .expect("sparse driver needs a required pool")
                    .chunks(MAX_ROWS)
                {
                    let mut mask = RowMask::default();
                    for (i, &id) in ids.iter().enumerate() {
                        if self.matches_registry(id, domain) {
                            mask.set(i, true)
                        }
                    }
                    if mask.any() {
                        // A mutable pool borrow cannot overlap references into its ID vector.
                        let ids = if self.plan.writes_sparse {
                            Cow::Owned(ids.to_vec())
                        } else {
                            Cow::Borrowed(ids)
                        };
                        batches.push(Batch {
                            ids,
                            page: None,
                            columns: &self.plan.tableless,
                            mask,
                        });
                    }
                }
            }
            Driver::Registry => {
                // A negative-only predicate must include entities with no table or sparse row.
                let mut ids = Vec::new();
                for (i, loc) in self.storage.registry.slots().iter().enumerate() {
                    if !loc.is_alive() {
                        continue;
                    }
                    let id = EntityId::new(i as u32, loc.generation);
                    if self.matches_registry(id, domain) {
                        ids.push(id)
                    }
                    if ids.len() == MAX_ROWS {
                        batches.push(Batch {
                            ids: Cow::Owned(std::mem::take(&mut ids)),
                            page: None,
                            columns: &self.plan.tableless,
                            mask: RowMask::all(),
                        });
                    }
                }
                if !ids.is_empty() {
                    batches.push(Batch {
                        ids: Cow::Owned(ids),
                        page: None,
                        columns: &self.plan.tableless,
                        mask: RowMask::all(),
                    });
                }
            }
        }
        batches
    }

    /// # Safety
    /// Dispatch each table batch on one worker only. Sparse and resource writers
    /// run serially so each mutable reborrow ends before the next callback.
    pub(super) unsafe fn dispatch(&self, batch: &Batch<'_>, commands: &mut Commands) {
        let _visit = batch.page.map(|p| {
            p.contention.enter(self.slot);
            Visit(p.contention, self.slot)
        });
        let len = batch.ids.len();
        if self.plan.sparse_values.is_empty() && batch.mask.full(len) {
            unsafe { self.invoke(batch, 0..len, commands) };
            return;
        }
        let mut indices = batch.mask.indices(len, false).peekable();
        while let Some(start) = indices.next() {
            let mut end = start + 1;
            while indices.peek() == Some(&end)
                && self.plan.sparse_values.iter().all(|&key| {
                    let pool = self.pool(key).unwrap();
                    pool.dense_row(batch.ids[end - 1]).unwrap() + 1
                        == pool.dense_row(batch.ids[end]).unwrap()
                })
            {
                indices.next();
                end += 1;
            }
            unsafe { self.invoke(batch, start..end, commands) };
        }
    }

    unsafe fn invoke(&self, batch: &Batch<'_>, rows: Range<usize>, commands: &mut Commands) {
        let ids = &batch.ids[rows.clone()];
        let cols = batch
            .page
            .map_or(&[][..], |p| &self.storage.cols[p.cols.clone()]);
        let reads = Slots::collect(batch.columns.reads.iter().map(|c| {
            let (source, rows) = match c.slot {
                Some(slot) => (Read::Table(unsafe { &*cols[slot.0].0 }), rows.clone()),
                None => {
                    let s = self.pool(c.key).unwrap();
                    let first = s.dense_row(ids[0]).unwrap();
                    (Read::Sparse(s), first..first + ids.len())
                }
            };
            Slot {
                key: c.key,
                rows,
                source,
            }
        }));
        let writes = Slots::collect(batch.columns.writes.iter().map(|c| {
            // SAFETY: Access::prepare rejects duplicate/aliased writes. The input
            // has no shared borrow into a mutable pool and dispatch is serial for it.
            let (source, rows) = match c.slot {
                Some(slot) => {
                    let ptr = cols[slot.0];
                    (Write::Table(unsafe { &mut *ptr.0 }), rows.clone())
                }
                None => {
                    let ptr = self.storage.sparse[&c.key];
                    let s = unsafe { &mut *ptr.0 };
                    let first = s.dense_row(ids[0]).unwrap();
                    (Write::Sparse(s), first..first + ids.len())
                }
            };
            Slot {
                key: c.key,
                rows,
                source,
            }
        }));
        let res_writes = self
            .resource_writes
            .iter()
            .map(|key| {
                let ptr = self.storage.resources[key];
                (*key, unsafe { &mut *ptr.0 })
            })
            .collect();
        let view = PageView {
            ids,
            contention: batch.page.map(|p| p.contention),
            fragments: batch.page.map(|p| p.fragments),
            last_run_tick: self.since,
            tick: self.tick,
            reads,
            writes,
            res_reads: &self.resources,
            res_writes,
            sparse_reads: &self.sparse_reads,
        };
        (self.kernel)(view, self.ctx, commands);
    }
}

impl Predicate {
    fn apply(&self, mask: &mut RowMask, col: &Packed, since: u64) -> bool {
        if (self.changed && col.last <= since) || (self.added && col.last_added <= since) {
            return false;
        }
        for row in mask.indices(col.ticks.len(), false) {
            let t = col.ticks[row];
            if (self.enabled && col.disabled.contains(row))
                || (self.changed && t.changed <= since)
                || (self.added && t.added <= since)
            {
                mask.set(row, false);
            }
        }
        mask.any()
    }
}
