//! Typed systems declare multi-component, resource, and sparse accesses through their
//! callback signature or `QueryBuilder`. Disjoint columns on the same archetype page run
//! concurrently across worker threads with per-page atomic `PageContentionMask` tracking.
//! Whole-world callbacks form exclusive barriers within their phase.

mod execute;
mod query;

pub use query::{Access, PageView, QueryBuilder};

use super::*;
use engine_core::system_graph::{AccessHistory, Dependencies, GraphNode, GraphSnapshot};
use query::{AccessDomain, for_rows};
use std::sync::OnceLock;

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

/// Named logical system group allowing independent plugins to order systems across
/// phases without sharing private [`SystemId`] handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SystemSet(pub &'static str);

/// Adaptive EMA admission gate deciding whether an independent wave / DAG region benefits
/// from `WorkerPool` dispatch vs inline execution on the calling thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct WaveCost {
    pub samples: u64,
    saving_ms: f32,
    overhead_ms: f32,
    pub workers: bool,
}

impl WaveCost {
    /// Returns `true` when dispatching onto `WorkerPool` is expected to beat inline execution.
    pub fn dispatch(&self, slots: usize) -> bool {
        if slots < 2 {
            return false;
        }
        // Measure startup and periodically re-sample after dropping inline.
        if self.samples < 3 || self.samples.is_multiple_of(64) {
            return true;
        }
        let margin = if self.workers { 0.8 } else { 1.2 };
        self.saving_ms > self.overhead_ms * margin
    }

    /// Record observed wall time and per-task execution times (in ms) to update the EMA gate.
    pub fn observe(
        &mut self,
        slots: usize,
        workers: bool,
        wall_ms: f32,
        times: impl Iterator<Item = f32>,
    ) {
        let (total, longest) = times.fold((0.0_f32, 0.0_f32), |(sum, m), t| (sum + t, m.max(t)));
        let span = longest.max(total / slots.max(1) as f32);
        let gain = (total - span).max(0.0);
        self.saving_ms = if self.samples == 0 {
            gain
        } else {
            0.75 * self.saving_ms + 0.25 * gain
        };
        if workers {
            let overhead = (wall_ms - span).max(0.0);
            // Recover quickly from initial worker wakeup or an OS scheduling spike.
            self.overhead_ms = if self.samples == 0 || overhead < self.overhead_ms {
                overhead
            } else {
                0.75 * self.overhead_ms + 0.25 * overhead
            };
        }
        self.samples += 1;
        self.workers = workers;
    }
}

type Exclusive = Box<dyn FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync>;
type Kernel = Box<dyn Fn(PageView<'_>, SystemContext, &mut Commands) + Send + Sync>;

enum Callback {
    Exclusive(Exclusive),
    Typed(Box<Access>, Kernel),
}

struct Node {
    name: Option<&'static str>,
    filter: RowFilter,
    phase: Phase,
    after: Vec<SystemId>,
    sets: Vec<SystemSet>,
    callback: Callback,
    commands: Commands,
    last_run_tick: u64,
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
pub(super) enum Region {
    Exclusive(usize),
    /// Maximal contiguous subgraph of `Callback::Typed` systems between Exclusive fences,
    /// in topological order. Executes wave-free via counter-driven `ScopedJobGraph`.
    TypedDag(Vec<usize>),
}
struct Plan {
    phases: [Waves; Phase::ALL.len()],
    regions: [Vec<Region>; Phase::ALL.len()],
    dependencies: Dependencies,
    levels: Vec<usize>,
}

#[derive(Default)]
pub struct Schedule {
    nodes: Vec<Node>,
    set_edges: Vec<(SystemSet, SystemSet)>,
    types: std::collections::HashMap<TypeId, &'static str>,
    plan: OnceLock<Result<Plan, String>>,
    region_costs: [Vec<WaveCost>; Phase::ALL.len()],
    commands: Commands,
}

impl Schedule {
    fn invalidate_plan(&mut self) {
        self.plan.take();
        for costs in &mut self.region_costs {
            costs.clear();
        }
    }

    fn register(&mut self, callback: Callback) -> SystemId {
        self.invalidate_plan();
        let id = SystemId(self.nodes.len());
        self.nodes.push(Node {
            name: None,
            filter: RowFilter::PhaseDefault,
            phase: Phase::default(),
            after: vec![],
            sets: vec![],
            callback,
            commands: Commands::default(),
            last_run_tick: 0,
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
        self.invalidate_plan();
        self.nodes[system.0].phase = phase;
    }

    pub fn after(&mut self, system: SystemId, dependency: SystemId) {
        self.invalidate_plan();
        self.nodes[system.0].after.push(dependency);
    }

    /// Assign `system` to a named [`SystemSet`] for decoupled cross-plugin ordering.
    pub fn in_set(&mut self, system: SystemId, set: SystemSet) {
        self.invalidate_plan();
        let sets = &mut self.nodes[system.0].sets;
        if !sets.contains(&set) {
            sets.push(set);
        }
    }

    /// Constrain every system in `before` to run strictly before every system in `after`
    /// within the same [`Phase`].
    pub fn order_sets(&mut self, before: SystemSet, after: SystemSet) {
        self.invalidate_plan();
        if before != after && !self.set_edges.contains(&(before, after)) {
            self.set_edges.push((before, after));
        }
    }

    pub fn has_phase(&self, phase: Phase) -> bool {
        self.nodes.iter().any(|n| n.phase == phase)
    }

    // Orient explicit `after` and `SystemSet` edges first, then orient data hazards
    // along that explicit order (breaking ties by registration order) so independent
    // plugins can order systems freely regardless of registration sequence.
    fn compile(nodes: &[Node], set_edges: &[(SystemSet, SystemSet)]) -> Result<Plan, String> {
        let mut deps = Dependencies::new(nodes.len());
        let mut fences: [AccessHistory; Phase::ALL.len()] = Default::default();
        for &(before, after) in set_edges {
            for (i, src) in nodes.iter().enumerate() {
                if !src.sets.contains(&before) {
                    continue;
                }
                for (j, dst) in nodes.iter().enumerate() {
                    if i == j || !dst.sets.contains(&after) {
                        continue;
                    }
                    if src.phase > dst.phase {
                        return Err(format!(
                            "ECS set ordering {:?} -> {:?} inverts phases {:?} -> {:?}",
                            before.0, after.0, src.phase, dst.phase
                        ));
                    }
                    if src.phase == dst.phase {
                        deps.add(i, j);
                    }
                }
            }
        }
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
        }
        let explicit_order = deps.order().map_err(|cycle| {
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
        let mut histories = std::collections::HashMap::<_, AccessHistory>::new();
        for &i in &explicit_order {
            let phase = nodes[i].phase as usize;
            fences[phase].access(
                &mut deps,
                i,
                matches!(nodes[i].callback, Callback::Exclusive(_)),
            );
            if let Callback::Typed(access, _) = &nodes[i].callback {
                for (key, domain, write) in access.accesses() {
                    histories
                        .entry((phase, domain, key))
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
        let mut regions: [Vec<Region>; Phase::ALL.len()] = Default::default();
        for (i, node) in nodes.iter().enumerate() {
            let waves = &mut phases[node.phase as usize];
            if levels[i] >= waves.len() {
                waves.resize_with(levels[i] + 1, Vec::new);
            }
            waves[levels[i]].push(i);
        }
        for &i in &order {
            let phase_regions = &mut regions[nodes[i].phase as usize];
            if matches!(nodes[i].callback, Callback::Exclusive(_)) {
                phase_regions.push(Region::Exclusive(i));
            } else if let Some(Region::TypedDag(dag_nodes)) = phase_regions.last_mut() {
                dag_nodes.push(i);
            } else {
                phase_regions.push(Region::TypedDag(vec![i]));
            }
        }
        Ok(Plan {
            phases,
            regions,
            dependencies: deps,
            levels,
        })
    }

    fn plan<'a>(
        cache: &'a OnceLock<Result<Plan, String>>,
        nodes: &[Node],
        set_edges: &[(SystemSet, SystemSet)],
    ) -> anyhow::Result<&'a Plan> {
        cache
            .get_or_init(|| Self::compile(nodes, set_edges))
            .as_ref()
            .map_err(|s| anyhow::anyhow!("{s}"))
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        Self::plan(&self.plan, &self.nodes, &self.set_edges).map(|_| ())
    }

    /// The same indices and waves used by execute(), including inferred hazards.
    pub fn describe(&self) -> anyhow::Result<GraphSnapshot> {
        let plan = Self::plan(&self.plan, &self.nodes, &self.set_edges)?;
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
                    for (key, domain, write) in a.accesses() {
                        let ty = self.types.get(&key).copied().unwrap_or("unknown");
                        let target = if write {
                            &mut node.writes
                        } else {
                            &mut node.reads
                        };
                        target.push(match domain {
                            AccessDomain::Resource => format!("Resource<{ty}>"),
                            AccessDomain::Sparse => format!("Sparse<{ty}>"),
                            AccessDomain::Component => ty.to_owned(),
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
        Self::plan(&self.plan, &self.nodes, &self.set_edges)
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
        access.validate();
        self.register(Callback::Typed(Box::new(access), kernel))
    }

    /// Register a general arbitrary-arity multi-component / resource / sparse page kernel.
    pub fn add_page_query(
        &mut self,
        builder: QueryBuilder,
        f: impl Fn(PageView<'_>, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        for (ty, name) in builder.names {
            self.types.insert(ty, name);
        }
        self.typed(builder.access, Box::new(f))
    }

    pub fn add_write<A: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.add_page_query(
            QueryBuilder::new().write::<A>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let a = page.write::<A>();
                for_rows(ids, active, |i, id| f(id, &mut a[i], ctx, cmd));
            },
        )
    }

    pub fn add_read<A: Component>(
        &mut self,
        f: impl Fn(EntityId, &A, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.add_page_query(QueryBuilder::new().read::<A>(), move |page, ctx, cmd| {
            let a = page.read::<A>();
            for_rows(page.ids, page.active, |i, id| f(id, &a[i], ctx, cmd));
        })
    }

    pub fn add_with<A: Component, B: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        self.add_page_query(
            QueryBuilder::new().write::<A>().read::<B>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let (b, a) = page.read_and_write::<B, A>();
                for_rows(ids, active, |i, id| f(id, &mut a[i], &b[i], ctx, cmd));
            },
        )
    }

    /// Parallel multi-component system mutating `&mut W` while reading `&R1` and `&R2`.
    pub fn add_write_with2<W: Component, R1: Component, R2: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut W, &R1, &R2, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert!(
            TypeId::of::<W>() != TypeId::of::<R1>()
                && TypeId::of::<W>() != TypeId::of::<R2>()
                && TypeId::of::<R1>() != TypeId::of::<R2>()
        );
        self.add_page_query(
            QueryBuilder::new().write::<W>().read::<R1>().read::<R2>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let (r1, r2, w) = page.read2_and_write::<R1, R2, W>();
                for_rows(ids, active, |i, id| {
                    f(id, &mut w[i], &r1[i], &r2[i], ctx, cmd)
                });
            },
        )
    }

    pub fn add_with_resource<A: Component, R: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.add_page_query(
            QueryBuilder::new().write::<A>().resource::<R>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let r = page.resource::<R>();
                let a = page.write::<A>();
                for_rows(ids, active, |i, id| f(id, &mut a[i], r, ctx, cmd));
            },
        )
    }

    pub fn add_resource_mut<R: Component>(
        &mut self,
        f: impl Fn(&mut R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.add_page_query(
            QueryBuilder::new().resource_mut::<R>(),
            move |mut page, ctx, cmd| {
                f(page.resource_mut::<R>(), ctx, cmd);
            },
        )
    }
}
