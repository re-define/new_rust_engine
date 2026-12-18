//! World execution graph. Only a completed, immutable snapshot crosses to the render graph.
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

impl Default for WorldSystemGraph {
    fn default() -> Self {
        use Stage::*;
        use SystemSpec as S;
        use Task::*;
        let mut graph = SystemGraph::default();
        let mut add = |spec, stage, task| graph.add(spec, Node::new(stage, task));
        add(
            S::new("PhysicsReceive").writes(&["PhysicsOutput"]),
            Receive,
            Engine(EngineRuntime::receive_physics),
        );
        add(
            S::new("PhysicsFeedback")
                .after(&["PhysicsReceive"])
                .reads(&["PhysicsOutput"])
                .writes(&["Queries", "Impacts"]),
            Other,
            Engine(EngineRuntime::publish_feedback),
        );
        add(
            S::new("PhysicsWriteback")
                .after(&["PhysicsReceive"])
                .reads(&["PhysicsOutput"])
                .writes(&["Transforms", "Display", "PhysicsInput"]),
            Other,
            Engine(EngineRuntime::writeback_physics),
        );
        add(
            S::new("PostPhysics").after(&["PhysicsFeedback", "PhysicsWriteback"]),
            Other,
            Components(Phase::PostPhysics),
        );
        add(
            S::new("PreStreaming").after(&["PostPhysics"]),
            Streaming,
            Components(Phase::PreStreaming),
        );
        add(
            S::new("WorldStreaming")
                .after(&["PreStreaming"])
                .reads(&["Transforms"])
                .writes(&["Residency"]),
            Streaming,
            Engine(EngineRuntime::stream_world),
        );
        add(
            S::new("StreamingCommit").after(&["WorldStreaming"]),
            Streaming,
            Components(Phase::StreamingCommit),
        );
        add(
            S::new("AgentActivity")
                .after(&["StreamingCommit"])
                .reads(&["Residency", "MoverComponent", "AgentPolicy"])
                .writes(&["ActiveAgents"]),
            Streaming,
            Engine(EngineRuntime::refresh_agents),
        );
        add(
            S::new("PreSimulation").after(&["AgentActivity"]),
            Streaming,
            Components(Phase::PreSimulation),
        );
        add(
            S::new("FixedSimulation").after(&["PreSimulation"]),
            Streaming,
            Components(Phase::FixedSimulation),
        );
        add(
            S::new("PhysicsBindings")
                .after(&["FixedSimulation"])
                .reads(&["ActiveAgents", "PhysicsOutput"])
                .writes(&["PhysicsInput", "BodyBindings"]),
            Streaming,
            Engine(EngineRuntime::bind_bodies),
        );
        add(
            S::new("SceneQuery")
                .after(&["PhysicsBindings"])
                .reads(&["PhysicsInput"])
                .writes(&["Queries"]),
            Query,
            Engine(EngineRuntime::sync_queries),
        );
        add(
            S::new("PreMovement")
                .after(&["SceneQuery"])
                .reads(&["Queries"]),
            SceneJobs,
            Components(Phase::PreMovement),
        );
        add(
            S::new("NpcMover")
                .after(&["PreMovement"])
                .reads(&[
                    "BodyBindings",
                    "ActiveAgents",
                    "Queries",
                    "Impacts",
                    "SkeletonComponent",
                ])
                .writes(&[
                    "MoverComponent",
                    "UafInstance",
                    "AgentController",
                    "Transforms",
                    "Display",
                    "PhysicsInput",
                    "Motion",
                ]),
            Movement,
            Engine(EngineRuntime::move_agents),
        );
        add(
            S::new("CharacterQueries")
                .after(&["NpcMover"])
                .reads(&["PhysicsInput"])
                .writes(&["Queries"]),
            Query,
            Engine(EngineRuntime::sync_query_edits),
        );
        add(
            S::new("Animation").after(&["CharacterQueries"]),
            Animation,
            Components(Phase::Animation),
        );
        add(
            S::new("EvaluateAnimation")
                .after(&["Animation"])
                .reads(&[
                    "Motion",
                    "SkeletonComponent",
                    "MeshComponent",
                    "AssemblyComponent",
                    "SkinComponent",
                    "BoneSocketAttachment",
                    "BoneCollider",
                ])
                .writes(&["Poses", "UafInstance", "AnimationEvents"]),
            Animation,
            Engine(EngineRuntime::evaluate_animation),
        );
        add(
            S::new("PhysicalPose")
                .after(&["EvaluateAnimation"])
                .reads(&["Poses"])
                .writes(&["Transforms", "PhysicsInput", "SkinPalette", "UafInstance"]),
            Animation,
            Engine(EngineRuntime::publish_poses),
        );
        // After sealing the inputs, the solver may overlap sockets, migration and extraction.
        add(
            S::new("BoneQueries")
                .after(&["PhysicalPose"])
                .reads(&["PhysicsInput"])
                .writes(&["Queries"]),
            Query,
            Engine(EngineRuntime::sync_query_edits),
        );
        add(
            S::new("PhysicsSimulation")
                .after(&["BoneQueries"])
                .reads(&["PhysicsInput"])
                // A debugger single step also joins the solver and publishes its state.
                .writes(&[
                    "NextPhysicsOutput",
                    "PhysicsOutput",
                    "Queries",
                    "Impacts",
                    "Transforms",
                    "Display",
                ]),
            Other,
            Engine(EngineRuntime::submit_physics),
        );
        add(
            S::new("AnimationPostPhysics")
                .after(&["PhysicalPose", "PhysicsSimulation"])
                .reads(&["Poses", "PhysicsOutput"])
                .writes(&["SkinPalette", "UafInstance"]),
            Animation,
            Engine(EngineRuntime::finalize_post_physics_animation),
        );
        add(
            S::new("BoneSockets")
                .after(&["AnimationPostPhysics"])
                .reads(&["SkinPalette"])
                .writes(&["Transforms", "Display"]),
            Animation,
            Engine(EngineRuntime::attach_sockets),
        );
        add(
            S::new("LateTransform").after(&["BoneSockets"]),
            Migration,
            Components(Phase::LateTransform),
        );
        add(
            S::new("Migration")
                .after(&["LateTransform"])
                .reads(&["Transforms"])
                .writes(&["SpatialIndex"]),
            Migration,
            Engine(EngineRuntime::migrate),
        );
        add(
            S::new("RenderExtraction").after(&["Migration", "PhysicsSimulation"]),
            Extraction,
            Components(Phase::RenderExtraction),
        );
        add(
            S::new("ExtractSnapshot")
                .after(&["RenderExtraction"])
                .reads(&["SkinPalette", "Display", "SpatialIndex"])
                .writes(&["RenderSnapshot"]),
            Extraction,
            Engine(EngineRuntime::extract_render_snapshot),
        );
        add(
            S::new("EndFrame").after(&["ExtractSnapshot"]),
            Extraction,
            Components(Phase::EndFrame),
        );
        Self {
            graph,
            costs: Vec::new(),
            batches: OnceLock::new(),
        }
    }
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
        let idx = module
            .event_index(event_name)
            .with_context(|| format!("unknown UAF module event '{event_name}'"))?;
        let compiled = &module.events()[idx];
        let mut spec = SystemSpec::new(name).reads(reads).writes(writes);
        // Apply default UE6 TickGroup anchoring before explicit dependency traits.
        match compiled.kind.tick_group() {
            engine_uaf::TickGroup::PrePhysics => {
                spec = spec
                    .after(&["CharacterQueries"])
                    .before(&["PhysicsSimulation"]);
            }
            engine_uaf::TickGroup::StartPhysics => {
                spec = spec.after(&["BoneQueries"]).before(&["PhysicsSimulation"]);
            }
            engine_uaf::TickGroup::DuringPhysics => {
                spec = spec
                    .after(&["PhysicsSimulation"])
                    .before(&["ExtractSnapshot"]);
            }
            engine_uaf::TickGroup::EndPhysics | engine_uaf::TickGroup::PostPhysics => {
                spec = spec.after(&["PhysicsSimulation"]).before(&["BoneSockets"]);
            }
        }
        self.add(spec, f);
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
                        self.graph.constrain(target_name, name);
                    }
                    engine_uaf::EventDependencyOrdering::After => {
                        self.graph.constrain(name, target_name);
                    }
                }
            }
        }
        self.batches.take();
        self.costs.clear();
        Ok(())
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
        let record = |node: &mut Node| {
            let Task::Scene(job) = &mut node.task else {
                unreachable!()
            };
            let start = Instant::now();
            let _span = workers
                .trace
                .frame(ctx.time.frame_id)
                .span("World", job.name);
            job.record(world, ctx);
            node.elapsed = start.elapsed().as_secs_f32() * 1000.;
        };
        if parallel {
            workers.for_each_selected_mut(self.graph.tasks_mut(), batch, record);
        } else {
            for &i in batch {
                record(self.graph.task_mut(i));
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
                        for &from in self.graph.plan()?.dependencies.predecessors(i) {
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
                    self.systems
                        .run_phase(*phase, &mut self.world, ctx, &self.workers)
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ready_jobs_move_to_the_first_legal_wave_without_crossing_a_fence() -> Result<()> {
        let mut graph = WorldSystemGraph::default();
        let anchor = |name| {
            SystemSpec::new(name)
                .after(&["StreamingCommit"])
                .before(&["PreSimulation"])
        };
        for spec in [
            anchor("A").writes(&["Collision"]),
            anchor("B").reads(&["Collision"]).writes(&["Locomotion"]),
            anchor("C").reads(&["Locomotion"]),
            anchor("D").reads(&["Wind"]),
            anchor("E").reads(&["Collision"]),
            anchor("Fence"),
            anchor("F").reads(&["Wind"]),
        ] {
            graph.add(spec, |_, _, _| {});
        }
        let batches = graph.batches()?;
        let batch = |name| {
            batches
                .iter()
                .position(|ids| ids.iter().any(|&i| graph.graph.specs()[i].name == name))
                .unwrap()
        };
        assert_eq!(batch("A"), batch("D"));
        assert_eq!(batch("B"), batch("E"));
        assert_eq!(batch("A") + 2, batch("C"));
        assert!(batch("C") < batch("Fence") && batch("Fence") < batch("F"));
        Ok(())
    }

    #[test]
    fn named_systems_have_hard_boundaries_and_one_feedback_edge() -> Result<()> {
        let mut graph = WorldSystemGraph::default();
        let mut schedule = Schedule::default();
        let a = schedule.add_write::<u32>(|_, _, _, _| {});
        let b = schedule.add_read::<u32>(|_, _, _, _| {});
        schedule.set_name(a, "intent");
        schedule.set_name(b, "read intent");
        graph.add(
            SystemSpec::new("sense")
                .after(&["SceneQuery"])
                .before(&["PreMovement"])
                .reads(&["Queries"]),
            |_, _, _| {},
        );
        let view = graph.describe(&schedule)?;
        let level = |name: &str| view.nodes.iter().find(|n| n.name == name).unwrap().level;
        assert!(level("SceneQuery") < level("sense"));
        assert!(level("read intent") < level("SceneQuery"));
        assert!(level("sense") < level("NpcMover"));
        assert!(level("CharacterQueries") < level("Animation"));
        assert!(level("BoneQueries") < level("PhysicsSimulation"));
        assert!(level("intent") < level("read intent"));
        assert!(level("read intent") < level("NpcMover"));
        assert!(level("EvaluateAnimation") < level("PhysicsSimulation"));
        assert!(level("PhysicsSimulation") < level("AnimationPostPhysics"));
        assert!(level("AnimationPostPhysics") < level("BoneSockets"));
        assert_eq!(view.edges.iter().filter(|e| e.next_frame).count(), 1);
        let uaf_module = engine_uaf::UafModule::default_character();
        graph.add_uaf_module_event(
            "CustomPostPhysicsUaf",
            &uaf_module,
            "PostPhysics",
            &["Poses"],
            &["CustomUafOut"],
            |_, _, _| {},
        )?;
        let view_with_uaf = graph.describe(&schedule)?;
        let lvl = |name: &str| {
            view_with_uaf
                .nodes
                .iter()
                .find(|n| n.name == name)
                .unwrap()
                .level
        };
        assert!(lvl("PhysicsSimulation") < lvl("CustomPostPhysicsUaf"));
        assert!(lvl("CustomPostPhysicsUaf") < lvl("BoneSockets"));
        graph.add(
            SystemSpec::new("invalid")
                .after(&["PhysicalPose"])
                .before(&["NpcMover"]),
            |_, _, _| {},
        );
        assert!(
            graph
                .validate()
                .unwrap_err()
                .to_string()
                .contains("invalid")
        );
        Ok(())
    }
    #[test]
    fn dispatch_is_based_on_savable_work_and_measured_overhead() {
        let mut cost = WaveCost::default();
        assert!(!cost.dispatch(1));
        for _ in 0..3 {
            assert!(cost.dispatch(4));
            cost.observe(4, true, 0.040, [0.002, 0.003].into_iter());
        }
        assert!(!cost.dispatch(4));
        // A long task with a tiny companion still saves almost nothing.
        cost.observe(4, false, 2.001, [2., 0.001].into_iter());
        assert!(!cost.dispatch(4));
        // Two substantial independent tasks justify a worker round trip.
        cost.observe(4, false, 4., [2., 2.].into_iter());
        assert!(cost.dispatch(4));
    }

    #[test]
    fn independent_scene_jobs_share_the_read_view_and_commit_in_plan_order() -> Result<()> {
        let mut graph = WorldSystemGraph::default();
        let mut world = World::new(Default::default(), 2)?;
        let anchor = |name| {
            SystemSpec::new(name)
                .after(&["StreamingCommit"])
                .before(&["PreSimulation"])
        };
        let caller = std::thread::current().id();
        for (index, spec) in [
            anchor("A").writes(&["AResult"]),
            anchor("B").writes(&["BResult"]),
        ]
        .into_iter()
        .enumerate()
        {
            graph.add(spec, move |w, ctx, commands| {
                assert_eq!(
                    std::thread::current().id() == caller,
                    ctx.time.frame_id == 2
                );
                assert_eq!(w.query::<usize>().count(), 0);
                commands.spawn(Default::default(), move |w, id| {
                    w.insert_component(id, index);
                });
            });
        }
        let initial = graph.batches()?.clone();
        graph.add(anchor("consume A").reads(&["AResult"]), |_, _, _| {});
        let runs = graph.batches()?.clone();
        assert!(!Arc::ptr_eq(&initial, &runs));
        let pair = runs.iter().find(|r| r.len() > 1).unwrap();
        let name = |i: usize| graph.graph.specs()[i].name;
        assert_eq!(
            pair.iter().copied().map(name).collect::<Vec<_>>(),
            ["A", "B"]
        );
        let desc = graph.describe(&Schedule::default())?;
        let node = |n| desc.nodes.iter().find(|node| node.name == n).unwrap();
        assert_eq!(node("A").queue, "WorkerPool");
        assert_ne!(node("B").batch, node("consume A").batch);
        let mut clock = EngineClock::default();
        let ctx = SystemContext {
            time: clock.advance(FrameInput::WARMUP),
            step_id: None,
            simulation_origin: DVec3::ZERO,
        };
        graph.run_shared(pair, &mut world, ctx, &WorkerPool::new("scene-test", 2))?;
        let mut local = World::new(Default::default(), 2)?;
        graph.run_shared(
            pair,
            &mut local,
            SystemContext {
                time: clock.advance(FrameInput::WARMUP),
                ..ctx
            },
            &WorkerPool::new("inline", 1),
        )?;
        let desc = graph.describe(&Schedule::default())?;
        assert!(pair.iter().all(|&i| desc.nodes[i].queue == "GameThread"));
        assert_eq!(
            local.query::<usize>().collect::<Vec<_>>(),
            world.query::<usize>().collect::<Vec<_>>()
        );
        let mut result: Vec<_> = world
            .query::<usize>()
            .map(|(id, &n)| (id.index, n))
            .collect();
        result.sort_unstable();
        assert_eq!(
            result.into_iter().map(|(_, n)| n).collect::<Vec<_>>(),
            [0, 1]
        );
        Ok(())
    }
}
