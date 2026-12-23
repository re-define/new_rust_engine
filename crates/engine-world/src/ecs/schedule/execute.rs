//! Parallel wave execution and per-page disjoint column borrowing for `Schedule`.

use super::{Access, Callback, Kernel, Node, PageView, Phase, Schedule};
use crate::{
    World,
    ecs::{Commands, SystemContext},
};
use engine_jobs::WorkerPool;
use std::sync::{Arc, atomic::Ordering};

struct Job<'a> {
    node_idx: usize,
    access: &'a Access,
    kernel: &'a Kernel,
    tables: Arc<[usize]>,
    domain: Option<crate::SimulationDomain>,
    last_run_tick: u64,
    batches: Vec<PageView<'a>>,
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
        let waves = &Self::plan(&self.plan, &self.nodes)?.phases[phase as usize];
        if waves.is_empty() {
            return Ok(());
        }
        for wave in waves {
            let node = &mut self.nodes[wave[0]];
            if let Callback::Exclusive(f) = &mut node.callback {
                f(w, ctx, &mut node.commands);
            } else if let Err(e) = run_wave(wave, &mut self.nodes, w, ctx, pool) {
                for n in &mut self.nodes {
                    n.commands.0.clear();
                }
                return Err(e);
            }
        }
        // Respect explicit ordering even if the dependency was registered
        // later. Each wave already uses stable system and page order.
        for &index in waves.iter().flatten() {
            self.commands.0.append(&mut self.nodes[index].commands.0);
        }
        self.commands.apply(w)
    }
}

fn run_wave(
    wave: &[usize],
    nodes: &mut [Node],
    w: &mut World,
    ctx: SystemContext,
    pool: Option<&WorkerPool>,
) -> anyhow::Result<()> {
    let mut jobs = Vec::with_capacity(wave.len());
    for (i, n) in nodes.iter_mut().enumerate() {
        if wave.get(jobs.len()) != Some(&i) {
            continue;
        }
        let Callback::Typed(access, kernel) = &n.callback else {
            unreachable!()
        };
        for &key in access.res_reads.iter().chain(&access.res_writes) {
            anyhow::ensure!(
                w.resources.contains_key(&key),
                "missing ECS resource for system {i}"
            );
        }
        let domain = n.domain();
        let last_run_tick = n.last_run_tick;
        jobs.push(Job {
            node_idx: i,
            access,
            kernel,
            commands: &mut n.commands,
            domain,
            last_run_tick,
            tables: access.tables(&w.components),
            batches: vec![],
        });
    }

    let tick = w.components.changes.advance();
    for job in &jobs {
        for &key in &job.access.writes {
            w.components.changes.write(key);
        }
    }

    // Singleton jobs (pure Resource / SparseSet systems with no component columns).
    for job in &mut jobs {
        if job.access.is_singleton_only() {
            job.batches.push(PageView {
                last_run_tick: job.last_run_tick,
                ..Default::default()
            });
        }
    }

    // Columnar per-page disjoint borrows across matching archetypes.
    let mut matching = vec![false; jobs.len()];
    for (arch_idx, archetype) in w.components.tables.iter_mut().enumerate() {
        if !jobs
            .iter()
            .any(|job| job.tables.binary_search(&arch_idx).is_ok())
        {
            continue;
        }
        for table in archetype.live_pages_mut() {
            let mut any_match = false;
            for (job, hit) in jobs.iter_mut().zip(&mut matching) {
                let mut ok = job.tables.binary_search(&arch_idx).is_ok()
                    && job.domain.is_none_or(|d| table.active.get(d).any());
                if ok && (!job.access.changed.is_empty() || !job.access.added.is_empty()) {
                    let since = job.last_run_tick;
                    ok = job
                        .access
                        .changed
                        .iter()
                        .all(|&ty| table.cols.get(ty).is_some_and(|col| col.last > since))
                        && job
                            .access
                            .added
                            .iter()
                            .all(|&ty| table.cols.get(ty).is_some_and(|col| col.last > since));
                }
                *hit = ok;
                if *hit {
                    any_match = true;
                    job.batches.push(PageView {
                        ids: &table.ids,
                        active: job.domain.map(|d| table.active.get(d)),
                        contention: Some(&table.contention_mask),
                        fragments: Some(&table.fragments),
                        last_run_tick: job.last_run_tick,
                        ..Default::default()
                    });
                }
            }
            if !any_match {
                continue;
            }
            for (ty, col) in table.cols.iter_mut() {
                // `compile()` guarantees at most one job in the wave writes `ty`.
                if let Some(writer_idx) = jobs.iter().position(|j| j.access.writes.contains(&ty)) {
                    if matching[writer_idx] {
                        if let Some(domain) = jobs[writer_idx].domain {
                            col.write_active(tick, table.active.get(domain));
                        } else {
                            col.write_all(tick);
                        }
                        let batch = jobs[writer_idx].batches.last_mut().unwrap();
                        batch.ticks.push((ty, col.ticks.as_slice()));
                        batch.writes.push((ty, &mut *col.data));
                    }
                } else {
                    for (job, &hit) in jobs.iter_mut().zip(&matching) {
                        if hit && job.access.reads.contains(&ty) {
                            let batch = job.batches.last_mut().unwrap();
                            batch.ticks.push((ty, col.ticks.as_slice()));
                            batch.reads.push((ty, &*col.data));
                        }
                    }
                }
            }
        }
    }

    // Bind Resources (mutable singleton or shared read across all matching batches),
    // stamping `slot.ticks.changed = tick` on mutable resource accesses.
    for (&ty, slot) in w.resources.iter_mut() {
        if let Some(job) = jobs.iter_mut().find(|j| j.access.res_writes.contains(&ty)) {
            slot.ticks.changed = tick;
            if let Some(batch) = job.batches.first_mut() {
                batch.res_writes.push((ty, &mut *slot.value));
            }
        } else {
            for job in jobs.iter_mut().filter(|j| j.access.res_reads.contains(&ty)) {
                for b in &mut job.batches {
                    b.res_reads.push((ty, &*slot.value));
                }
            }
        }
    }

    // Bind SparseSets (shared read across all matching batches).
    for (&ty, s) in &w.sparse.sets {
        for job in jobs
            .iter_mut()
            .filter(|j| j.access.sparse_reads.contains(&ty))
        {
            for b in &mut job.batches {
                b.sparse_reads.push((ty, &**s));
            }
        }
    }

    // Every page is a disjoint borrow, including pages of one large system.
    // Merge command buffers in original system/page order regardless of work stealing.
    let count: usize = jobs.iter().map(|j| j.batches.len()).sum();
    let total_rows: usize = jobs
        .iter()
        .flat_map(|j| &j.batches)
        .map(|b| b.ids.len())
        .sum();

    let executed_nodes: Vec<usize> = jobs.iter().map(|j| j.node_idx).collect();

    if let Some(pool) = pool
        && count > 1
        && total_rows >= 256
    {
        let mut work = Vec::with_capacity(count);
        for (i, job) in jobs.iter_mut().enumerate() {
            let slot_bit = 1u64 << (i % 64);
            for batch in job.batches.drain(..) {
                work.push((i, slot_bit, job.kernel, batch, Commands::default()));
            }
        }
        let grain = count.div_ceil(pool.total_slots() * 4).max(1);
        pool.count_chunks_mut_with_priority(
            engine_jobs::JobPriority::High,
            &mut work,
            grain,
            |tasks| {
                for (_, slot_bit, kernel, batch, commands) in tasks {
                    let page = std::mem::take(batch);
                    let mask = page.contention;
                    if let Some(m) = mask {
                        m.fetch_or(*slot_bit, Ordering::Relaxed);
                    }
                    kernel(page, ctx, commands);
                    if let Some(m) = mask {
                        m.fetch_and(!*slot_bit, Ordering::Relaxed);
                    }
                }
                0
            },
        );
        for (i, _, _, _, mut cmd) in work {
            jobs[i].commands.0.append(&mut cmd.0);
        }
    } else {
        for (i, job) in jobs.into_iter().enumerate() {
            let slot_bit = 1u64 << (i % 64);
            for batch in job.batches {
                let mask = batch.contention;
                if let Some(m) = mask {
                    m.fetch_or(slot_bit, Ordering::Relaxed);
                }
                (job.kernel)(batch, ctx, job.commands);
                if let Some(m) = mask {
                    m.fetch_and(!slot_bit, Ordering::Relaxed);
                }
            }
        }
    }
    for node_idx in executed_nodes {
        nodes[node_idx].last_run_tick = tick;
    }
    Ok(())
}
