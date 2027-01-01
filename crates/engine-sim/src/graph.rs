//! World execution graph. Only a completed, immutable snapshot crosses to the render graph.
mod builtin;
pub use builtin::{wprod, wsys};
#[cfg(test)]
mod tests;

use crate::FrameTimings;
use anyhow::{Context, Result};
use engine_core::system_graph::{GraphEdge, GraphSnapshot, GraphSystem, SystemGraph, SystemSpec};
use engine_jobs::WorkerPool;
use engine_world::{Commands, Phase, Schedule, SystemContext, WaveCost, World};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

type Callback = dyn FnMut(&World, SystemContext, &mut Commands) + Send + Sync;

/// Built-in engine orchestration steps executed by the runtime host inside [`WorldSystemGraph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinStep {
    PhysicsReceive,
    PhysicsFeedback,
    PhysicsWriteback,
    WorldStreaming,
    AgentActivity,
    PhysicsBindings,
    SceneQuery,
    NpcMover,
    CharacterQueries,
    EvaluateAnimation,
    PhysicalPose,
    PhysicsSimulation,
    AnimationPostPhysics,
    BoneSockets,
    Migration,
    ExtractSnapshot,
}

enum Task {
    Engine(BuiltinStep),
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

struct FrameDispatch {
    phases: [bool; Phase::ALL.len()],
    batches: Arc<Vec<Vec<usize>>>,
}

pub struct WorldSystemGraph {
    graph: SystemGraph<Node>,
    costs: Vec<WaveCost>,
    dispatch: Option<FrameDispatch>,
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
        self.dispatch = None;
        self.costs.clear();
        self.graph.constrain(wsys::PhysicsReceive::NAME, spec.name);
        self.graph.constrain(spec.name, wsys::ExtractSnapshot::NAME);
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
    fn apply_uaf_event_constraints(
        &mut self,
        node_name: &'static str,
        module: &engine_uaf::UafModule,
        event_name: &str,
    ) -> Result<()> {
        let idx = module
            .event_index(event_name)
            .with_context(|| format!("unknown UAF module event '{event_name}'"))?;
        let compiled = &module.events()[idx];
        // Resolve every target first. A failed registration must leave the
        // compiled plan and its callbacks intact so a caller can retry.
        let mut edges = Vec::with_capacity(compiled.dependencies.len());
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
                edges.push(match dep.ordering {
                    engine_uaf::EventDependencyOrdering::Before => (target_name, node_name),
                    engine_uaf::EventDependencyOrdering::After => (node_name, target_name),
                });
            }
        }
        use engine_uaf::TickGroup;
        let (before, after) = match compiled.kind.tick_group() {
            TickGroup::PrePhysics => (wsys::CharacterQueries::NAME, wsys::PhysicsSimulation::NAME),
            TickGroup::StartPhysics => (wsys::BoneQueries::NAME, wsys::PhysicsSimulation::NAME),
            TickGroup::DuringPhysics => {
                (wsys::PhysicsSimulation::NAME, wsys::ExtractSnapshot::NAME)
            }
            TickGroup::EndPhysics | TickGroup::PostPhysics => {
                (wsys::PhysicsSimulation::NAME, wsys::BoneSockets::NAME)
            }
        };
        self.graph.constrain(before, node_name);
        self.graph.constrain(node_name, after);
        for (from, to) in edges {
            self.graph.constrain(from, to);
        }
        self.batches.take();
        self.dispatch = None;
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
        self.apply_uaf_event_constraints(name, module, event_name)?;
        let spec = SystemSpec::new(name).reads(reads).writes(writes);
        self.add(spec, f);
        Ok(())
    }
    /// Engine tasks and undeclared callbacks are fences. Within a run of
    /// declared scene jobs, schedule every job in its earliest legal wave,
    /// including jobs registered after one that depends on a previous wave.
    pub fn batches(&self) -> Result<&Arc<Vec<Vec<usize>>>> {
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

    /// Keep the full ordering for UAF and diagnostics. Empty ECS phases have
    /// no commands to commit, but remain boundaries between adjacent waves.
    pub(crate) fn frame_batches(&mut self, systems: &Schedule) -> Result<Arc<Vec<Vec<usize>>>> {
        let phases = systems.active_phases()?;
        if let Some(plan) = &self.dispatch
            && plan.phases == phases
        {
            return Ok(Arc::clone(&plan.batches));
        }
        let plan = Arc::clone(self.batches()?);
        let mut batches = Vec::with_capacity(plan.len());
        for run in plan.iter() {
            let node = self.graph.task_mut(run[0]);
            if matches!(node.task, Task::Components(phase) if !phases[phase as usize]) {
                // No dispatch will overwrite the last active frame's measurement.
                node.elapsed = 0.;
            } else {
                batches.push(run.clone());
            }
        }
        let batches = Arc::new(batches);
        self.dispatch = Some(FrameDispatch {
            phases,
            batches: Arc::clone(&batches),
        });
        Ok(batches)
    }

    pub fn run_shared(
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
            // Compiled batches are sorted. Skip directly to each disjoint
            // task without scanning unrelated nodes or allocating a work list.
            let tasks = self.graph.tasks_mut();
            let world_ref: &World = &*world;
            workers.scoped_dag(move |dag| {
                let mut iter = tasks.iter_mut();
                let mut next = 0;
                for &i in batch {
                    let node = iter.nth(i - next).expect("compiled scene job");
                    next = i + 1;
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
            plan.order.first().copied().map(name) == Some(wsys::PhysicsReceive::NAME)
                && plan.order.last().copied().map(name) == Some(wsys::EndFrame::NAME),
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
            from: id(wsys::PhysicsSimulation::NAME),
            to: id(wsys::PhysicsReceive::NAME),
            label: <wprod::PhysicsOutput as engine_core::system_graph::GraphProduct>::NAME
                .to_owned(),
            next_frame: true,
        });
        g.recompute_levels()?;
        Ok(g)
    }
    /// Node name at `index` in topological graph storage.
    #[inline]
    pub fn node_name(&self, index: usize) -> &'static str {
        self.graph.specs()[index].name
    }

    /// Return `Some(step)` if node `index` is a built-in engine step executed by the host.
    #[inline]
    pub fn node_builtin(&self, index: usize) -> Option<BuiltinStep> {
        match self.graph.tasks()[index].task {
            Task::Engine(step) => Some(step),
            _ => None,
        }
    }

    /// Execute a single non-builtin node (ECS `Phase` or single `SceneJob`) in place.
    pub fn run_non_builtin_node(
        &mut self,
        index: usize,
        world: &mut World,
        systems: &mut Schedule,
        workers: &WorkerPool,
        ctx: SystemContext,
    ) -> Result<()> {
        let tr = workers.trace.frame(ctx.time.frame_id);
        let node = self.graph.task_mut(index);
        match &mut node.task {
            Task::Engine(_) => unreachable!("host must dispatch BuiltinStep directly"),
            Task::Components(Phase::FixedSimulation) => {
                for step_id in ctx.time.steps.ids() {
                    let _step = tr.step(step_id).span("World", "FixedSimulation");
                    systems.run_phase(
                        Phase::FixedSimulation,
                        world,
                        SystemContext {
                            step_id: Some(step_id),
                            ..ctx
                        },
                        workers,
                    )?;
                }
                Ok(())
            }
            Task::Components(phase) => systems.run_phase(*phase, world, ctx, workers),
            Task::Scene(job) => {
                job.record(world, ctx);
                job.commands.apply(world)
            }
        }
    }

    /// Record elapsed milliseconds on node `index` and accumulate into the matching [`FrameTimings`] bucket.
    pub fn record_node_elapsed(
        &mut self,
        index: usize,
        elapsed_ms: f32,
        timings: &mut FrameTimings,
    ) {
        let node = self.graph.task_mut(index);
        node.elapsed = elapsed_ms;
        match node.stage {
            Stage::Receive => timings.physics_receive += elapsed_ms,
            Stage::Query => timings.physics_query_sync += elapsed_ms,
            Stage::Streaming => timings.streaming += elapsed_ms,
            Stage::SceneJobs => timings.scene_systems += elapsed_ms,
            Stage::Movement => timings.movement += elapsed_ms,
            Stage::Animation => timings.animation += elapsed_ms,
            Stage::Migration => timings.migration += elapsed_ms,
            Stage::Extraction => timings.extraction += elapsed_ms,
            Stage::Other => {}
        }
    }
}
