//! Typed systems declare multi-component, resource, and sparse accesses through their
//! callback signature or `QueryBuilder`. Disjoint columns on the same archetype page run
//! concurrently across worker threads with per-page atomic `PageContentionMask` tracking.
//! Whole-world callbacks form exclusive barriers within their phase.

use super::{
    archetype::{Column, values, values_mut},
    sparse::{SparseSet, TypeErasedSparse},
    *,
};
use engine_core::system_graph::{AccessHistory, Dependencies, GraphNode, GraphSnapshot};
use engine_jobs::WorkerPool;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AccessDomain {
    Component,
    Resource,
    Sparse,
}

type Exclusive = Box<dyn FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync>;
type Kernel = Box<dyn Fn(PageView<'_>, SystemContext, &mut Commands) + Send + Sync>;
type Resource = dyn Any + Send + Sync;

/// Per-page typed borrow view passed into parallel `Schedule` kernels.
#[derive(Default)]
pub struct PageView<'a> {
    ids: &'a [EntityId],
    active: Option<&'a pages::RowMask>,
    contention: Option<&'a AtomicU64>,
    fragments: Option<&'a HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
    reads: Vec<(TypeId, &'a dyn Column)>,
    writes: Vec<(TypeId, &'a mut dyn Column)>,
    res_reads: Vec<(TypeId, &'a Resource)>,
    res_writes: Vec<(TypeId, &'a mut Resource)>,
    sparse_reads: Vec<(TypeId, &'a dyn TypeErasedSparse)>,
    sparse_writes: Vec<(TypeId, &'a mut dyn TypeErasedSparse)>,
}

impl<'a> PageView<'a> {
    #[inline]
    pub fn ids(&self) -> &'a [EntityId] {
        self.ids
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Snapshot of the page's live `AtomicU64` contention bitmask.
    #[inline]
    pub fn contention_mask(&self) -> u64 {
        self.contention.map_or(0, |m| m.load(Ordering::Relaxed))
    }

    /// Read a per-page `ChunkFragment` attached to this archetype page.
    pub fn page_fragment<F: Component>(&self) -> Option<&'a F> {
        self.fragments?.get(&TypeId::of::<F>())?.downcast_ref::<F>()
    }

    #[inline]
    pub fn for_each_active(&self, f: impl FnMut(usize, EntityId)) {
        for_rows(self.ids, self.active, f);
    }

    #[inline]
    pub fn read<T: Component>(&self) -> &[T] {
        let ty = TypeId::of::<T>();
        let col = self
            .reads
            .iter()
            .find_map(|&(k, c)| (k == ty).then_some(c))
            .expect("component not declared in QueryBuilder::read");
        values::<T>(col).as_slice()
    }

    #[inline]
    pub fn write<T: Component>(&mut self) -> &mut [T] {
        let ty = TypeId::of::<T>();
        let col = self
            .writes
            .iter_mut()
            .find_map(|(k, c)| (*k == ty).then_some(&mut **c))
            .expect("component not declared in QueryBuilder::write");
        values_mut::<T>(col).as_mut_slice()
    }

    /// Borrow two distinct mutable component columns from this page simultaneously.
    pub fn write2<A: Component, B: Component>(&mut self) -> (&mut [A], &mut [B]) {
        let ta = TypeId::of::<A>();
        let tb = TypeId::of::<B>();
        assert_ne!(ta, tb, "write2 requires distinct component types");
        let ia = self
            .writes
            .iter()
            .position(|(k, _)| *k == ta)
            .expect("component A not declared in QueryBuilder::write");
        let ib = self
            .writes
            .iter()
            .position(|(k, _)| *k == tb)
            .expect("component B not declared in QueryBuilder::write");
        let [a, b] = self.writes.get_disjoint_mut([ia, ib]).unwrap();
        (
            values_mut::<A>(&mut *a.1).as_mut_slice(),
            values_mut::<B>(&mut *b.1).as_mut_slice(),
        )
    }

    /// Borrow three distinct mutable component columns from this page simultaneously.
    pub fn write3<A: Component, B: Component, C: Component>(
        &mut self,
    ) -> (&mut [A], &mut [B], &mut [C]) {
        let ta = TypeId::of::<A>();
        let tb = TypeId::of::<B>();
        let tc = TypeId::of::<C>();
        assert!(
            ta != tb && ta != tc && tb != tc,
            "write3 requires distinct component types"
        );
        let ia = self
            .writes
            .iter()
            .position(|(k, _)| *k == ta)
            .expect("component A not declared in QueryBuilder::write");
        let ib = self
            .writes
            .iter()
            .position(|(k, _)| *k == tb)
            .expect("component B not declared in QueryBuilder::write");
        let ic = self
            .writes
            .iter()
            .position(|(k, _)| *k == tc)
            .expect("component C not declared in QueryBuilder::write");
        let [a, b, c] = self.writes.get_disjoint_mut([ia, ib, ic]).unwrap();
        (
            values_mut::<A>(&mut *a.1).as_mut_slice(),
            values_mut::<B>(&mut *b.1).as_mut_slice(),
            values_mut::<C>(&mut *c.1).as_mut_slice(),
        )
    }

    /// Split borrows into `(reads_ref, writes_mut)` cleanly when combining read & write columns.
    pub fn read_and_write<R: Component, W: Component>(&mut self) -> (&[R], &mut [W]) {
        let tr = TypeId::of::<R>();
        let tw = TypeId::of::<W>();
        let r = self
            .reads
            .iter()
            .find_map(|&(k, c)| (k == tr).then_some(c))
            .expect("component R not declared in QueryBuilder::read");
        let w = self
            .writes
            .iter_mut()
            .find_map(|(k, c)| (*k == tw).then_some(&mut **c))
            .expect("component W not declared in QueryBuilder::write");
        (values::<R>(r).as_slice(), values_mut::<W>(w).as_mut_slice())
    }

    pub fn read2_and_write<R1: Component, R2: Component, W: Component>(
        &mut self,
    ) -> (&[R1], &[R2], &mut [W]) {
        let t1 = TypeId::of::<R1>();
        let t2 = TypeId::of::<R2>();
        let tw = TypeId::of::<W>();
        let r1 = self
            .reads
            .iter()
            .find_map(|&(k, c)| (k == t1).then_some(c))
            .expect("component R1 not declared in QueryBuilder::read");
        let r2 = self
            .reads
            .iter()
            .find_map(|&(k, c)| (k == t2).then_some(c))
            .expect("component R2 not declared in QueryBuilder::read");
        let w = self
            .writes
            .iter_mut()
            .find_map(|(k, c)| (*k == tw).then_some(&mut **c))
            .expect("component W not declared in QueryBuilder::write");
        (
            values::<R1>(r1).as_slice(),
            values::<R2>(r2).as_slice(),
            values_mut::<W>(w).as_mut_slice(),
        )
    }

    pub fn read_and_write2<R: Component, W1: Component, W2: Component>(
        &mut self,
    ) -> (&[R], &mut [W1], &mut [W2]) {
        let tr = TypeId::of::<R>();
        let t1 = TypeId::of::<W1>();
        let t2 = TypeId::of::<W2>();
        assert_ne!(t1, t2, "read_and_write2 requires distinct write types");
        let r = self
            .reads
            .iter()
            .find_map(|&(k, c)| (k == tr).then_some(c))
            .expect("component R not declared in QueryBuilder::read");
        let i1 = self
            .writes
            .iter()
            .position(|(k, _)| *k == t1)
            .expect("component W1 not declared in QueryBuilder::write");
        let i2 = self
            .writes
            .iter()
            .position(|(k, _)| *k == t2)
            .expect("component W2 not declared in QueryBuilder::write");
        let [w1, w2] = self.writes.get_disjoint_mut([i1, i2]).unwrap();
        (
            values::<R>(r).as_slice(),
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

    #[inline]
    pub fn sparse_mut<S: Component>(&mut self) -> &mut SparseSet<S> {
        let ty = TypeId::of::<S>();
        self.sparse_writes
            .iter_mut()
            .find_map(|(k, s)| (*k == ty).then_some(&mut **s))
            .expect("sparse set not declared in QueryBuilder::sparse_write")
            .as_any_mut()
            .downcast_mut::<SparseSet<S>>()
            .unwrap()
    }
}

/// Declarative multi-component / resource / sparse access descriptor for `Schedule::add_page_query`.
#[derive(Clone, Default)]
pub struct QueryBuilder {
    access: Access,
    names: Vec<(TypeId, &'static str)>,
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

    /// Filter: matching archetypes must carry `T` (e.g. a zero-byte tag) without reading its data.
    pub fn with<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.with.contains(&ty) {
            self.access.with.push(ty);
        }
        self
    }

    /// Filter: matching archetypes must NOT carry `T`.
    pub fn without<T: Component>(mut self) -> Self {
        let ty = TypeId::of::<T>();
        self.record::<T>();
        if !self.access.without.contains(&ty) {
            self.access.without.push(ty);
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

    pub fn sparse_write<S: Component>(mut self) -> Self {
        let ty = TypeId::of::<S>();
        self.record::<S>();
        assert!(
            !self.access.sparse_writes.contains(&ty),
            "duplicate sparse_write in QueryBuilder"
        );
        self.access.sparse_writes.push(ty);
        self.access
            .sparse_factories
            .push((ty, || Box::new(SparseSet::<S>::default())));
        self
    }
}

type SparseFactory = fn() -> Box<dyn TypeErasedSparse>;

#[derive(Clone, Default)]
pub struct Access {
    pub reads: Vec<TypeId>,
    pub writes: Vec<TypeId>,
    pub with: Vec<TypeId>,
    pub without: Vec<TypeId>,
    pub res_reads: Vec<TypeId>,
    pub res_writes: Vec<TypeId>,
    pub sparse_reads: Vec<TypeId>,
    pub sparse_writes: Vec<TypeId>,
    sparse_factories: Vec<(TypeId, SparseFactory)>,
}

impl Access {
    fn validate(&self) {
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

    fn accesses(&self) -> impl Iterator<Item = (TypeId, AccessDomain, bool)> + '_ {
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

    fn is_singleton_only(&self) -> bool {
        self.reads.is_empty() && self.writes.is_empty() && self.with.is_empty()
    }

    fn tables(&self, c: &Components) -> Arc<[usize]> {
        let mut required =
            Vec::with_capacity(self.reads.len() + self.writes.len() + self.with.len());
        for &ty in self.writes.iter().chain(&self.reads).chain(&self.with) {
            if !required.contains(&ty) {
                required.push(ty);
            }
        }
        if required.is_empty() {
            return Arc::default();
        }
        c.plan_filtered(&required, &self.without)
    }
}

struct Job<'a> {
    access: &'a Access,
    kernel: &'a Kernel,
    tables: Arc<[usize]>,
    domain: Option<crate::SimulationDomain>,
    batches: Vec<PageView<'a>>,
    commands: &'a mut Commands,
}

enum Callback {
    Exclusive(Exclusive),
    Typed(Box<Access>, Kernel),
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
    last_wave_contention_events: u64,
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

    /// Number of concurrent disjoint-column page overlaps recorded across parallel waves in the last run.
    pub fn last_wave_contention_events(&self) -> u64 {
        self.last_wave_contention_events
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

    /// Parallel multi-component read-only system `(EntityId, &A, &B)`.
    pub fn add_read2<A: Component, B: Component>(
        &mut self,
        f: impl Fn(EntityId, &A, &B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        self.add_page_query(
            QueryBuilder::new().read::<A>().read::<B>(),
            move |page, ctx, cmd| {
                let a = page.read::<A>();
                let b = page.read::<B>();
                for_rows(page.ids, page.active, |i, id| f(id, &a[i], &b[i], ctx, cmd));
            },
        )
    }

    /// Parallel multi-component read-only system `(EntityId, &A, &B, &C)`.
    pub fn add_read3<A: Component, B: Component, C: Component>(
        &mut self,
        f: impl Fn(EntityId, &A, &B, &C, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert!(
            TypeId::of::<A>() != TypeId::of::<B>()
                && TypeId::of::<A>() != TypeId::of::<C>()
                && TypeId::of::<B>() != TypeId::of::<C>()
        );
        self.add_page_query(
            QueryBuilder::new().read::<A>().read::<B>().read::<C>(),
            move |page, ctx, cmd| {
                let a = page.read::<A>();
                let b = page.read::<B>();
                let c = page.read::<C>();
                for_rows(page.ids, page.active, |i, id| {
                    f(id, &a[i], &b[i], &c[i], ctx, cmd)
                });
            },
        )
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

    /// Parallel multi-component system mutating two disjoint columns `(&mut A, &mut B)`.
    pub fn add_write2<A: Component, B: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &mut B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        self.add_page_query(
            QueryBuilder::new().write::<A>().write::<B>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let (a, b) = page.write2::<A, B>();
                for_rows(ids, active, |i, id| f(id, &mut a[i], &mut b[i], ctx, cmd));
            },
        )
    }

    /// Parallel multi-component system mutating `(&mut W1, &mut W2)` while reading `&R`.
    pub fn add_write2_with<W1: Component, W2: Component, R: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut W1, &mut W2, &R, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        assert!(
            TypeId::of::<W1>() != TypeId::of::<W2>()
                && TypeId::of::<W1>() != TypeId::of::<R>()
                && TypeId::of::<W2>() != TypeId::of::<R>()
        );
        self.add_page_query(
            QueryBuilder::new().write::<W1>().write::<W2>().read::<R>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let (r, w1, w2) = page.read_and_write2::<R, W1, W2>();
                for_rows(ids, active, |i, id| {
                    f(id, &mut w1[i], &mut w2[i], &r[i], ctx, cmd)
                });
            },
        )
    }

    /// Parallel system mutating dense column `&mut W` while reading optional sparse state `Option<&S>`.
    pub fn add_with_sparse<W: Component, S: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut W, Option<&S>, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.add_page_query(
            QueryBuilder::new().write::<W>().sparse_read::<S>(),
            move |mut page, ctx, cmd| {
                let ids = page.ids;
                let active = page.active;
                let sparse = page.sparse::<S>();
                let w = page.write::<W>();
                for_rows(ids, active, |i, id| {
                    f(id, &mut w[i], sparse.and_then(|s| s.get(id)), ctx, cmd)
                });
            },
        )
    }

    /// Register a typed mutable `SparseSet<S>` system that executes alongside disjoint waves.
    pub fn add_sparse_write<S: Component>(
        &mut self,
        f: impl Fn(&mut SparseSet<S>, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> SystemId {
        self.add_page_query(
            QueryBuilder::new().sparse_write::<S>(),
            move |mut page, ctx, cmd| {
                f(page.sparse_mut::<S>(), ctx, cmd);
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
        self.remember::<R>();
        self.add_page_query(
            QueryBuilder::new().resource_mut::<R>(),
            move |mut page, ctx, cmd| {
                f(page.resource_mut::<R>(), ctx, cmd);
            },
        )
    }

    pub fn run(&mut self, w: &mut World, ctx: SystemContext) -> anyhow::Result<()> {
        self.last_wave_contention_events = 0;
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
        self.last_wave_contention_events = 0;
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
            } else {
                match run_wave(wave, &mut self.nodes, w, ctx, pool) {
                    Ok(contention) => {
                        self.last_wave_contention_events =
                            self.last_wave_contention_events.saturating_add(contention);
                    }
                    Err(e) => {
                        for n in &mut self.nodes {
                            n.commands.0.clear();
                        }
                        return Err(e);
                    }
                }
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
) -> anyhow::Result<u64> {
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
        for &(ty, factory) in &access.sparse_factories {
            w.sparse.ensure_type(ty, factory);
        }
        let domain = n.domain();
        jobs.push(Job {
            access,
            kernel,
            commands: &mut n.commands,
            domain,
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
            job.batches.push(PageView::default());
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
                *hit = job.tables.binary_search(&arch_idx).is_ok()
                    && job.domain.is_none_or(|d| table.active.get(d).any());
                if *hit {
                    any_match = true;
                    job.batches.push(PageView {
                        ids: &table.ids,
                        active: job.domain.map(|d| table.active.get(d)),
                        contention: Some(&table.contention_mask),
                        fragments: Some(&table.fragments),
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
                        jobs[writer_idx]
                            .batches
                            .last_mut()
                            .unwrap()
                            .writes
                            .push((ty, &mut *col.data));
                    }
                } else {
                    for (job, &hit) in jobs.iter_mut().zip(&matching) {
                        if hit && job.access.reads.contains(&ty) {
                            job.batches.last_mut().unwrap().reads.push((ty, &*col.data));
                        }
                    }
                }
            }
        }
    }

    // Bind Resources (mutable singleton or shared read across all matching batches).
    for (&ty, r) in &mut w.resources {
        if let Some(job) = jobs.iter_mut().find(|j| j.access.res_writes.contains(&ty)) {
            if let Some(batch) = job.batches.first_mut() {
                batch.res_writes.push((ty, &mut **r));
            }
        } else {
            for job in jobs.iter_mut().filter(|j| j.access.res_reads.contains(&ty)) {
                for b in &mut job.batches {
                    b.res_reads.push((ty, &**r));
                }
            }
        }
    }

    // Bind SparseSets (mutable singleton or shared read across all matching batches).
    for (&ty, s) in &mut w.sparse.sets {
        if let Some(job) = jobs
            .iter_mut()
            .find(|j| j.access.sparse_writes.contains(&ty))
        {
            if let Some(batch) = job.batches.first_mut() {
                batch.sparse_writes.push((ty, &mut **s));
            }
        } else {
            for job in jobs
                .iter_mut()
                .filter(|j| j.access.sparse_reads.contains(&ty))
            {
                for b in &mut job.batches {
                    b.sparse_reads.push((ty, &**s));
                }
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
    let contention_events = AtomicU64::new(0);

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
        pool.count_chunks_mut(&mut work, grain, |tasks| {
            for (_, slot_bit, kernel, batch, commands) in tasks {
                let page = std::mem::take(batch);
                let mask = page.contention;
                if let Some(m) = mask {
                    let prev = m.fetch_or(*slot_bit, Ordering::Relaxed);
                    if prev != 0 {
                        contention_events.fetch_add(1, Ordering::Relaxed);
                    }
                }
                kernel(page, ctx, commands);
                if let Some(m) = mask {
                    m.fetch_and(!*slot_bit, Ordering::Relaxed);
                }
            }
            0
        });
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
    Ok(contention_events.into_inner())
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
