//! World execution graph. Only a completed, immutable snapshot crosses to the render graph.
mod builtin;
pub use builtin::wprod;
#[cfg(test)]
mod tests;

use super::*;
use anyhow::Context;
use engine_core::system_graph::{GraphEdge, GraphSnapshot, SystemGraph, SystemSpec};
use engine_world::Commands;
use std::sync::OnceLock;

type Callback = dyn FnMut(&World, SystemContext, &mut Commands) + Send + Sync;
type EngineTask = fn(&mut EngineRuntime, &mut Frame<'_>) -> Result<()>;
enum Task {
    Engine(EngineTask),
    Components(Phase),
    Scene(SceneJob),
}

struct SceneJob {
    name: &'static str,
    run: Box<Callback>,
    commands: Commands,
}
impl SceneJob {
    fn record(&mut self, world: &World, ctx: SystemContext) {
        // A previous frame may have aborted before reaching this commit.
        self.commands.clear();
        (self.run)(world, ctx, &mut self.commands);
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Receive,
    Query,
    SceneJobs,
    Streaming,
    Movement,
    Animation,
    Migration,
    Extraction,
    Other,
}
struct Node {
    task: Task,
    stage: Stage,
    elapsed: f32,
}
impl Node {
    fn new(stage: Stage, task: Task) -> Self {
        Self {
            stage,
            task,
            elapsed: 0.,
        }
    }
}

/// Admission control applies only inside an already independent wave.
/// The minimum parallel span is the longest task or total work per worker,
/// whichever is larger. Measure the remaining cost of dispatch and imbalance.
#[derive(Clone, Copy, Default)]
struct WaveCost {
    samples: u64,
    saving_ms: f32,
    overhead_ms: f32,
    workers: bool,
}
impl WaveCost {
    fn dispatch(&self, slots: usize) -> bool {
        if slots < 2 {
            return false;
        }
        // Measure startup and periodically re-sample after going inline.
        if self.samples < 3 || self.samples.is_multiple_of(64) {
            return true;
        }
        let margin = if self.workers { 0.8 } else { 1.2 };
        self.saving_ms > self.overhead_ms * margin
    }
    fn observe(
        &mut self,
        slots: usize,
        workers: bool,
        wall_ms: f32,
        times: impl Iterator<Item = f32>,
    ) {
        let (total, longest) = times.fold((0., 0f32), |(sum, m), t| (sum + t, m.max(t)));
        let span = longest.max(total / slots.max(1) as f32);
        let gain = (total - span).max(0.);
        self.saving_ms = if self.samples == 0 {
            gain
        } else {
            0.75 * self.saving_ms + 0.25 * gain
        };
        if workers {
            let overhead = (wall_ms - span).max(0.);
            // Recover quickly from initial worker wakeup or a scheduling spike.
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

pub struct WorldSystemGraph {
    graph: SystemGraph<Node>,
    costs: Vec<WaveCost>,
    batches: OnceLock<Arc<Vec<Vec<usize>>>>,
}

impl WorldSystemGraph {
    /// Scene systems read a shared world. Declare every logical input and
    /// command destination. Independent jobs commit in deterministic plan order.
    /// No access declaration makes this a serial callback.
    /// Use the phase Schedule for concurrent typed component writes.
    pub fn add(
        &mut self,
        spec: SystemSpec,
        f: impl FnMut(&World, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) {
        self.batches.take();
        self.costs.clear();
        self.graph.constrain("PhysicsReceive", spec.name);
        self.graph.constrain(spec.name, "ExtractSnapshot");
        self.graph.add(
            spec,
            Node::new(
                Stage::SceneJobs,
                Task::Scene(SceneJob {
                    name: spec.name,
                    run: Box::new(f),
                    commands: Commands::default(),
                }),
            ),
        );
    }

    /// Apply compiled UE6 `UafModule` event `TickGroup` anchoring and explicit
    /// `ModuleEventDependency` (`Before` / `After` World systems) onto an existing graph node.
    pub(super) fn apply_uaf_event_constraints(
        &mut self,
        node_name: &'static str,
        module: &engine_uaf::UafModule,
        event_name: &str,
    ) -> Result<()> {
        let idx = module
            .event_index(event_name)
            .with_context(|| format!("unknown UAF module event '{event_name}'"))?;
        let compiled = &module.events()[idx];
        match compiled.kind.tick_group() {
            engine_uaf::TickGroup::PrePhysics => {
                self.graph.constrain("CharacterQueries", node_name);
                self.graph.constrain(node_name, "PhysicsSimulation");
            }
            engine_uaf::TickGroup::StartPhysics => {
                self.graph.constrain("BoneQueries", node_name);
                self.graph.constrain(node_name, "PhysicsSimulation");
            }
            engine_uaf::TickGroup::DuringPhysics => {
                self.graph.constrain("PhysicsSimulation", node_name);
                self.graph.constrain(node_name, "ExtractSnapshot");
            }
            engine_uaf::TickGroup::EndPhysics | engine_uaf::TickGroup::PostPhysics => {
                self.graph.constrain("PhysicsSimulation", node_name);
                self.graph.constrain(node_name, "BoneSockets");
            }
        }
        // Honor explicit `FRigVMTrait_ModuleEventDependency` edges targeting World systems.
        for dep in &compiled.dependencies {
            if let engine_uaf::DependencyTarget::WorldSystem { name: target } = &dep.target {
                let target_name = self
                    .graph
                    .specs()
                    .iter()
                    .find(|s| s.name == target.as_ref())
                    .map(|s| s.name)
                    .with_context(|| {
                        format!(
                            "UAF event '{event_name}' references unknown World system '{target}'"
                        )
                    })?;
                match dep.ordering {
                    engine_uaf::EventDependencyOrdering::Before => {
                        self.graph.constrain(target_name, node_name);
                    }
                    engine_uaf::EventDependencyOrdering::After => {
                        self.graph.constrain(node_name, target_name);
                    }
                }
            }
        }
        self.batches.take();
        self.costs.clear();
        Ok(())
    }

    /// Registers a custom UE6-style `UafModule` event into `WorldSystemGraph` using its
    /// declared `TickGroup` and `ModuleEventDependency` (`Before` / `After` World systems).
    pub fn add_uaf_module_event(
        &mut self,
        name: &'static str,
        module: &engine_uaf::UafModule,
        event_name: &str,
        reads: &'static [&'static str],
        writes: &'static [&'static str],
        f: impl FnMut(&World, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) -> Result<()> {
        // Validate event existence before mutating the graph.
        let _ = module
            .event_index(event_name)
            .with_context(|| format!("unknown UAF module event '{event_name}'"))?;
        let spec = SystemSpec::new(name).reads(reads).writes(writes);
        self.add(spec, f);
        self.apply_uaf_event_constraints(name, module, event_name)
    }
    /// Engine tasks and undeclared callbacks are fences. Within a run of
    /// declared scene jobs, schedule every job in its earliest legal wave,
    /// including jobs registered after one that depends on a previous wave.
    fn batches(&self) -> Result<&Arc<Vec<Vec<usize>>>> {
        let plan = self.graph.plan()?;
        Ok(self.batches.get_or_init(|| {
            let mut runs: Vec<Vec<usize>> = Vec::new();
            let mut wave = vec![0; plan.order.len()];
            let mut first = 0;
            for &i in &plan.order {
                let spec = &self.graph.specs()[i];
                let shared = matches!(self.graph.tasks()[i].task, Task::Scene(_))
                    && !(spec.reads.is_empty() && spec.writes.is_empty());
                if !shared {
                    wave[i] = runs.len();
                    runs.push(vec![i]);
                    first = runs.len();
                    continue;
                }
                wave[i] = plan
                    .dependencies
                    .predecessors(i)
                    .iter()
                    .fold(first, |level, &p| level.max(wave[p] + 1));
                if wave[i] == runs.len() {
                    runs.push(Vec::new());
                }
                runs[wave[i]].push(i);
            }
            for batch in &mut runs {
                batch.sort_unstable();
            }
            Arc::new(runs)
        }))
    }

    fn run_shared(
        &mut self,
        batch: &[usize],
        world: &mut World,
        ctx: SystemContext,
        workers: &WorkerPool,
    ) -> Result<()> {
        self.costs
            .resize(self.graph.tasks().len(), WaveCost::default());
        let cost = &mut self.costs[batch[0]];
        let slots = workers.total_slots();
        let parallel = cost.dispatch(slots);
        let start = Instant::now();
        let trace = workers.trace.clone();
        if parallel {
            // Dispatch scene jobs onto the counter-driven `ScopedJobGraph` so independent
            // jobs steal work seamlessly without an extra wrapper array allocation.
            let tasks = self.graph.tasks_mut();
            let mut selected: Vec<&mut Node> = Vec::with_capacity(batch.len());
            let mut iter = batch.iter().copied().peekable();
            for (idx, node) in tasks.iter_mut().enumerate() {
                if iter.peek() == Some(&idx) {
                    iter.next();
                    selected.push(node);
                }
            }
            let world_ref: &World = &*world;
            workers.scoped_dag(|dag| {
                for node in selected {
                    let Task::Scene(job) = &node.task else {
                        unreachable!()
                    };
                    let job_name = job.name;
                    let tr = trace.clone();
                    dag.add(job_name, engine_jobs::JobPriority::Normal, move |_| {
                        let Task::Scene(job) = &mut node.task else {
                            unreachable!()
                        };
                        let t0 = Instant::now();
                        let _span = tr.frame(ctx.time.frame_id).span("World", job.name);
                        job.record(world_ref, ctx);
                        node.elapsed = t0.elapsed().as_secs_f32() * 1000.;
                    });
                }
            })?;
        } else {
            for &i in batch {
                let node = self.graph.task_mut(i);
                let Task::Scene(job) = &mut node.task else {
                    unreachable!()
                };
                let t0 = Instant::now();
                let _span = trace.frame(ctx.time.frame_id).span("World", job.name);
                job.record(world, ctx);
                node.elapsed = t0.elapsed().as_secs_f32() * 1000.;
            }
        }
        cost.observe(
            slots,
            parallel,
            start.elapsed().as_secs_f32() * 1000.,
            batch.iter().map(|&i| self.graph.tasks()[i].elapsed),
        );
        // Commit in declaration order within each wave regardless of which
        // worker finished first. Component and command buffers stay in place.
        for &i in batch {
            let name = self.graph.specs()[i].name;
            let Task::Scene(job) = &mut self.graph.task_mut(i).task else {
                unreachable!()
            };
            job.commands
                .apply(world)
                .with_context(|| format!("World system {name}"))?;
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        let plan = self.graph.plan()?;
        let name = |i: usize| self.graph.specs()[i].name;
        anyhow::ensure!(
            plan.order.first().copied().map(name) == Some("PhysicsReceive")
                && plan.order.last().copied().map(name) == Some("EndFrame"),
            "world systems must run between PhysicsReceive and EndFrame, specify before/after"
        );
        Ok(())
    }
    pub fn describe(&self, systems: &Schedule) -> Result<GraphSnapshot> {
        self.validate()?;
        let plan = self.graph.plan()?;
        let mut g = self.graph.describe("World")?;
        let ecs = systems.describe()?;
        // Keep the phase as the command barrier, expand the actual ECS jobs before it.
        let base = g.nodes.len();
        for (i, (node, task)) in g.nodes.iter_mut().zip(self.graph.tasks()).enumerate() {
            node.detail = format!("{:.4} ms", task.elapsed);
            node.queue = "GameThread".into();
            if let Task::Components(phase) = task.task {
                node.group = "Commit".to_owned();
                let phase_name = format!("{phase:?}");
                let phase_tasks: Vec<_> = ecs
                    .nodes
                    .iter()
                    .enumerate()
                    .filter_map(|(j, c)| (c.group == phase_name).then_some(j))
                    .collect();
                if phase_tasks.is_empty() {
                    node.skipped = true;
                    continue;
                }
                for &j in &phase_tasks {
                    if !ecs
                        .edges
                        .iter()
                        .any(|e| e.to == j && phase_tasks.contains(&e.from))
                    {
                        for &from in plan.dependencies.predecessors(i) {
                            g.edges.push(GraphEdge {
                                from,
                                to: base + j,
                                label: "phase".into(),
                                next_frame: false,
                            });
                        }
                    }
                    if !ecs
                        .edges
                        .iter()
                        .any(|e| e.from == j && phase_tasks.contains(&e.to))
                    {
                        g.edges.push(GraphEdge {
                            from: base + j,
                            to: i,
                            label: "commit".into(),
                            next_frame: false,
                        });
                    }
                }
            } else if matches!(task.task, Task::Scene(_)) {
                node.group = "Scene".to_owned();
            }
        }
        for (batch_id, jobs) in self.batches()?.iter().enumerate() {
            for &i in jobs {
                g.nodes[i].batch = Some(batch_id);
                if jobs.len() > 1
                    && self
                        .costs
                        .get(jobs[0])
                        .is_none_or(|c| c.samples == 0 || c.workers)
                {
                    g.nodes[i].queue = "WorkerPool".into();
                }
            }
        }
        g.nodes.extend(ecs.nodes);
        for edge in ecs.edges {
            g.link(base + edge.from, base + edge.to, edge.label);
        }
        let id = |name: &str| {
            self.graph
                .specs()
                .iter()
                .position(|s| s.name == name)
                .unwrap()
        };
        g.edges.push(GraphEdge {
            from: id("PhysicsSimulation"),
            to: id("PhysicsReceive"),
            label: "PhysicsOutput".to_owned(),
            next_frame: true,
        });
        g.recompute_levels()?;
        Ok(g)
    }
}

impl EngineRuntime {
    pub fn validate_systems(&self) -> Result<()> {
        self.systems.validate()?;
        self.world_graph.validate()
    }
    pub fn world_system_graph(&self) -> Result<GraphSnapshot> {
        self.world_graph.describe(&self.systems)
    }

    pub(super) fn run_world(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let batches = self.world_graph.batches()?.clone();
        let trace = self.workers.trace.clone();
        let tr = trace.frame(frame.ctx.time.frame_id);
        let mut start = Instant::now();
        for batch in batches.iter() {
            let ctx = frame.ctx;
            if batch.len() > 1 {
                self.world_graph
                    .run_shared(batch, &mut self.world, ctx, &self.workers)?;
                let now = Instant::now();
                frame.timings.scene_systems += (now - start).as_secs_f32() * 1000.;
                start = now;
                continue;
            }
            let i = batch[0];
            let name = self.world_graph.graph.specs()[i].name;
            let _scope = tr.span("World", name);
            let node = self.world_graph.graph.task_mut(i);
            let result = match &mut node.task {
                Task::Engine(f) => {
                    let run = *f;
                    run(self, frame)
                }
                Task::Components(Phase::FixedSimulation) => {
                    if self.systems.has_phase(Phase::FixedSimulation) {
                        for step_id in ctx.time.steps.ids() {
                            let _step = tr.step(step_id).span("World", "FixedSimulation");
                            self.systems.run_phase(
                                Phase::FixedSimulation,
                                &mut self.world,
                                SystemContext {
                                    step_id: Some(step_id),
                                    ..ctx
                                },
                                &self.workers,
                            )?;
                        }
                    }
                    Ok(())
                }
                Task::Components(phase) => {
                    if self.systems.has_phase(*phase) {
                        self.systems
                            .run_phase(*phase, &mut self.world, ctx, &self.workers)
                    } else {
                        Ok(())
                    }
                }
                Task::Scene(job) => {
                    job.record(&self.world, ctx);
                    job.commands.apply(&mut self.world)
                }
            };
            result.with_context(|| format!("World system {name}"))?;
            let now = Instant::now();
            let node = self.world_graph.graph.task_mut(i);
            node.elapsed = (now - start).as_secs_f32() * 1000.;
            start = now;
            let t = &mut frame.timings;
            match node.stage {
                Stage::Receive => t.physics_receive += node.elapsed,
                Stage::Query => t.physics_query_sync += node.elapsed,
                Stage::Streaming => t.streaming += node.elapsed,
                Stage::SceneJobs => t.scene_systems += node.elapsed,
                Stage::Movement => t.movement += node.elapsed,
                Stage::Animation => t.animation += node.elapsed,
                Stage::Migration => t.migration += node.elapsed,
                Stage::Extraction => t.extraction += node.elapsed,
                Stage::Other => {}
            }
        }
        Ok(())
    }
}
