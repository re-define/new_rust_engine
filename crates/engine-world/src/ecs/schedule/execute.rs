//! Wave-free counter-driven DAG execution and per-page disjoint column borrowing for `Schedule`.

use super::{Access, Callback, Kernel, Node, PageView, Phase, Plan, Region, Schedule, WaveCost};
use crate::{
    World,
    ecs::{
        Commands, ComponentRegistry, SystemContext,
        archetype::{Packed, PageContentionMask},
        pages::{ActivityMasks, RowMask},
        resources::ResourceSlot,
        sparse::TypeErasedSparse,
    },
};
use engine_core::EntityId;
use engine_jobs::{JobNodeId, JobPriority, WorkerPool};
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[repr(transparent)]
struct SyncPtr<T>(*mut T);
impl<T> Clone for SyncPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SyncPtr<T> {}
unsafe impl<T: Send> Send for SyncPtr<T> {}
unsafe impl<T: Sync> Sync for SyncPtr<T> {}

struct PageStorage<'a> {
    arch_idx: usize,
    ids: &'a [EntityId],
    active: &'a ActivityMasks,
    contention: &'a PageContentionMask,
    fragments: &'a HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    cols: Vec<(TypeId, SyncPtr<Packed>)>,
}

struct RegionStorage<'a> {
    pages: Vec<PageStorage<'a>>,
    resources: HashMap<TypeId, SyncPtr<ResourceSlot>>,
    sparse: HashMap<TypeId, &'a dyn TypeErasedSparse>,
}

struct SparseFilters {
    with: Vec<TypeId>,
    without: Vec<TypeId>,
    changed: Vec<TypeId>,
    added: Vec<TypeId>,
}

impl SparseFilters {
    fn from_access(access: &Access, meta: &ComponentRegistry) -> Self {
        let pick = |types: &[TypeId]| -> Vec<TypeId> {
            types
                .iter()
                .copied()
                .filter(|&ty| meta.is_sparse(ty))
                .collect()
        };
        Self {
            with: pick(&access.with),
            without: pick(&access.without),
            changed: pick(&access.changed),
            added: pick(&access.added),
        }
    }

    fn is_empty(&self) -> bool {
        self.with.is_empty()
            && self.without.is_empty()
            && self.changed.is_empty()
            && self.added.is_empty()
    }
}

struct NodeSlice<'a> {
    node_idx: usize,
    name: &'static str,
    level: usize,
    slot_index: usize,
    access: &'a Access,
    kernel: &'a Kernel,
    tables: Arc<[usize]>,
    sparse: SparseFilters,
    domain: Option<crate::SimulationDomain>,
    last_run_tick: u64,
    commands: &'a mut Commands,
}

impl Schedule {
    pub fn run(&mut self, w: &mut World, ctx: SystemContext) -> anyhow::Result<()> {
        for phase in Phase::ALL {
            self.execute(phase, w, ctx, None)?;
        }
        Ok(())
    }

    pub fn run_parallel(
        &mut self,
        w: &mut World,
        ctx: SystemContext,
        pool: &WorkerPool,
    ) -> anyhow::Result<()> {
        for phase in Phase::ALL {
            self.run_phase(phase, w, ctx, pool)?;
        }
        Ok(())
    }

    pub fn run_phase(
        &mut self,
        phase: Phase,
        w: &mut World,
        ctx: SystemContext,
        pool: &WorkerPool,
    ) -> anyhow::Result<()> {
        self.execute(phase, w, ctx, Some(pool))
    }

    fn execute(
        &mut self,
        phase: Phase,
        w: &mut World,
        ctx: SystemContext,
        pool: Option<&WorkerPool>,
    ) -> anyhow::Result<()> {
        let plan = Self::plan(&self.plan, &self.nodes, &self.set_edges)?;
        let regions = &plan.regions[phase as usize];
        if regions.is_empty() {
            return Ok(());
        }
        let costs = &mut self.region_costs[phase as usize];
        if costs.len() < regions.len() {
            costs.resize(regions.len(), WaveCost::default());
        }
        let waves = &plan.phases[phase as usize];
        for (region_idx, region) in regions.iter().enumerate() {
            match region {
                Region::Exclusive(idx) => {
                    let node = &mut self.nodes[*idx];
                    let Callback::Exclusive(f) = &mut node.callback else {
                        unreachable!()
                    };
                    f(w, ctx, &mut node.commands);
                }
                Region::TypedDag(dag_nodes) => {
                    if let Err(e) = run_typed_region(
                        dag_nodes,
                        plan,
                        &mut self.nodes,
                        &mut costs[region_idx],
                        w,
                        ctx,
                        pool,
                    ) {
                        for n in &mut self.nodes {
                            n.commands.clear();
                        }
                        return Err(e);
                    }
                }
            }
        }
        // Respect deterministic wave & registration ordering when applying deferred commands.
        for &index in waves.iter().flatten() {
            self.commands.append(&mut self.nodes[index].commands);
        }
        self.commands.apply(w)
    }
}

fn prepare_node_slices<'a>(
    dag_nodes: &[usize],
    levels: &[usize],
    nodes: &'a mut [Node],
    w: &mut World,
) -> (HashMap<usize, usize>, Vec<NodeSlice<'a>>, Vec<bool>) {
    let mut node_pos = HashMap::with_capacity(dag_nodes.len());
    for (pos, &idx) in dag_nodes.iter().enumerate() {
        node_pos.insert(idx, pos);
    }
    let mut node_slots: Vec<Option<NodeSlice<'a>>> = (0..dag_nodes.len()).map(|_| None).collect();
    let mut touched_archs = vec![false; w.components.tables.len()];

    for (i, n) in nodes.iter_mut().enumerate() {
        let Some(&pos) = node_pos.get(&i) else {
            continue;
        };
        let Callback::Typed(access, kernel) = &n.callback else {
            unreachable!()
        };
        for &key in &access.writes {
            w.components.changes.write(key);
        }
        let tables = access.tables(&w.components, &w.meta);
        for &arch_idx in tables.iter() {
            touched_archs[arch_idx] = true;
        }
        let sparse = SparseFilters::from_access(access, &w.meta);
        let domain = n.domain();
        let last_run_tick = n.last_run_tick;
        let name = n.name.unwrap_or("ecs_system");
        node_slots[pos] = Some(NodeSlice {
            node_idx: i,
            name,
            level: levels[i],
            slot_index: pos,
            access,
            kernel,
            tables,
            sparse,
            domain,
            last_run_tick,
            commands: &mut n.commands,
        });
    }

    let slices = node_slots
        .into_iter()
        .map(|s| s.expect("every dag node must be bound"))
        .collect();
    (node_pos, slices, touched_archs)
}

fn snapshot_region_storage<'a>(w: &'a mut World, touched_archs: &[bool]) -> RegionStorage<'a> {
    // Snapshot raw disjoint pointers to component columns and resources BEFORE entering
    // concurrent execution so concurrent nodes never alias `&mut Vec` / `&mut HashMap` containers.
    let mut pages = Vec::new();
    for (arch_idx, archetype) in w.components.tables.iter_mut().enumerate() {
        if !touched_archs[arch_idx] {
            continue;
        }
        for table in archetype.live_pages_mut() {
            let cols = table
                .cols
                .iter_mut()
                .map(|(ty, col)| (ty, SyncPtr(col as *mut Packed)))
                .collect();
            pages.push(PageStorage {
                arch_idx,
                ids: &table.ids,
                active: &table.active,
                contention: &table.contention_mask,
                fragments: &table.fragments,
                cols,
            });
        }
    }
    let resources: HashMap<TypeId, SyncPtr<ResourceSlot>> = w
        .resources
        .iter_mut()
        .map(|(&ty, slot)| (ty, SyncPtr(slot as *mut ResourceSlot)))
        .collect();
    let sparse: HashMap<TypeId, &dyn TypeErasedSparse> =
        w.sparse.sets.iter().map(|(&ty, s)| (ty, &**s)).collect();

    RegionStorage {
        pages,
        resources,
        sparse,
    }
}

fn run_typed_region(
    dag_nodes: &[usize],
    plan: &Plan,
    nodes: &mut [Node],
    cost: &mut WaveCost,
    w: &mut World,
    ctx: SystemContext,
    pool: Option<&WorkerPool>,
) -> anyhow::Result<()> {
    if dag_nodes.is_empty() {
        return Ok(());
    }

    // Validate resources and compute level-aligned change ticks before borrowing storage.
    let min_level = dag_nodes
        .iter()
        .map(|&idx| plan.levels[idx])
        .min()
        .unwrap_or(0);
    let max_level = dag_nodes
        .iter()
        .map(|&idx| plan.levels[idx])
        .max()
        .unwrap_or(min_level);

    for &idx in dag_nodes {
        let Callback::Typed(access, _) = &nodes[idx].callback else {
            unreachable!()
        };
        for &key in access.res_reads.iter().chain(&access.res_writes) {
            anyhow::ensure!(
                w.resources.contains_key(&key),
                "missing ECS resource for system {idx}"
            );
        }
    }

    let base_tick = w.components.changes.advance();
    for _ in min_level..max_level {
        w.components.changes.advance();
    }

    let (node_pos, slices, touched_archs) = prepare_node_slices(dag_nodes, &plan.levels, nodes, w);
    let storage = snapshot_region_storage(w, &touched_archs);
    let executed_ticks: Vec<(usize, u64)> = slices
        .iter()
        .map(|s| (s.node_idx, base_tick + (s.level - min_level) as u64))
        .collect();

    let slots = pool.map_or(1, WorkerPool::total_slots);
    let use_workers = pool.is_some() && slices.len() > 1 && cost.dispatch(slots);
    let node_times: Vec<AtomicU64> = (0..slices.len()).map(|_| AtomicU64::new(0)).collect();
    let wall_start = std::time::Instant::now();

    if use_workers {
        let pool = pool.unwrap();
        // True wave-free counter-driven DAG execution: each system dispatches immediately when
        // its own data-hazard/explicit prerequisites complete, without global inter-wave barriers.
        let mut dag_ids: Vec<JobNodeId> = Vec::with_capacity(slices.len());
        let storage_ref = &storage;
        let times_ref = &node_times;
        pool.scoped_dag(|dag| {
            for (pos, slice) in slices.into_iter().enumerate() {
                let dep_ids: Vec<JobNodeId> = plan
                    .dependencies
                    .predecessors(slice.node_idx)
                    .iter()
                    .filter_map(|pred| node_pos.get(pred).map(|&p| dag_ids[p]))
                    .collect();
                let node_tick = base_tick + (slice.level - min_level) as u64;
                let id = dag.add_after(slice.name, JobPriority::Normal, &dep_ids, move |_| {
                    let t0 = std::time::Instant::now();
                    // SAFETY: `Schedule::compile` adds a directed dependency edge for every
                    // read-write or write-write conflict on Component, Resource, or SparseSet,
                    // and `ScopedJobGraph` establishes AcqRel happens-before synchronization
                    // across every edge before dispatching successors.
                    unsafe {
                        execute_node_disjoint(storage_ref, slice, node_tick, ctx, Some(pool));
                    }
                    let ms = t0.elapsed().as_secs_f32() * 1000.0;
                    times_ref[pos].store(u64::from(ms.to_bits()), Ordering::Relaxed);
                });
                dag_ids.push(id);
            }
        })?;
    } else {
        for (pos, slice) in slices.into_iter().enumerate() {
            let t0 = std::time::Instant::now();
            let node_tick = base_tick + (slice.level - min_level) as u64;
            // SAFETY: Executing sequentially in topological order guarantees exclusive access.
            unsafe {
                execute_node_disjoint(&storage, slice, node_tick, ctx, pool);
            }
            let ms = t0.elapsed().as_secs_f32() * 1000.0;
            node_times[pos].store(u64::from(ms.to_bits()), Ordering::Relaxed);
        }
    }

    if pool.is_some() && executed_ticks.len() > 1 {
        let wall_ms = wall_start.elapsed().as_secs_f32() * 1000.0;
        cost.observe(
            slots,
            use_workers,
            wall_ms,
            node_times
                .iter()
                .map(|t| f32::from_bits(t.load(Ordering::Relaxed) as u32)),
        );
    }

    for (node_idx, node_tick) in executed_ticks {
        nodes[node_idx].last_run_tick = node_tick;
    }
    Ok(())
}

/// Narrow `mask` in place to rows `0..len` satisfying `pred`.
fn retain_rows(mask: &mut RowMask, len: usize, mut pred: impl FnMut(usize) -> bool) {
    for row in 0..len {
        if mask.has(row) && !pred(row) {
            mask.set(row, false);
        }
    }
}

unsafe fn collect_tick_columns(
    page: &PageStorage<'_>,
    types: &[TypeId],
    since: u64,
    added: bool,
    out: &mut Vec<SyncPtr<Packed>>,
) -> bool {
    out.clear();
    for &ty in types {
        let Some(ptr) = page
            .cols
            .iter()
            .find_map(|&(k, ptr)| (k == ty).then_some(ptr))
            .filter(|ptr| {
                let col = unsafe { &*ptr.0 };
                (if added { col.last_added } else { col.last }) > since
            })
        else {
            return false;
        };
        out.push(ptr);
    }
    true
}

/// Evaluate table tick filters (`Changed`/`Added`) and sparse filters (`With`/`Without`/`Changed`/`Added`)
/// for a single page. Returns `None` when the page can be skipped completely.
unsafe fn build_page_filter_mask(
    storage: &RegionStorage<'_>,
    page: &PageStorage<'_>,
    slice: &NodeSlice<'_>,
    table_changed: &[TypeId],
    table_added: &[TypeId],
    changed_ptrs: &mut Vec<SyncPtr<Packed>>,
    added_ptrs: &mut Vec<SyncPtr<Packed>>,
) -> Option<RowMask> {
    let since = slice.last_run_tick;
    if !unsafe { collect_tick_columns(page, table_changed, since, false, changed_ptrs) }
        || !unsafe { collect_tick_columns(page, table_added, since, true, added_ptrs) }
    {
        return None;
    }

    let len = page.ids.len();
    let mut mask = if let Some(d) = slice.domain {
        *page.active.get(d)
    } else {
        RowMask::all()
    };
    mask.truncate(len);

    for &ptr in changed_ptrs.iter() {
        let ticks = unsafe { &(*ptr.0).ticks };
        retain_rows(&mut mask, len, |row| ticks[row].changed > since);
    }
    for &ptr in added_ptrs.iter() {
        let ticks = unsafe { &(*ptr.0).ticks };
        retain_rows(&mut mask, len, |row| ticks[row].added > since);
    }
    for &ty in &slice.sparse.with {
        let &set = storage.sparse.get(&ty)?;
        retain_rows(&mut mask, len, |row| set.contains_erased(page.ids[row]));
    }
    for &ty in &slice.sparse.without {
        if let Some(&set) = storage.sparse.get(&ty) {
            retain_rows(&mut mask, len, |row| !set.contains_erased(page.ids[row]));
        }
    }
    for &ty in &slice.sparse.changed {
        let &set = storage.sparse.get(&ty)?;
        retain_rows(&mut mask, len, |row| {
            set.ticks_of_erased(page.ids[row])
                .is_some_and(|t| t.changed > since)
        });
    }
    for &ty in &slice.sparse.added {
        let &set = storage.sparse.get(&ty)?;
        retain_rows(&mut mask, len, |row| {
            set.ticks_of_erased(page.ids[row])
                .is_some_and(|t| t.added > since)
        });
    }
    mask.any().then_some(mask)
}

/// Collect matching `PageView`s and bind read-only resources/sparse sets for `slice`.
unsafe fn build_page_views<'a>(
    storage: &'a RegionStorage<'_>,
    slice: &NodeSlice<'_>,
    tick: u64,
) -> Vec<PageView<'a>> {
    let mut batches: Vec<PageView<'a>> = Vec::new();
    let access = slice.access;

    if access.is_singleton_only() {
        batches.push(PageView {
            last_run_tick: slice.last_run_tick,
            ..Default::default()
        });
    } else {
        let since = slice.last_run_tick;
        // O(1) whole-system early-out if any required sparse filter set is missing or untouched.
        let sparse_global_ok = slice
            .sparse
            .with
            .iter()
            .all(|ty| storage.sparse.get(ty).is_some_and(|s| s.len_erased() > 0))
            && slice.sparse.changed.iter().all(|ty| {
                storage
                    .sparse
                    .get(ty)
                    .is_some_and(|s| s.last_tick_erased() > since)
            })
            && slice.sparse.added.iter().all(|ty| {
                storage
                    .sparse
                    .get(ty)
                    .is_some_and(|s| s.last_added_tick_erased() > since)
            });

        let table_changed: Vec<TypeId> = access
            .changed
            .iter()
            .copied()
            .filter(|ty| !slice.sparse.changed.contains(ty))
            .collect();
        let table_added: Vec<TypeId> = access
            .added
            .iter()
            .copied()
            .filter(|ty| !slice.sparse.added.contains(ty))
            .collect();
        let needs_row_filter =
            !table_changed.is_empty() || !table_added.is_empty() || !slice.sparse.is_empty();

        if sparse_global_ok {
            let mut changed_ptrs = Vec::with_capacity(table_changed.len());
            let mut added_ptrs = Vec::with_capacity(table_added.len());
            for page in &storage.pages {
                if slice.tables.binary_search(&page.arch_idx).is_err() {
                    continue;
                }
                if let Some(d) = slice.domain
                    && !page.active.get(d).any()
                {
                    continue;
                }
                let filter_mask = if needs_row_filter {
                    let Some(mask) = (unsafe {
                        build_page_filter_mask(
                            storage,
                            page,
                            slice,
                            &table_changed,
                            &table_added,
                            &mut changed_ptrs,
                            &mut added_ptrs,
                        )
                    }) else {
                        continue;
                    };
                    Some(mask)
                } else {
                    None
                };

                let mut view = PageView {
                    ids: page.ids,
                    active: slice.domain.map(|d| page.active.get(d)),
                    filter_mask,
                    contention: Some(page.contention),
                    fragments: Some(page.fragments),
                    last_run_tick: slice.last_run_tick,
                    ..Default::default()
                };
                for &(ty, ptr) in &page.cols {
                    if access.writes.contains(&ty) {
                        let col: &'a mut Packed = unsafe { &mut *ptr.0 };
                        if let Some(ref fm) = filter_mask {
                            col.write_active(tick, fm);
                        } else if let Some(domain) = slice.domain {
                            col.write_active(tick, page.active.get(domain));
                        } else {
                            col.write_all(tick);
                        }
                        view.ticks.push((ty, col.ticks.as_slice()));
                        view.writes.push((ty, &mut *col.data));
                    } else if access.reads.contains(&ty) {
                        let col: &'a Packed = unsafe { &*ptr.0 };
                        view.ticks.push((ty, col.ticks.as_slice()));
                        view.reads.push((ty, &*col.data));
                    }
                }
                batches.push(view);
            }
        }
    }

    // Bind read-only singleton resources and sparse storages across all matching batches.
    // Mutable singleton resources (`res_writes`) cannot be aliased across multiple batches
    // simultaneously, so they are bound per batch during serial execution.
    for &ty in &access.res_writes {
        if let Some(&ptr) = storage.resources.get(&ty) {
            let slot: &mut ResourceSlot = unsafe { &mut *ptr.0 };
            slot.ticks.changed = tick;
        }
    }
    for &ty in &access.res_reads {
        if let Some(&ptr) = storage.resources.get(&ty) {
            let slot: &'a ResourceSlot = unsafe { &*ptr.0 };
            for batch in &mut batches {
                batch.res_reads.push((ty, &*slot.value));
            }
        }
    }
    for &ty in access
        .sparse_reads
        .iter()
        .chain(&slice.sparse.changed)
        .chain(&slice.sparse.added)
    {
        if let Some(&s) = storage.sparse.get(&ty) {
            for batch in &mut batches {
                if !batch.sparse_reads.iter().any(|&(k, _)| k == ty) {
                    batch.sparse_reads.push((ty, s));
                }
            }
        }
    }
    batches
}

#[inline]
fn run_page(
    page: PageView<'_>,
    slot_index: usize,
    kernel: &Kernel,
    ctx: SystemContext,
    commands: &mut Commands,
) {
    let mask = page.contention;
    if let Some(m) = mask {
        m.enter(slot_index);
    }
    kernel(page, ctx, commands);
    if let Some(m) = mask {
        m.leave(slot_index);
    }
}

/// # Safety
/// Caller must ensure no concurrently running node reads or writes any `TypeId` written by
/// `slice.access`, nor writes any `TypeId` read by `slice.access`.
unsafe fn execute_node_disjoint(
    storage: &RegionStorage<'_>,
    slice: NodeSlice<'_>,
    tick: u64,
    ctx: SystemContext,
    pool: Option<&WorkerPool>,
) {
    let batches = unsafe { build_page_views(storage, &slice, tick) };
    let count = batches.len();
    let total_rows: usize = batches.iter().map(|b| b.ids.len()).sum();
    let kernel = slice.kernel;
    let slot_index = slice.slot_index;

    if let Some(pool) = pool
        && slice.access.res_writes.is_empty()
        && count > 1
        && total_rows >= 256
    {
        let mut work: Vec<_> = batches
            .into_iter()
            .map(|batch| (batch, Commands::default()))
            .collect();
        let grain = count.div_ceil(pool.total_slots() * 4).max(1);
        pool.count_chunks_mut_with_priority(JobPriority::Normal, &mut work, grain, |tasks| {
            for (batch, commands) in tasks {
                run_page(std::mem::take(batch), slot_index, kernel, ctx, commands);
            }
            0
        });
        for (_, mut cmd) in work {
            slice.commands.append(&mut cmd);
        }
    } else {
        for mut batch in batches {
            for &ty in &slice.access.res_writes {
                if let Some(&ptr) = storage.resources.get(&ty) {
                    let slot: &mut ResourceSlot = unsafe { &mut *ptr.0 };
                    batch.res_writes.push((ty, &mut *slot.value));
                }
            }
            run_page(batch, slot_index, kernel, ctx, slice.commands);
        }
    }
}

#[cfg(test)]
mod tests;
