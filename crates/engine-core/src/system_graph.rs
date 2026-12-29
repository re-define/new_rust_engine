//! Common topology for World systems, component batches and render systems.
//! IDs are dense declaration indices. The hot path uses only indices and slices.
use anyhow::{Result, bail, ensure};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Debug)]
pub struct Dependencies {
    predecessors: Vec<Vec<usize>>,
    successors: Vec<Vec<usize>>,
}
impl Dependencies {
    pub fn new(count: usize) -> Self {
        Self {
            predecessors: vec![vec![]; count],
            successors: vec![vec![]; count],
        }
    }
    pub fn add(&mut self, from: usize, to: usize) {
        if !self.predecessors[to].contains(&from) {
            self.predecessors[to].push(from);
            self.successors[from].push(to);
        }
    }
    pub fn predecessors(&self, id: usize) -> &[usize] {
        &self.predecessors[id]
    }
    pub fn successors(&self, id: usize) -> &[usize] {
        &self.successors[id]
    }
    /// A stable order preserves the declaration order wherever possible.
    pub fn order(&self) -> Result<Vec<usize>, Vec<usize>> {
        let mut counts: Vec<_> = self.predecessors.iter().map(Vec::len).collect();
        let mut ready: BinaryHeap<_> = counts
            .iter()
            .enumerate()
            .filter_map(|(i, &n)| (n == 0).then_some(Reverse(i)))
            .collect();
        let mut order = Vec::with_capacity(counts.len());
        while let Some(Reverse(i)) = ready.pop() {
            order.push(i);
            for &j in &self.successors[i] {
                counts[j] -= 1;
                if counts[j] == 0 {
                    ready.push(Reverse(j));
                }
            }
        }
        if order.len() == counts.len() {
            Ok(order)
        } else {
            Err(self.find_cycle(&counts))
        }
    }

    fn find_cycle(&self, counts: &[usize]) -> Vec<usize> {
        // Follow a blocked predecessor until we see a node twice.
        let mut i = counts.iter().position(|&n| n != 0).unwrap();
        let mut path = Vec::new();
        loop {
            if let Some(start) = path.iter().position(|&j| j == i) {
                let mut cycle = path.split_off(start);
                cycle.push(i);
                cycle.reverse();
                return cycle;
            }
            path.push(i);
            i = *self.predecessors[i]
                .iter()
                .find(|&&j| counts[j] != 0)
                .unwrap();
        }
    }
    /// Earliest possible wave for every node, given a valid topological order.
    pub fn levels(&self, order: &[usize]) -> Vec<usize> {
        let mut level = vec![0; self.predecessors.len()];
        for &i in order {
            for &j in &self.successors[i] {
                level[j] = level[j].max(level[i] + 1);
            }
        }
        level
    }
}

#[derive(Default)]
pub struct AccessHistory {
    writer: Option<usize>,
    readers: Vec<usize>,
}
impl AccessHistory {
    /// Call in execution order. A write also consumes the old value when required.
    /// Multiple accesses to the same resource by one system cannot create a self edge.
    pub fn access(&mut self, deps: &mut Dependencies, system: usize, write: bool) {
        if let Some(prev) = self.writer
            && prev != system
        {
            deps.add(prev, system);
        }
        if write {
            for reader in self.readers.drain(..) {
                if reader != system {
                    deps.add(reader, system);
                }
            }
            self.writer = Some(system);
        } else if self.writer != Some(system) && self.readers.last() != Some(&system) {
            self.readers.push(system);
        }
    }
}

/// Compile-time typed logical product contract shared across `SystemGraph`,
/// `RenderBlackboard`, and transient resource descriptors to prevent string-name drift.
pub trait GraphProduct: 'static {
    const NAME: &'static str;
    /// True when producers/consumers of this product default to `AsyncCompute`.
    const ASYNC_COMPUTE: bool = false;
}

/// Const helper returning a [`GraphProduct`]'s canonical graph product key for `SystemSpec` slices.
#[inline]
pub const fn product<P: GraphProduct>() -> &'static str {
    P::NAME
}

/// Compile-time typed system-node identity token for `SystemGraph` (`before` / `after` edges)
/// eliminating typo-prone raw node string literals across runtime and scene packages.
pub trait GraphSystem: 'static {
    const NAME: &'static str;
}

/// Const helper returning a [`GraphSystem`]'s canonical system name for `SystemSpec` slices.
#[inline]
pub const fn system<S: GraphSystem>() -> &'static str {
    S::NAME
}

/// Resources describe logical products such as the current pose or a shadow mask.
/// An external input has no writer in this frame. A dependency on a named system
/// always requires that system to exist.
#[derive(Clone, Copy, Debug)]
pub struct SystemSpec {
    pub name: &'static str,
    pub after: &'static [&'static str],
    pub before: &'static [&'static str],
    pub reads: &'static [&'static str],
    pub writes: &'static [&'static str],
}
impl SystemSpec {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            after: &[],
            before: &[],
            reads: &[],
            writes: &[],
        }
    }
    pub const fn after(mut self, names: &'static [&'static str]) -> Self {
        self.after = names;
        self
    }
    pub const fn before(mut self, names: &'static [&'static str]) -> Self {
        self.before = names;
        self
    }
    pub const fn reads(mut self, names: &'static [&'static str]) -> Self {
        self.reads = names;
        self
    }
    pub const fn writes(mut self, names: &'static [&'static str]) -> Self {
        self.writes = names;
        self
    }
}

#[derive(Debug)]
pub struct SystemPlan {
    pub order: Vec<usize>,
    pub dependencies: Dependencies,
    pub levels: Vec<usize>,
}
impl SystemPlan {
    pub fn compile(specs: &[SystemSpec]) -> Result<Self> {
        Self::compile_with_edges(specs, &[], None)
    }
    fn compile_with_edges(
        specs: &[SystemSpec],
        edges: &[(&str, &str)],
        base: Option<&Self>,
    ) -> Result<Self> {
        let mut names = HashMap::with_capacity(specs.len());
        // Registration only appends. A pinned prefix retains its dense IDs and
        // is copied only if an extension actually changes the topology.
        let mut deps = if let Some(previous) = base {
            let mut deps = previous.dependencies.clone();
            deps.predecessors.resize_with(specs.len(), Vec::new);
            deps.successors.resize_with(specs.len(), Vec::new);
            deps
        } else {
            Dependencies::new(specs.len())
        };
        for (i, spec) in specs.iter().enumerate() {
            ensure!(!spec.name.trim().is_empty(), "empty system name at {i}");
            ensure!(
                names.insert(spec.name, i).is_none(),
                "duplicate system {}",
                spec.name
            );
        }
        for (i, spec) in specs.iter().enumerate() {
            let lookup = |name: &str| {
                names.get(name).copied().ok_or_else(|| {
                    anyhow::anyhow!("{} references missing system {name}", spec.name)
                })
            };
            for &name in spec.after {
                deps.add(lookup(name)?, i);
            }
            for &name in spec.before {
                deps.add(i, lookup(name)?);
            }
        }
        let lookup_edge = |key: &str| {
            names
                .get(key)
                .copied()
                .ok_or_else(|| anyhow::anyhow!("missing system {key}"))
        };
        for &(from, to) in edges {
            deps.add(lookup_edge(from)?, lookup_edge(to)?);
        }
        let order = match deps.order() {
            Ok(order) => order,
            Err(cycle) => bail!(
                "system cycle {}",
                cycle
                    .iter()
                    .map(|&i| specs[i].name)
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ),
        };
        // Orient hazards along the explicit order. This also handles a scene
        // inserting a system between two engine systems after registration.
        let mut resources = HashMap::<_, AccessHistory>::new();
        for &i in &order {
            for (keys, write) in [(specs[i].reads, false), (specs[i].writes, true)] {
                for &key in keys {
                    resources
                        .entry(key)
                        .or_default()
                        .access(&mut deps, i, write);
                }
            }
        }
        let levels = deps.levels(&order);
        Ok(Self {
            order,
            dependencies: deps,
            levels,
        })
    }
    pub fn describe(&self, specs: &[SystemSpec], domain: &str) -> GraphSnapshot {
        let mut graph = GraphSnapshot {
            nodes: Vec::with_capacity(specs.len()),
            edges: Vec::new(),
        };
        for (id, spec) in specs.iter().enumerate() {
            let node = GraphNode {
                name: spec.name.to_owned(),
                group: domain.to_owned(),
                level: self.levels[id],
                reads: spec.reads.iter().map(|&s| s.to_owned()).collect(),
                writes: spec.writes.iter().map(|&s| s.to_owned()).collect(),
                ..Default::default()
            };
            graph.nodes.push(node);
            for &dep in self.dependencies.predecessors(id) {
                graph.link(dep, id, Self::edge_label(&specs[dep], spec));
            }
        }
        graph
    }

    fn edge_label(prev: &SystemSpec, spec: &SystemSpec) -> String {
        let mut keys = Vec::new();
        for &key in spec.reads.iter().chain(spec.writes) {
            if (prev.writes.contains(&key)
                || (prev.reads.contains(&key) && spec.writes.contains(&key)))
                && !keys.contains(&key)
            {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            "order".to_owned()
        } else {
            keys.join(", ")
        }
    }
}

/// Definitions are retained, work lists are compiled once and rebuilt on edit.
pub struct SystemGraph<T> {
    specs: Vec<SystemSpec>,
    tasks: Vec<T>,
    edges: Vec<(&'static str, &'static str)>,
    base: Option<Arc<SystemPlan>>,
    compiled: OnceLock<Result<Arc<SystemPlan>, String>>,
}
impl<T> Default for SystemGraph<T> {
    fn default() -> Self {
        Self {
            specs: vec![],
            tasks: vec![],
            edges: vec![],
            base: None,
            compiled: OnceLock::new(),
        }
    }
}
impl<T> SystemGraph<T> {
    pub fn add(&mut self, spec: SystemSpec, task: T) {
        self.compiled.take();
        self.specs.push(spec);
        self.tasks.push(task);
    }
    /// Infrastructure can enforce frame boundaries independently of plugin metadata.
    pub fn constrain(&mut self, from: &'static str, to: &'static str) {
        self.compiled.take();
        self.edges.push((from, to));
    }
    /// Keep the data flow of a completed group when a later extension inserts
    /// tasks. Otherwise a new `before` edge can delay a writer, and the next
    /// compilation infers a read-before-write hazard in the opposite direction.
    /// Independent tasks stay independent. The cached plan is still valid.
    pub fn preserve_dependencies(&mut self) -> Result<()> {
        self.base = Some(Arc::clone(self.plan()?));
        // The retained plan includes all explicit constraints added so far.
        self.edges.clear();
        Ok(())
    }
    pub fn specs(&self) -> &[SystemSpec] {
        &self.specs
    }
    pub fn tasks(&self) -> &[T] {
        &self.tasks
    }
    /// Mutable payloads cannot change specifications or graph topology.
    pub fn tasks_mut(&mut self) -> &mut [T] {
        &mut self.tasks
    }
    pub fn task_mut(&mut self, i: usize) -> &mut T {
        &mut self.tasks[i]
    }
    pub fn plan(&self) -> Result<&Arc<SystemPlan>> {
        self.compiled
            .get_or_init(|| {
                SystemPlan::compile_with_edges(&self.specs, &self.edges, self.base.as_deref())
                    .map(Arc::new)
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(|s| anyhow::anyhow!("{s}"))
    }
    pub fn describe(&self, domain: &str) -> Result<GraphSnapshot> {
        Ok(self.plan()?.describe(&self.specs, domain))
    }
}

/// Owned diagnostics, constructed only when requested. Edges across frames
/// are shown separately and never contribute to the within-frame indegree.
#[derive(Clone, Default, Debug, Serialize)]
pub struct GraphSnapshot {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}
#[derive(Clone, Default, Debug, Serialize)]
pub struct GraphNode {
    pub name: String,
    pub group: String,
    pub level: usize,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub detail: String,
    pub skipped: bool,
    pub queue: String,
    pub batch: Option<usize>,
}
#[derive(Clone, Debug, Serialize)]
pub struct GraphEdge {
    pub from: usize,
    pub to: usize,
    pub label: String,
    pub next_frame: bool,
}
impl GraphSnapshot {
    pub fn recompute_levels(&mut self) -> Result<()> {
        let mut deps = Dependencies::new(self.nodes.len());
        for edge in &self.edges {
            if !edge.next_frame {
                deps.add(edge.from, edge.to);
            }
        }
        let order = deps
            .order()
            .map_err(|ids| anyhow::anyhow!("graph cycle {ids:?}"))?;
        for (node, level) in self.nodes.iter_mut().zip(deps.levels(&order)) {
            node.level = level;
        }
        Ok(())
    }
    pub fn link(&mut self, from: usize, to: usize, label: impl Into<String>) {
        self.edges.push(GraphEdge {
            from,
            to,
            label: label.into(),
            next_frame: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extending_a_group_keeps_data_and_order_edges_without_serializing_it() -> Result<()> {
        let mut g = SystemGraph::default();
        g.add(SystemSpec::new("write").writes(&["x"]), ());
        g.add(SystemSpec::new("read").reads(&["x"]), ());
        g.add(SystemSpec::new("other"), ());
        g.add(SystemSpec::new("end"), ());
        g.constrain("read", "end");
        g.preserve_dependencies()?;
        g.add(SystemSpec::new("hook").before(&["write"]), ());
        let plan = g.plan()?;
        assert_eq!(plan.levels, [1, 2, 0, 3, 0]);
        g.preserve_dependencies()?;
        g.add(
            SystemSpec::new("bad").after(&["end"]).before(&["write"]),
            (),
        );
        assert!(g.plan().unwrap_err().to_string().contains("cycle"));
        Ok(())
    }

    #[test]
    fn insert_between_declared_systems_and_find_hazards() -> Result<()> {
        let specs = [
            SystemSpec::new("build").writes(&["query"]),
            SystemSpec::new("move").reads(&["query"]),
            SystemSpec::new("sense")
                .reads(&["query"])
                .before(&["move"])
                .after(&["build"]),
            SystemSpec::new("ai").reads(&["query"]),
            SystemSpec::new("rebuild").writes(&["query"]),
        ];
        let plan = SystemPlan::compile(&specs)?;
        assert_eq!(plan.order, [0, 2, 1, 3, 4]);
        assert_eq!(plan.levels, [0, 2, 1, 1, 3]);
        assert_eq!(plan.dependencies.predecessors(4), [0, 2, 1, 3]);
        let graph = plan.describe(&specs, "World");
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.from == 0 && e.to == 1 && e.label == "query")
        );
        Ok(())
    }
    #[test]
    fn diagnose_only_the_cycle() {
        let a = SystemSpec::new("A");
        let b = SystemSpec::new("B");
        assert!(SystemPlan::compile(&[a, a]).is_err());
        assert!(SystemPlan::compile(&[b.before(&["missing"])]).is_err());
        let error = SystemPlan::compile(&[
            SystemSpec::new("other").after(&["A"]),
            a.after(&["B"]),
            b.after(&["A"]),
        ])
        .unwrap_err()
        .to_string();
        assert!(error.contains("A") && error.contains("B") && !error.contains("other"));
        assert!(SystemPlan::compile(&[a.before(&["A"])]).is_err());
    }
    #[test]
    fn read_read_can_overlap_and_in_place_access_does_not_cycle() {
        let mut deps = Dependencies::new(5);
        let mut res = AccessHistory::default();
        for (i, write) in [
            (0, true),
            (1, false),
            (2, false),
            (2, true),
            (2, false),
            (3, false),
            (4, false),
        ] {
            res.access(&mut deps, i, write);
        }
        assert_eq!(deps.predecessors(2), [0, 1]);
        assert_eq!(deps.predecessors(3), [2]);
        assert_eq!(deps.predecessors(4), [2]);
        assert_eq!(deps.levels(&deps.order().unwrap()), [0, 1, 2, 3, 3]);
    }
}
