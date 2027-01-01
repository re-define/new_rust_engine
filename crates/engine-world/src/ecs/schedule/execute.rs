//! Wave-free counter-driven DAG execution and per-page disjoint column borrowing for `Schedule`.

mod views;

use super::{
    Access, Callback, Kernel, Node, Phase, Plan, Region, Schedule, WaveCost, binding::QueryPlan,
};
use crate::{
    World,
    ecs::{
        Commands, SystemContext,
        archetype::{Packed, PageContentionMask},
        pages::ActivityMasks,
        resources::ResourceSlot,
        sparse::TypeErasedSparse,
    },
};
use engine_core::EntityId;
use engine_jobs::{JobNodeId, JobPriority, WorkerPool};
use std::ops::Range;
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

#[repr(transparent)]
struct SyncPtr<T: ?Sized>(*mut T);
impl<T: ?Sized> Clone for SyncPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: ?Sized> Copy for SyncPtr<T> {}
unsafe impl<T: ?Sized + Send> Send for SyncPtr<T> {}
unsafe impl<T: ?Sized + Sync> Sync for SyncPtr<T> {}

struct PageStorage<'a> {
    ids: &'a [EntityId],
    active: &'a ActivityMasks,
    contention: &'a PageContentionMask,
    fragments: &'a HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    cols: Range<usize>,
}

struct RegionStorage<'a> {
    registry: &'a crate::world::EntityRegistry,
    tables: Vec<Range<usize>>,
    pages: Vec<PageStorage<'a>>,
    cols: Vec<SyncPtr<Packed>>,
    resources: HashMap<TypeId, SyncPtr<ResourceSlot>>,
    sparse: HashMap<TypeId, SyncPtr<dyn TypeErasedSparse>>,
}

struct NodeSlice<'a> {
    node_idx: usize,
    name: &'static str,
    level: usize,
    slot_index: usize,
    access: &'a Access,
    kernel: &'a Kernel,
    binding: &'a QueryPlan,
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

fn validate_region_resources(dag_nodes: &[usize], nodes: &[Node], w: &World) -> anyhow::Result<()> {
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
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PageSelection {
    Skip,
    Active,
    All,
}

fn prepare_node_slices<'a>(
    dag_nodes: &[usize],
    levels: &[usize],
    nodes: &'a mut [Node],
    w: &mut World,
) -> (Vec<Option<usize>>, Vec<NodeSlice<'a>>, Vec<PageSelection>) {
    let mut node_pos = vec![None; nodes.len()];
    for (pos, &idx) in dag_nodes.iter().enumerate() {
        node_pos[idx] = Some(pos);
    }
    let mut node_slots: Vec<Option<NodeSlice<'a>>> = (0..dag_nodes.len()).map(|_| None).collect();
    let mut touched_archs = vec![PageSelection::Skip; w.components.tables.len()];

    for (i, n) in nodes.iter_mut().enumerate() {
        let Some(pos) = node_pos[i] else {
            continue;
        };
        let Callback::Typed(access, kernel) = &n.callback else {
            unreachable!()
        };
        for &key in &access.writes {
            w.components.changes.write(key);
        }
        let domain = n.domain();
        if n.binding
            .as_ref()
            .is_none_or(|b| b.world_id != w.world_id() || b.storage_epoch != w.meta.storage_epoch)
        {
            if n.binding
                .as_ref()
                .is_some_and(|b| b.world_id != w.world_id())
            {
                n.last_run_tick = 0;
            }
            n.binding = Some(Box::new(QueryPlan::new(w, access)));
        }
        let binding = n.binding.as_mut().unwrap();
        binding.refresh(w, access);
        let selection = if domain.is_some() {
            PageSelection::Active
        } else {
            PageSelection::All
        };
        for table in &binding.tables {
            touched_archs[table.table] = touched_archs[table.table].max(selection);
        }
        let last_run_tick = n.last_run_tick;
        let name = n.name.unwrap_or("ecs_system");
        node_slots[pos] = Some(NodeSlice {
            node_idx: i,
            name,
            level: levels[i],
            slot_index: pos,
            access,
            kernel,
            binding,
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

fn snapshot_region_storage<'a>(
    w: &'a mut World,
    touched_archs: &[PageSelection],
) -> RegionStorage<'a> {
    // Snapshot raw disjoint pointers to component columns and resources BEFORE entering
    // concurrent execution so concurrent nodes never alias `&mut Vec` / `&mut HashMap` containers.
    let mut pages = Vec::new();
    let mut tables = vec![0..0; touched_archs.len()];
    let mut cols = Vec::new();
    for (arch_idx, archetype) in w.components.tables.iter_mut().enumerate() {
        if touched_archs[arch_idx] == PageSelection::Skip {
            continue;
        }
        let start = pages.len();
        for table in archetype.live_pages_mut(touched_archs[arch_idx] == PageSelection::Active) {
            let first = cols.len();
            cols.extend(
                table
                    .cols
                    .data
                    .iter_mut()
                    .map(|col| SyncPtr(col as *mut Packed)),
            );
            pages.push(PageStorage {
                ids: &table.ids,
                active: &table.active,
                contention: &table.contention_mask,
                fragments: &table.fragments,
                cols: first..cols.len(),
            });
        }
        tables[arch_idx] = start..pages.len();
    }
    let resources = w
        .resources
        .iter_mut()
        .map(|(&key, slot)| (key, SyncPtr(slot as *mut ResourceSlot)))
        .collect();
    let sparse = w
        .sparse
        .sets
        .iter_mut()
        .map(|(&key, set)| (key, SyncPtr(&mut **set as *mut dyn TypeErasedSparse)))
        .collect();
    RegionStorage {
        registry: &w.registry,
        tables,
        pages,
        cols,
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
    validate_region_resources(dag_nodes, nodes, w)?;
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
                    .filter_map(|&pred| node_pos[pred].map(|p| dag_ids[p]))
                    .collect();
                let node_tick = base_tick + (slice.level - min_level) as u64;
                let id = dag.add_after(slice.name, JobPriority::Normal, &dep_ids, move |_| {
                    // SAFETY: `Schedule::compile` adds a directed dependency edge for every
                    // read-write or write-write conflict on Component, Resource, or SparseSet,
                    // and `ScopedJobGraph` establishes AcqRel happens-before synchronization
                    // across every edge before dispatching successors.
                    unsafe {
                        execute_timed_node(
                            storage_ref,
                            slice,
                            node_tick,
                            ctx,
                            Some(pool),
                            &times_ref[pos],
                        );
                    }
                });
                dag_ids.push(id);
            }
        })?;
    } else {
        for (pos, slice) in slices.into_iter().enumerate() {
            let node_tick = base_tick + (slice.level - min_level) as u64;
            // SAFETY: Executing sequentially in topological order guarantees exclusive access.
            unsafe {
                execute_timed_node(&storage, slice, node_tick, ctx, pool, &node_times[pos]);
            }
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

/// # Safety
/// Caller must ensure no concurrently running node conflicts with `slice.access`.
unsafe fn execute_timed_node(
    storage: &RegionStorage<'_>,
    slice: NodeSlice<'_>,
    node_tick: u64,
    ctx: SystemContext,
    pool: Option<&WorkerPool>,
    time_slot: &AtomicU64,
) {
    let t0 = std::time::Instant::now();
    unsafe {
        execute_node_disjoint(storage, slice, node_tick, ctx, pool);
    }
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    time_slot.store(u64::from(ms.to_bits()), Ordering::Relaxed);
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
    // SAFETY: node dependencies fence all column and singleton accesses. Filtering
    // finishes before the first writer borrows a sparse pool.
    let run = unsafe { views::Run::new(storage, &slice, tick, ctx) };
    let batches = unsafe { run.batches(slice.domain) };
    let count = batches.len();
    if let Some(pool) = pool
        && slice.access.res_writes.is_empty()
        && !slice.binding.writes_sparse
        && count > 1
        && batches.iter().map(|b| b.ids.len()).sum::<usize>() >= 256
    {
        let mut work: Vec<_> = batches
            .into_iter()
            .map(|batch| (batch, Commands::default()))
            .collect();
        let grain = count.div_ceil(pool.total_slots() * 4).max(1);
        pool.count_chunks_mut_with_priority(JobPriority::Normal, &mut work, grain, |tasks| {
            for (batch, commands) in tasks {
                // SAFETY: each table page occurs in exactly one batch. Sparse sets and
                // resources can only be read concurrently in this branch.
                unsafe { run.dispatch(batch, commands) };
            }
            0
        });
        for (_, mut cmd) in work {
            slice.commands.append(&mut cmd);
        }
    } else {
        for batch in batches {
            // SAFETY: one callback at a time, including sparse and resource writers.
            unsafe { run.dispatch(&batch, slice.commands) };
        }
    }
}

#[cfg(test)]
mod tests;
