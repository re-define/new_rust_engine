//! Typed systems declare their accesses through their callback signature.
//! Whole-world callbacks form exclusive barriers within their phase.
use super::{
    archetype::{Column, values, values_mut},
    *,
};
use engine_core::system_graph::{Dependencies, GraphNode, GraphSnapshot};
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
    Animation,
    LateTransform,
    RenderExtraction,
    EndFrame,
}
impl Phase {
    pub const ALL: [Self; 9] = [
        Self::PostPhysics,
        Self::PreStreaming,
        Self::StreamingCommit,
        Self::PreSimulation,
        Self::FixedSimulation,
        Self::Animation,
        Self::LateTransform,
        Self::RenderExtraction,
        Self::EndFrame,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemId(usize);

type Exclusive = Box<dyn FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync>;
type Kernel =
    Box<dyn Fn(Batch<'_>, SystemContext, &mut Commands, Option<&WorkerPool>) + Send + Sync>;
type Resource = dyn Any + Send + Sync;
#[derive(Default)]
struct Batch<'a> {
    ids: &'a [EntityId],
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
    fn conflicts(self, b: Self) -> bool {
        self.write.is_some() && (self.write == b.write || self.write == b.read)
            || b.write.is_some() && b.write == self.read
            || self.resource_mut.is_some()
                && (self.resource_mut == b.resource || self.resource_mut == b.resource_mut)
            || b.resource_mut.is_some() && b.resource_mut == self.resource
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
    batches: Vec<Batch<'a>>,
    commands: &'a mut Commands,
}
enum Callback {
    Exclusive(Exclusive),
    Typed(Access, Kernel),
}
struct Node {
    name: Option<&'static str>,
    phase: Phase,
    after: Vec<SystemId>,
    callback: Callback,
    commands: Commands,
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
    plan: OnceLock<Result<Plan, String>>,
    commands: Commands,
}

impl Schedule {
    fn register(&mut self, callback: Callback) -> SystemId {
        self.plan.take();
        let id = SystemId(self.nodes.len());
        self.nodes.push(Node {
            name: None,
            phase: Phase::default(),
            after: vec![],
            callback,
            commands: Commands::default(),
        });
        id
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
            for (j, prev) in nodes[..i].iter().enumerate() {
                if n.phase == prev.phase
                    && match (&prev.callback, &n.callback) {
                        (Callback::Typed(a, _), Callback::Typed(b, _)) => a.conflicts(*b),
                        _ => true,
                    }
                {
                    deps.add(j, i);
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
            graph.nodes.push(GraphNode {
                name: n
                    .name
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("ECS {i}")),
                group: format!("{:?}", n.phase),
                level: plan.levels[i],
                detail: match n.callback {
                    Callback::Exclusive(_) => "Exclusive",
                    Callback::Typed(..) => "Typed",
                }
                .to_owned(),
                ..Default::default()
            });
            for &j in plan.dependencies.predecessors(i) {
                graph.link(
                    j,
                    i,
                    if n.after.contains(&SystemId(j)) {
                        "after"
                    } else {
                        "access"
                    },
                );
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
        self.typed(
            Access {
                write: Some(TypeId::of::<A>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd, pool| {
                write_rows(
                    b.ids,
                    values_mut(b.write.unwrap()),
                    cmd,
                    pool,
                    |id, a, cmd| f(id, a, ctx, cmd),
                );
            }),
        )
    }
    pub fn add_read<A: Component>(
        &mut self,
        f: impl Fn(EntityId, &A, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.typed(
            Access {
                read: Some(TypeId::of::<A>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd, pool| {
                let rows = values::<A>(b.read.unwrap());
                chunks(
                    b.ids.chunks(GRAIN).zip(rows.chunks(GRAIN)),
                    cmd,
                    pool,
                    |(ids, vs), cmd| {
                        for (&id, v) in ids.iter().zip(vs) {
                            f(id, v, ctx, cmd);
                        }
                    },
                );
            }),
        )
    }
    pub fn add_with<A: Component, B: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        self.typed(
            Access {
                write: Some(TypeId::of::<A>()),
                read: Some(TypeId::of::<B>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd, pool| {
                let a = values_mut::<A>(b.write.unwrap());
                let vs = values::<B>(b.read.unwrap());
                chunks(
                    b.ids
                        .chunks(GRAIN)
                        .zip(a.chunks_mut(GRAIN))
                        .zip(vs.chunks(GRAIN)),
                    cmd,
                    pool,
                    |((ids, a), vs), cmd| {
                        for ((&id, x), v) in ids.iter().zip(a).zip(vs) {
                            f(id, x, v, ctx, cmd);
                        }
                    },
                );
            }),
        )
    }
    pub fn add_with_resource<A: Component, R: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.typed(
            Access {
                write: Some(TypeId::of::<A>()),
                resource: Some(TypeId::of::<R>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd, pool| {
                let r = b.resource.unwrap().downcast_ref::<R>().unwrap();
                write_rows(
                    b.ids,
                    values_mut(b.write.unwrap()),
                    cmd,
                    pool,
                    |id, a, cmd| f(id, a, r, ctx, cmd),
                );
            }),
        )
    }
    pub fn add_resource_mut<R: Component>(
        &mut self,
        f: impl Fn(&mut R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.typed(
            Access {
                resource_mut: Some(TypeId::of::<R>()),
                ..Default::default()
            },
            Box::new(move |b, ctx, cmd, _| {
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
        for n in &mut self.nodes {
            if n.phase == phase {
                self.commands.0.append(&mut n.commands.0);
            }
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
        jobs.push(Job {
            access: *access,
            kernel,
            commands: &mut n.commands,
            tables: access.tables(&w.components),
            batches: vec![],
        });
    }
    let tick = w.components.changes.advance();
    let mut matching = vec![false; jobs.len()];
    for (i, table) in w.components.tables.iter_mut().enumerate() {
        if table.ids.is_empty() {
            continue;
        }
        for (job, hit) in jobs.iter_mut().zip(&mut matching) {
            *hit = job.tables.binary_search(&i).is_ok();
            if *hit {
                job.batches.push(Batch {
                    ids: &table.ids,
                    ..Default::default()
                });
            }
        }
        if !matching.contains(&true) {
            continue;
        }
        for (&ty, col) in &mut table.cols {
            if let Some(i) = jobs.iter().position(|j| j.access.write == Some(ty)) {
                if matching[i] {
                    col.write_all(tick);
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
    let run = |slice: &mut [Job<'_>]| {
        for job in slice {
            for batch in job.batches.drain(..) {
                (job.kernel)(batch, ctx, job.commands, pool);
            }
        }
        0
    };
    if let Some(pool) = pool
        && jobs.iter().filter(|j| !j.batches.is_empty()).count() > 1
        && jobs
            .iter()
            .flat_map(|j| &j.batches)
            .map(|b| b.ids.len())
            .sum::<usize>()
            >= GRAIN
    {
        pool.count_chunks_mut(&mut jobs, 1, run);
    } else {
        run(&mut jobs);
    }
    Ok(())
}

const GRAIN: usize = 256;
fn write_rows<A: Component>(
    ids: &[EntityId],
    rows: &mut [A],
    cmd: &mut Commands,
    pool: Option<&WorkerPool>,
    f: impl Fn(EntityId, &mut A, &mut Commands) + Sync,
) {
    chunks(
        ids.chunks(GRAIN).zip(rows.chunks_mut(GRAIN)),
        cmd,
        pool,
        |(ids, rows), cmd| {
            for (&id, a) in ids.iter().zip(rows) {
                f(id, a, cmd);
            }
        },
    )
}
fn chunks<T: Send>(
    parts: impl ExactSizeIterator<Item = T>,
    cmd: &mut Commands,
    pool: Option<&WorkerPool>,
    f: impl Fn(T, &mut Commands) + Sync,
) {
    if let Some(pool) = pool
        && parts.len() > 1
    {
        let mut jobs: Vec<_> = parts
            .map(|part| (Some(part), Commands::default()))
            .collect();
        pool.count_chunks_mut(&mut jobs, 1, |jobs| {
            for (part, cmd) in jobs {
                f(part.take().unwrap(), cmd);
            }
            0
        });
        for (_, mut local) in jobs {
            cmd.0.append(&mut local.0);
        }
    } else {
        for part in parts {
            f(part, cmd);
        }
    }
}
