//! Typed systems declare their accesses through their callback signature.
//! Whole-world callbacks form exclusive barriers within their phase.
use super::{
    archetype::{Column, values, values_mut},
    *,
};
use engine_core::system_graph::{AccessHistory, Dependencies, GraphNode, GraphSnapshot};
use engine_jobs::WorkerPool;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    PostPhysics,
    PreStreaming,
    StreamingCommit,
    #[default]
    PreSimulation,
    FixedSimulation,
    /// Current collision edits are visible. Write character intent here.
    PreMovement,
    Animation,
    LateTransform,
    RenderExtraction,
    EndFrame,
}
impl Phase {
    pub const ALL: [Self; 10] = [
        Self::PostPhysics,
        Self::PreStreaming,
        Self::StreamingCommit,
        Self::PreSimulation,
        Self::FixedSimulation,
        Self::PreMovement,
        Self::Animation,
        Self::LateTransform,
        Self::RenderExtraction,
        Self::EndFrame,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemId(usize);

type Exclusive = Box<dyn FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync>;
type Kernel = Box<dyn Fn(Batch<'_>, SystemContext, &mut Commands) + Send + Sync>;
type Resource = dyn Any + Send + Sync;
#[derive(Default)]
struct Batch<'a> {
    ids: &'a [EntityId],
    active: Option<&'a pages::RowMask>,
    read: Option<&'a dyn Column>,
    write: Option<&'a mut dyn Column>,
    resource: Option<&'a Resource>,
    resource_mut: Option<&'a mut Resource>,
}
#[derive(Clone, Copy, Default)]
struct Access {
    read: Option<TypeId>,
    write: Option<TypeId>,
    resource: Option<TypeId>,
    resource_mut: Option<TypeId>,
}
impl Access {
    fn accesses(self) -> impl Iterator<Item = (TypeId, bool, bool)> {
        [
            (self.read, false, false),
            (self.write, false, true),
            (self.resource, true, false),
            (self.resource_mut, true, true),
        ]
        .into_iter()
        .filter_map(|(ty, shared, write)| ty.map(|key| (key, shared, write)))
    }
    fn tables(self, c: &Components) -> Arc<[usize]> {
        match (self.write, self.read) {
            (Some(a), Some(b)) => c.plan(&[a, b]),
            (Some(a), _) | (_, Some(a)) => c.plan(&[a]),
            _ => Arc::default(),
        }
    }
}

struct Job<'a> {
    access: Access,
    kernel: &'a Kernel,
    tables: Arc<[usize]>,
    domain: Option<crate::SimulationDomain>,
    batches: Vec<Batch<'a>>,
    commands: &'a mut Commands,
}
enum Callback {
    Exclusive(Exclusive),
    Typed(Access, Kernel),
}
struct Node {
    name: Option<&'static str>,
    filter: RowFilter,
    phase: Phase,
    after: Vec<SystemId>,
    callback: Callback,
    commands: Commands,
}
#[derive(Clone, Copy)]
enum RowFilter {
    PhaseDefault,
    Resident,
    Domain(crate::SimulationDomain),
}
impl Node {
    fn domain(&self) -> Option<crate::SimulationDomain> {
        use crate::SimulationDomain as D;
        match self.filter {
            RowFilter::Resident => None,
            RowFilter::Domain(d) => Some(d),
            RowFilter::PhaseDefault => match self.phase {
                Phase::PreMovement => Some(D::Mover),
                Phase::Animation => Some(D::Animation),
                Phase::PreSimulation | Phase::FixedSimulation => Some(D::Any),
                _ => None,
            },
        }
    }
}
type Waves = Vec<Vec<usize>>;
struct Plan {
    phases: [Waves; Phase::ALL.len()],
    dependencies: Dependencies,
    levels: Vec<usize>,
}
#[derive(Default)]
pub struct Schedule {
    nodes: Vec<Node>,
    types: std::collections::HashMap<TypeId, &'static str>,
    plan: OnceLock<Result<Plan, String>>,
    commands: Commands,
}

impl Schedule {
    fn remember<T: 'static>(&mut self) {
        self.types
            .insert(TypeId::of::<T>(), std::any::type_name::<T>());
    }
    fn register(&mut self, callback: Callback) -> SystemId {
        self.plan.take();
        let id = SystemId(self.nodes.len());
        self.nodes.push(Node {
            name: None,
            filter: RowFilter::PhaseDefault,
            phase: Phase::default(),
            after: vec![],
            callback,
            commands: Commands::default(),
        });
        id
    }
    /// Simulation phases default to active rows. Residency and rendering
    /// phases see all rows. Structural queries on World are always unfiltered.
    pub fn set_active_only(&mut self, system: SystemId, active: bool) {
        self.nodes[system.0].filter = if active {
            RowFilter::Domain(crate::SimulationDomain::Any)
        } else {
            RowFilter::Resident
        };
    }
    pub fn set_domain(&mut self, system: SystemId, domain: crate::SimulationDomain) {
        self.nodes[system.0].filter = RowFilter::Domain(domain);
    }
    pub fn set_name(&mut self, system: SystemId, name: &'static str) {
        self.nodes[system.0].name = Some(name);
    }
    pub fn set_phase(&mut self, system: SystemId, phase: Phase) {
        self.plan.take();
        self.nodes[system.0].phase = phase;
    }
    pub fn after(&mut self, system: SystemId, dependency: SystemId) {
        self.plan.take();
        self.nodes[system.0].after.push(dependency);
    }
    pub fn has_phase(&self, phase: Phase) -> bool {
        self.nodes.iter().any(|n| n.phase == phase)
    }
    // Orient conflicts in registration order. Additional dependencies may reorder
    // independent nodes but cannot reverse a hazard or a phase boundary.
    fn compile(nodes: &[Node]) -> Result<Plan, String> {
        let mut deps = Dependencies::new(nodes.len());
        let mut fences: [AccessHistory; Phase::ALL.len()] = Default::default();
        let mut histories = std::collections::HashMap::<_, AccessHistory>::new();
        for (i, n) in nodes.iter().enumerate() {
            for &SystemId(j) in &n.after {
                let Some(prev) = nodes.get(j) else {
                    return Err(format!("unknown ECS system {j}"));
                };
                if prev.phase > n.phase {
                    return Err(format!(
                        "ECS system {i} depends on later phase {:?}",
                        prev.phase
                    ));
                }
                if prev.phase == n.phase {
                    deps.add(j, i);
                }
            }
            let phase = n.phase as usize;
            fences[phase].access(&mut deps, i, matches!(n.callback, Callback::Exclusive(_)));
            if let Callback::Typed(access, _) = &n.callback {
                for (key, resource, write) in access.accesses() {
                    histories
                        .entry((phase, resource, key))
                        .or_default()
                        .access(&mut deps, i, write);
                }
            }
        }
        let order = deps.order().map_err(|cycle| {
            let path = cycle
                .iter()
                .map(|&i| {
                    nodes[i]
                        .name
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("system {i}"))
                })
                .collect::<Vec<_>>();
            format!(
                "ECS dependency cycle in {:?} {}",
                nodes[cycle[0]].phase,
                path.join(" -> ")
            )
        })?;
        let levels = deps.levels(&order);
        let mut phases: [Waves; Phase::ALL.len()] = Default::default();
        for (i, node) in nodes.iter().enumerate() {
            let waves = &mut phases[node.phase as usize];
            if levels[i] >= waves.len() {
                waves.resize_with(levels[i] + 1, Vec::new);
            }
            waves[levels[i]].push(i);
        }
        Ok(Plan {
            phases,
            dependencies: deps,
            levels,
        })
    }
    fn plan<'a>(
        cache: &'a OnceLock<Result<Plan, String>>,
        nodes: &[Node],
    ) -> anyhow::Result<&'a Plan> {
        cache
            .get_or_init(|| Self::compile(nodes))
            .as_ref()
            .map_err(|s| anyhow::anyhow!("{s}"))
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        Self::plan(&self.plan, &self.nodes).map(|_| ())
    }
    /// The same indices and waves used by execute(), including inferred hazards.
    pub fn describe(&self) -> anyhow::Result<GraphSnapshot> {
        let plan = Self::plan(&self.plan, &self.nodes)?;
        let mut graph = GraphSnapshot::default();
        for (i, n) in self.nodes.iter().enumerate() {
            let mut node = GraphNode {
                name: n
                    .name
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("ECS {i}")),
                group: format!("{:?}", n.phase),
                level: plan.levels[i],
                ..Default::default()
            };
            match &n.callback {
                Callback::Exclusive(_) => {
                    node.detail = "Exclusive".into();
                    node.queue = "GameThread".into();
                    node.writes.push("World".into());
                }
                Callback::Typed(a, _) => {
                    node.detail = match n.domain() {
                        None => "Resident".into(),
                        Some(crate::SimulationDomain::Any) => "Active".into(),
                        Some(domain) => format!("Active {domain:?}"),
                    };
                    node.queue = "ComponentJobs".into();
                    for (key, resource, write) in a.accesses() {
                        let ty = self.types[&key];
                        let target = if write {
                            &mut node.writes
                        } else {
                            &mut node.reads
                        };
                        target.push(if resource {
                            format!("Resource<{ty}>")
                        } else {
                            ty.to_owned()
                        });
                    }
                }
            }
            graph.nodes.push(node);
            for &j in plan.dependencies.predecessors(i) {
                let source = &graph.nodes[j];
                let current = &graph.nodes[i];
                let keys = source
                    .writes
                    .iter()
                    .filter(|k| current.writes.contains(k) || current.reads.contains(k))
                    .chain(source.reads.iter().filter(|k| current.writes.contains(k)))
                    .cloned()
                    .collect::<Vec<_>>();
                let why = if !keys.is_empty() {
                    keys.join(", ")
                } else if n.after.contains(&SystemId(j)) {
                    "after".into()
                } else {
                    "exclusive".into()
                };
                graph.link(j, i, why);
            }
            for &SystemId(j) in &n.after {
                if self.nodes[j].phase != n.phase {
                    graph.link(j, i, "after");
                }
            }
        }
        Ok(graph)
    }
    pub fn stage_count(&self) -> usize {
        Self::plan(&self.plan, &self.nodes)
            .expect("invalid ECS schedule")
            .phases
            .iter()
            .map(Vec::len)
            .sum()
    }
    pub fn add(
        &mut self,
        system: impl FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.register(Callback::Exclusive(Box::new(system)))
    }
    fn typed(&mut self, access: Access, kernel: Kernel) -> SystemId {
        self.register(Callback::Typed(access, kernel))
    }
    pub fn add_write<A: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.remember::<A>();
        self.typed(
            Access {
                write: Some(TypeId::of::<A>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd| {
                let a = values_mut::<A>(b.write.unwrap());
                for_rows(b.ids, b.active, |i, id| f(id, &mut a[i], ctx, cmd));
            }),
        )
    }
    pub fn add_read<A: Component>(
        &mut self,
        f: impl Fn(EntityId, &A, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.remember::<A>();
        self.typed(
            Access {
                read: Some(TypeId::of::<A>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd| {
                let a = values::<A>(b.read.unwrap());
                for_rows(b.ids, b.active, |i, id| f(id, &a[i], ctx, cmd));
            }),
        )
    }
    pub fn add_with<A: Component, B: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        self.remember::<A>();
        self.remember::<B>();
        self.typed(
            Access {
                write: Some(TypeId::of::<A>()),
                read: Some(TypeId::of::<B>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd| {
                let a = values_mut::<A>(b.write.unwrap());
                let read = values::<B>(b.read.unwrap());
                for_rows(b.ids, b.active, |i, id| {
                    f(id, &mut a[i], &read[i], ctx, cmd)
                });
            }),
        )
    }
    pub fn add_with_resource<A: Component, R: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.remember::<A>();
        self.remember::<R>();
        self.typed(
            Access {
                write: Some(TypeId::of::<A>()),
                resource: Some(TypeId::of::<R>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd| {
                let a = values_mut::<A>(b.write.unwrap());
                let r = b.resource.unwrap().downcast_ref::<R>().unwrap();
                for_rows(b.ids, b.active, |i, id| f(id, &mut a[i], r, ctx, cmd));
            }),
        )
    }
    pub fn add_resource_mut<R: Component>(
        &mut self,
        f: impl Fn(&mut R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.remember::<R>();
        self.typed(
            Access {
                resource_mut: Some(TypeId::of::<R>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd| {
                f(
                    b.resource_mut.unwrap().downcast_mut::<R>().unwrap(),
                    ctx,
                    cmd,
                );
            }),
        )
    }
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
        if let Some(key) = access.resource.or(access.resource_mut) {
            anyhow::ensure!(
                w.resources.contains_key(&key),
                "missing ECS resource for system {i}"
            );
        }
        let domain = n.domain();
        jobs.push(Job {
            access: *access,
            kernel,
            commands: &mut n.commands,
            domain,
            tables: access.tables(&w.components),
            batches: vec![],
        });
    }
    let tick = w.components.changes.advance();
    for key in jobs.iter().filter_map(|j| j.access.write) {
        w.components.changes.write(key);
    }
    let mut matching = vec![false; jobs.len()];
    for (i, archetype) in w.components.tables.iter_mut().enumerate() {
        if !jobs.iter().any(|job| job.tables.binary_search(&i).is_ok()) {
            continue;
        }
        for table in archetype.live_pages_mut() {
            for (job, hit) in jobs.iter_mut().zip(&mut matching) {
                *hit = job.tables.binary_search(&i).is_ok()
                    && job.domain.is_none_or(|d| table.active.get(d).any());
                if *hit {
                    job.batches.push(Batch {
                        ids: &table.ids,
                        active: job.domain.map(|d| table.active.get(d)),
                        ..Default::default()
                    });
                }
            }
            if !matching.contains(&true) {
                continue;
            }
            for (ty, col) in table.cols.iter_mut() {
                if let Some(i) = jobs.iter().position(|j| j.access.write == Some(ty)) {
                    if matching[i] {
                        if let Some(domain) = jobs[i].domain {
                            col.write_active(tick, table.active.get(domain));
                        } else {
                            col.write_all(tick);
                        }
                        jobs[i].batches.last_mut().unwrap().write = Some(&mut *col.data);
                    }
                } else {
                    for (job, &hit) in jobs.iter_mut().zip(&matching) {
                        if hit && job.access.read == Some(ty) {
                            job.batches.last_mut().unwrap().read = Some(&*col.data);
                        }
                    }
                }
            }
        }
    }
    for (&ty, r) in &mut w.resources {
        if let Some(job) = jobs.iter_mut().find(|j| j.access.resource_mut == Some(ty)) {
            job.batches.push(Batch {
                resource_mut: Some(&mut **r),
                ..Default::default()
            });
        } else {
            for j in jobs.iter_mut().filter(|j| j.access.resource == Some(ty)) {
                for b in &mut j.batches {
                    b.resource = Some(&**r);
                }
            }
        }
    }
    // Every page is a disjoint borrow, including pages of one large system.
    // Merge command buffers in original system/page order regardless of work stealing.
    let count: usize = jobs.iter().map(|j| j.batches.len()).sum();
    if let Some(pool) = pool
        && count > 1
        && jobs
            .iter()
            .flat_map(|j| &j.batches)
            .map(|b| b.ids.len())
            .sum::<usize>()
            >= 256
    {
        let mut work = Vec::with_capacity(count);
        for (i, job) in jobs.iter_mut().enumerate() {
            for batch in job.batches.drain(..) {
                work.push((i, job.kernel, batch, Commands::default()));
            }
        }
        let grain = count.div_ceil(pool.total_slots() * 4).max(1);
        pool.count_chunks_mut(&mut work, grain, |tasks| {
            for (_, kernel, batch, commands) in tasks {
                kernel(std::mem::take(batch), ctx, commands);
            }
            0
        });
        for (i, _, _, mut cmd) in work {
            jobs[i].commands.0.append(&mut cmd.0);
        }
    } else {
        for job in jobs {
            for batch in job.batches {
                (job.kernel)(batch, ctx, job.commands);
            }
        }
    }
    Ok(())
}

fn for_rows(ids: &[EntityId], active: Option<&pages::RowMask>, mut f: impl FnMut(usize, EntityId)) {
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
