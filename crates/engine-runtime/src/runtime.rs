mod animation;
pub use animation::PosePublicationStats;
mod frame;
mod inspection;
mod movement;
pub use engine_sim::AgentGraphStep;
mod physics;
#[cfg(test)]
mod tests;
mod types;
use types::{
    ActorInput, AnimationScratch, ControllerJob, MovementResult, RigBinding, pose_interval,
};
pub use types::{
    AgentBehavior, AgentController, AgentMotion, AgentUpdate, AgentView, AnimationEvents,
    EngineConfig, FrameOutcome, FrameTimings, MoverUafCheckpoint, NpcAgent, NpcMoverSystem,
    PreparedSurface,
};

use crate::render_thread::{RenderThread, RenderThreadMetrics};
use crate::simulation::{self, AgentActivity, BodyBindings};
use crate::telemetry::{ChunkSummaryItem, EngineBridgeEnd};
use anyhow::{Context, Result};
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, SkeletonAsset, evaluate_foliage_wind_palettes,
    foliage_wind_variant,
};
use engine_core::system_graph::GraphSnapshot;
use engine_core::time::{EngineClock, FrameInput, FrameTime, TimeMode};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_jobs::{CoreAffinityPolicy, PoolConfig, WorkerPool};
use engine_mover::{MoverComponent, TrajectoryPrediction};
use engine_physics::{
    PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsThread, QueryView,
    RapierBackend,
};
use engine_render_core::reconstruction::{Reconstruction, ReconstructionMode};
use engine_render_core::{CameraSnapshot, RenderConfig};
use engine_rhi_vulkan::{SwapchainConfig, VulkanDevice, VulkanSwapchain};
pub use engine_sim::graph::{BuiltinStep, WorldSystemGraph, wprod, wsys};
pub use engine_sim::{
    ExtractionCache, PhysicsFeedback, QueryStamp, RenderWorld, SceneQueries, SkinSlices,
    SnapshotInput,
};
use engine_uaf::{
    MotionBank, PhysicsAnimFeedback, PoseJob, SkeletonBankBinding, TraitStack, UafEvalContext,
    UafInstance, WarpTarget, evaluate_pose_jobs,
};
use engine_world::{Schedule, StreamingConfig, SystemContext, World};
use frame::Frame;
use glam::{DVec3, Mat4, Quat, Vec3};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// Top-level 3-Thread + Aux-Thread Engine Orchestrator.
pub struct EngineRuntime {
    pub world: World,
    higen: Option<crate::higen::HiGenRuntime>,
    /// Optional player/authority origin for simulation independent of the editor view.
    pub simulation_origin: Option<DVec3>,
    /// Bypass worker scheduling for deterministic offline sampling.
    pub synchronous_streaming: bool,
    pub assets: Arc<AssetRegistry>,
    pub io: engine_jobs::io::IoPool,
    /// Single unified engine-wide work-stealing DAG `WorkerPool` shared across Game Thread
    /// (ECS/UAF/Mover/Streaming) and Render Thread (parallel Vulkan Secondary Command Buffer
    /// recording & ray scene jobs), eliminating dual-pool thread oversubscription on 8-core CPUs.
    pub workers: Arc<WorkerPool>,
    pub physics_thread: PhysicsThread,
    pub render_thread: RenderThread,
    pub render_config: RenderConfig,
    pub reconstruction: Reconstruction,
    clock: EngineClock,
    agents: simulation::AgentSets,
    pub systems: Schedule,
    pub world_graph: WorldSystemGraph,
    contact_scratch: HashMap<EntityId, engine_physics::StepImpulses>,
    animation: AnimationScratch,
    pub(crate) locomotion_sets: HashMap<AssetId, (Arc<MotionBank>, TraitStack)>,
    /// Actual graph evaluations across simulation and presentation this frame.
    /// A fixed graph can contribute several ticks even without a visible skin.
    pub evaluated_poses: usize,
    pub uaf_stack: TraitStack,
    bodies: BodyBindings,
    last_physics_output: PhysicsOutputBuffer,
    single_step_consumed: bool,
    pub extraction_cache: ExtractionCache,
    extractors: Vec<Box<dyn crate::WorldExtractor>>,
    prev_view_proj: Mat4,
    prev_camera_world_pos: DVec3,
    prev_stream_view: DVec3,
    last_foliage_pose: Vec<Mat4>,
    pub selected_entity: Option<EntityId>,
    /// Currently inspected chunk in the `gpui` World Partition Visualizer (`None` = closed, `Some(None)` = Persistent Layer, `Some(Some([gx,gy,gz]))` = spatial chunk).
    pub inspected_chunk_target: Option<Option<[i32; 3]>>,
    pub(crate) ui_commands: crate::UiCommandRegistry,
    installed_plugins: Vec<&'static str>,
    cached_chunk_summary: Arc<[ChunkSummaryItem]>,
    pub day_cycle_enabled: bool,
    pub tour_enabled: bool,
    /// Use the scene's current follow view for extraction. External shots keep
    /// the supplied camera by default, including while blending back to follow.
    pub use_scene_camera: bool,
    pub hour_override: Option<f32>,
    pub viewport_extent: [u32; 2],
    pub camera_fly_speed: f32,
    pub environment_controls: engine_telemetry::EnvironmentControls,
    frame_timeline: engine_telemetry::FrameTimelineHistory,
    last_frame_instant: Option<Instant>,
    smoothed_wall_ms: f32,
}

impl EngineRuntime {
    pub fn new(cfg: EngineConfig, swapchain: Option<VulkanSwapchain>) -> Result<Self> {
        let enable_surface = swapchain.is_some();
        let (device, resolve) = Self::create_device(&cfg, enable_surface)?;
        Self::new_with_device(cfg, device, swapchain, resolve)
    }

    /// Register an extensible `WorldExtractor` executed during `extract_render_snapshot`.
    pub fn add_extractor(&mut self, extractor: impl crate::WorldExtractor) {
        self.extractors.push(Box::new(extractor));
    }

    pub fn validate_systems(&self) -> Result<()> {
        self.systems.validate()?;
        self.world_graph.validate()
    }

    pub fn world_system_graph(&self) -> Result<GraphSnapshot> {
        self.world_graph.describe(&self.systems)
    }

    fn run_world(&mut self, frame: &mut Frame<'_>) -> Result<()> {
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
            let name = self.world_graph.node_name(i);
            let _scope = tr.span("World", name);
            let result = if let Some(step) = self.world_graph.node_builtin(i) {
                match step {
                    BuiltinStep::PhysicsReceive => self.receive_physics(frame),
                    BuiltinStep::PhysicsFeedback => self.publish_feedback(frame),
                    BuiltinStep::PhysicsWriteback => self.writeback_physics(frame),
                    BuiltinStep::WorldStreaming => self.stream_world(frame),
                    BuiltinStep::AgentActivity => self.refresh_agents(frame),
                    BuiltinStep::PhysicsBindings => self.bind_bodies(frame),
                    BuiltinStep::SceneQuery => self.sync_queries(frame),
                    BuiltinStep::NpcMover => self.move_agents(frame),
                    BuiltinStep::CharacterQueries | BuiltinStep::BoneQueries => {
                        self.sync_query_edits(frame)
                    }
                    BuiltinStep::EvaluateAnimation => self.evaluate_animation(frame),
                    BuiltinStep::PhysicalPose => self.publish_poses(frame),
                    BuiltinStep::PhysicsSimulation => self.submit_physics(frame),
                    BuiltinStep::AnimationPostPhysics => {
                        self.finalize_post_physics_animation(frame)
                    }
                    BuiltinStep::BoneSockets => self.attach_sockets(frame),
                    BuiltinStep::Migration => self.migrate(frame),
                    BuiltinStep::ExtractSnapshot => self.extract_render_snapshot(frame),
                }
            } else {
                self.world_graph.run_non_builtin_node(
                    i,
                    &mut self.world,
                    &mut self.systems,
                    &self.workers,
                    ctx,
                )
            };
            result.with_context(|| format!("World system {name}"))?;
            let now = Instant::now();
            let elapsed = (now - start).as_secs_f32() * 1000.;
            start = now;
            self.world_graph
                .record_node_elapsed(i, elapsed, &mut frame.timings);
        }
        Ok(())
    }

    /// Create the device and presentation swapchain on the thread that owns `window_handle`/`display_handle`.
    /// The returned `PreparedSurface` is safely `Send` and can be handed to the engine game thread.
    pub fn prepare_surface(
        cfg: &EngineConfig,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        swapchain_config: SwapchainConfig,
    ) -> Result<PreparedSurface> {
        let (device, reconstruction) = Self::create_device(cfg, true)?;
        let swapchain = VulkanSwapchain::with_config(
            Arc::clone(&device),
            window_handle,
            display_handle,
            [cfg.width, cfg.height],
            swapchain_config,
        )?;
        Ok(PreparedSurface {
            device,
            swapchain,
            reconstruction,
        })
    }

    /// Finish runtime construction on the game thread from a `PreparedSurface` created on the UI thread.
    pub fn new_with_prepared_surface(cfg: EngineConfig, surface: PreparedSurface) -> Result<Self> {
        Self::new_with_device(
            cfg,
            surface.device,
            Some(surface.swapchain),
            surface.reconstruction,
        )
    }

    fn create_device(
        cfg: &EngineConfig,
        surface: bool,
    ) -> Result<(Arc<VulkanDevice>, Reconstruction)> {
        let _scope = cfg.trace.startup().span("Startup", "VulkanDevice");
        let output = [cfg.width.max(16), cfg.height.max(16)];
        let request = cfg.render.reconstruction;
        if request.mode != ReconstructionMode::Native {
            let open = || -> Result<_> {
                let factory = cfg
                    .reconstruction_factory
                    .ok_or_else(|| anyhow::anyhow!("no reconstruction provider installed"))?;
                let mut provider = factory(request)?;
                let device = VulkanDevice::with_extensions(
                    surface,
                    cfg.trace.clone(),
                    cfg.validation.clone(),
                    Some(provider.as_mut()),
                )?;
                let resolve = Reconstruction::initialize(
                    provider,
                    engine_render_core::reconstruction::NativeDeviceHandle::new(device.clone()),
                    request,
                    output,
                )?;
                Ok((device, resolve))
            };
            match open() {
                Ok((device, session)) => {
                    eprintln!(
                        "[Reconstruction] {} {:?} {}x{} -> {}x{}",
                        session.name().unwrap(),
                        request.quality,
                        session.input[0],
                        session.input[1],
                        output[0],
                        output[1]
                    );
                    return Ok((device, session));
                }
                Err(e) => eprintln!(
                    "[Reconstruction] {request:?} unavailable, using native TAA and configured denoisers: {e:#}"
                ),
            }
        }
        Ok((
            VulkanDevice::with_diagnostics(surface, cfg.trace.clone(), cfg.validation.clone())?,
            Reconstruction::native(output),
        ))
    }

    /// Create an interactive `EngineRuntime` bound to a live native `ViewportSurface` (`VulkanSwapchain`).
    pub fn new_with_surface(
        cfg: EngineConfig,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
    ) -> Result<Self> {
        let (device, resolve) = Self::create_device(&cfg, true)?;
        let swapchain = VulkanSwapchain::new(
            Arc::clone(&device),
            window_handle,
            display_handle,
            [cfg.width, cfg.height],
        )?;
        Self::new_with_device(cfg, device, Some(swapchain), resolve)
    }

    fn new_with_device(
        mut cfg: EngineConfig,
        device: Arc<VulkanDevice>,
        swapchain: Option<VulkanSwapchain>,
        reconstruction: Reconstruction,
    ) -> Result<Self> {
        cfg.render.reconstruction = reconstruction.request;
        let assets = AssetRegistry::new();
        // Single unified `WorkerPool` shared by GT & RT: `WorkerCommandPools` allocates
        // `workers.total_slots()` pools (`0..worker_count` per pool thread + calling-thread slot),
        // and each worker executes at most one task at a time so Vulkan pool ownership remains
        // strictly 1:1 lock-free while eliminating dual-pool thread oversubscription.
        let avail_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8);
        let affinity = if avail_cores >= (cfg.worker_threads + 2) * 2 {
            CoreAffinityPolicy::SpreadPhysical(2)
        } else {
            CoreAffinityPolicy::None
        };
        let workers = Arc::new(WorkerPool::from_config(
            PoolConfig::new("engine-worker", cfg.worker_threads)
                .with_trace(cfg.trace.clone())
                .with_affinity(affinity),
        ));
        cfg.simulation.validate()?;
        let io = engine_jobs::io::IoPool::new(cfg.streaming.io_workers, cfg.trace.clone())?;
        let mut world = World::new(cfg.streaming, cfg.world_arena_mib)?;
        simulation::register_runtime_ecs_metadata(&mut world);
        world.set_io_pool(&io);
        if let Some(dir) = &cfg.dag_cache_dir {
            world.insert_resource(engine_world::static_scene::ReductionCache::new(dir));
        }
        world.insert_resource(cfg.simulation);
        world.insert_resource(SceneQueries::default());
        world.insert_resource(AnimationEvents::default());
        world.insert_resource(PhysicsFeedback::default());
        let physics_thread = PhysicsThread::with_trace(RapierBackend::new(), cfg.trace.clone())?;
        let render_thread = RenderThread::spawn(
            Arc::clone(&device),
            Arc::clone(&assets),
            Arc::clone(&workers),
            &cfg,
            swapchain,
            io.clone(),
            reconstruction.clone(),
        )?;

        let uaf_stack = TraitStack::default();

        let mut runtime = Self {
            world,
            higen: None,
            io,
            simulation_origin: None,
            synchronous_streaming: false,
            assets,
            workers,
            physics_thread,
            render_thread,
            reconstruction,
            render_config: RenderConfig {
                options: cfg.render,
                rdg: cfg.rdg,
                ..Default::default()
            },
            clock: EngineClock::default(),
            agents: Default::default(),
            world_graph: WorldSystemGraph::default(),
            contact_scratch: Default::default(),
            systems: Schedule::default(),
            animation: AnimationScratch::default(),
            locomotion_sets: HashMap::new(),
            evaluated_poses: 0,
            uaf_stack,
            bodies: BodyBindings::default(),
            last_physics_output: PhysicsOutputBuffer::default(),
            single_step_consumed: false,
            extraction_cache: ExtractionCache::default(),
            extractors: crate::default_world_extractors(),
            prev_view_proj: Mat4::IDENTITY,
            prev_camera_world_pos: DVec3::ZERO,
            prev_stream_view: DVec3::ZERO,
            last_foliage_pose: Vec::new(),
            selected_entity: None,
            inspected_chunk_target: None,
            ui_commands: crate::UiCommandRegistry::default(),
            installed_plugins: Vec::new(),
            cached_chunk_summary: Arc::default(),
            day_cycle_enabled: true,
            tour_enabled: true,
            use_scene_camera: false,
            hour_override: None,
            viewport_extent: [cfg.width, cfg.height],
            camera_fly_speed: 24.0,
            environment_controls: engine_telemetry::EnvironmentControls::default(),
            frame_timeline: engine_telemetry::FrameTimelineHistory::default(),
            last_frame_instant: None,
            smoothed_wall_ms: 16.6,
        };
        runtime.add_plugin(crate::DefaultUiPlugin)?;
        Ok(runtime)
    }

    /// Install an [`crate::EnginePlugin`] onto this runtime (rejects duplicate plugin names).
    pub fn add_plugin(&mut self, plugin: impl crate::EnginePlugin) -> Result<()> {
        let name = plugin.name();
        anyhow::ensure!(
            !self.installed_plugins.contains(&name),
            "duplicate EnginePlugin {name:?}"
        );
        plugin.build(self)?;
        self.installed_plugins.push(name);
        Ok(())
    }

    pub fn has_plugin(&self, name: &str) -> bool {
        self.installed_plugins.contains(&name)
    }

    /// Register a typed [`crate::UiCommand`] handler dispatched by `drain_ui_commands`.
    pub fn register_ui_command_handler<T: Send + Sync + 'static>(
        &mut self,
        handler: impl FnMut(&mut EngineRuntime, T) + Send + Sync + 'static,
    ) {
        self.ui_commands.register::<T>(handler);
    }

    /// Read the authoritative per-module simulation activation bands from `World` resources.
    pub fn simulation(&self) -> crate::SimulationActivationConfig {
        self.world
            .resource::<crate::SimulationActivationConfig>()
            .copied()
            .unwrap_or_default()
    }

    /// Validate and update `SimulationActivationConfig` in `World` resources, automatically
    /// stamping its resource change tick so sleeping agent rings re-evaluate immediately.
    pub fn set_simulation(&mut self, cfg: crate::SimulationActivationConfig) -> Result<()> {
        cfg.validate()?;
        if let Some(slot) = self
            .world
            .resource_mut::<crate::SimulationActivationConfig>()
        {
            *slot = cfg;
        } else {
            self.world.insert_resource(cfg);
        }
        Ok(())
    }

    /// Wait until all pipelined RenderThread + RhiThread + GPU frames have completed.
    pub fn flush_gpu(&mut self) -> Result<()> {
        self.render_thread.flush()
    }

    /// Register immediately in authored order, including relative ordering
    /// with other bodies. Deferred scene edits use NpcAgent::enqueue.
    pub fn add_agent(&mut self, npc: NpcAgent) -> bool {
        let id = npc.entity;
        if !simulation::bind_agent(&mut self.world, npc) {
            return false;
        }
        self.bodies.queue_spawn(id);
        true
    }

    pub fn register_physics_body(&mut self, spawn: PhysicsBodySpawn) {
        self.bodies.register(&mut self.world, spawn);
    }

    /// Install a runtime `engine-procgen` `HiGen` procedural scatter layer mounting into `FastGeoPage`s.
    pub fn install_higen(&mut self, runtime: crate::higen::HiGenRuntime) {
        self.higen = Some(runtime);
    }

    pub fn higen_stats(&self) -> crate::higen::HiGenRuntimeStats {
        self.higen
            .as_ref()
            .map_or(Default::default(), |h| h.stats())
    }

    /// Stable registration order for deterministic outputs. Each id still
    /// requires a generation check when the world is edited between ticks.
    pub fn agent_ids(&self) -> &[EntityId] {
        self.world
            .resource::<simulation::AgentRoster>()
            .map_or(&[], |r| r.0.as_slice())
    }
    pub fn npcs(&self) -> impl Iterator<Item = AgentView<'_>> {
        let ids = self.agent_ids();
        let mut activity = self.world.column_reader::<AgentActivity>();
        let mut movers = self.world.column_reader::<MoverComponent>();
        let mut poses = self.world.column_reader::<UafInstance>();
        ids.iter().enumerate().filter_map(move |(slot, &id)| {
            (activity(id)?.slot == slot).then_some(())?;
            Some(AgentView {
                entity: id,
                mover: movers(id)?,
                uaf: poses(id)?,
            })
        })
    }
    pub fn pose_publication(&self) -> PosePublicationStats {
        self.animation.publication.stats
    }
    pub fn agent_counts(&self) -> crate::AgentCounts {
        self.agents.counts
    }
    pub fn agent(&self, id: EntityId) -> Option<AgentView<'_>> {
        let slot = self.world.component::<AgentActivity>(id)?.slot;
        (self.agent_ids().get(slot) == Some(&id)).then_some(())?;
        Some(AgentView {
            entity: id,
            mover: self.world.component(id)?,
            uaf: self.world.component(id)?,
        })
    }
    pub fn frame_time(&self) -> FrameTime {
        self.clock.current()
    }

    /// Execute one full end-to-end engine tick across GT -> Physics -> Workers -> RT -> RHI!
    pub fn step_frame(
        &mut self,
        camera: CameraSnapshot,
        input: FrameInput,
        readback_rgba: bool,
        bridge: Option<&mut EngineBridgeEnd>,
        celestial_phase: &str,
    ) -> Result<FrameOutcome> {
        let gt_start = Instant::now();
        self.validate_systems()?;
        let time = self.clock.advance(input);
        self.workers.set_frame_index(time.frame_id);
        let trace = self.workers.trace.clone();
        let tr = trace.frame(time.frame_id);
        let _game = tr.span("Frame", "Game");
        tr.step(time.steps.last_step).mark(
            "Clock",
            "FramePlan",
            &[("steps", u64::from(time.steps.count))],
        );
        let ctx = SystemContext {
            time,
            step_id: None,
            simulation_origin: self
                .simulation_origin
                .or_else(|| {
                    let actor = self.world.resource::<crate::SceneControls>()?.actor;
                    self.world
                        .component::<MoverComponent>(actor)
                        .map(|m| m.state.position)
                })
                .unwrap_or(camera.world_pos),
        };
        let recycled_physics = self.physics_thread.take_recycled_input();
        let mut frame = Frame::new(ctx, &camera, recycled_physics);
        self.run_world(&mut frame)?;
        if let Some(controls) = self.world.resource_mut::<crate::SceneControls>() {
            controls.finish_frame(time.input.dt() > 0.);
        }
        let snapshot = frame
            .snapshot
            .take()
            .ok_or_else(|| anyhow::anyhow!("ExtractSnapshot did not publish a frame"))?;
        let stream_stats = &frame.stream;
        let query_stamp = frame.query_stamp;
        let simulation_stamp = frame.simulation_stamp;
        if tr.enabled() {
            if let Some(q) = query_stamp {
                tr.step(q.steps.last_step).mark(
                    "Physics",
                    "QueryReady",
                    &[("source_frame", q.frame_id)],
                );
            }
            if let Some(sim) = simulation_stamp {
                tr.step(sim.steps.last_step).mark(
                    "Physics",
                    "Consume",
                    &[("source_frame", sim.submission_frame)],
                );
            }
            tr.mark(
                "World",
                "Streaming",
                &[
                    ("activated", stream_stats.activated_chunks.into()),
                    ("loaded", stream_stats.loaded_chunks.into()),
                    ("unloaded", stream_stats.unloaded_blueprints.into()),
                    ("skipped", stream_stats.skipped_updates.into()),
                    ("fast_geo_pages", stream_stats.fast_geo_pages.into()),
                    ("hlod_visible", stream_stats.hlod_visible_pages.into()),
                    ("hlod_prewarm", stream_stats.hlod_prewarm_pages.into()),
                    ("deferred", stream_stats.deferred_transitions.into()),
                ],
            );
        }
        let rendered_view = (snapshot.camera.world_pos, snapshot.camera.target);
        let active_lights = snapshot.scene.lights.len() as u32;
        let gt_ms = gt_start.elapsed().as_secs_f32() * 1000.0;

        // Readback waits for this frame. Interactive frames can overlap the renderer.
        let (metrics, rgba8) =
            self.render_thread
                .render_frame(snapshot, self.render_config, readback_rgba)?;

        // Close the GT <-> RT HLOD GPU residency feedback loop incrementally (UE 5.10 5-frame warmup),
        // strictly gated on `fresh_delivery` so stale cached metrics are never applied twice after flush.
        if metrics.fresh_delivery
            && metrics.frame_id > 0
            && let Some(index) = self.world.representation_index_mut()
        {
            index.apply_resident_page_deltas(
                &metrics.resident_static_entered,
                &metrics.resident_static_exited,
            );
        }

        let outcome = FrameOutcome {
            rendered_view,
            time,
            query_stamp,
            simulation_stamp,
            timings: frame.timings,
            metrics,
            gt_ms,
            rgba8,
            contacts_this_frame: frame.contacts,
        };
        if let Some(bridge) = bridge {
            self.publish_telemetry(bridge, &frame, &outcome, active_lights, celestial_phase);
        }
        // Advance message retention epoch once per frame (2-frame double-buffered retention).
        self.world.advance_message_epoch();
        Ok(outcome)
    }
}

impl engine_sim::SceneHost for EngineRuntime {
    fn world(&mut self) -> &mut World {
        &mut self.world
    }
    fn assets(&self) -> Arc<AssetRegistry> {
        Arc::clone(&self.assets)
    }
    fn render_config(&mut self) -> &mut RenderConfig {
        &mut self.render_config
    }
    fn register_physics_body(&mut self, body: PhysicsBodySpawn) {
        self.register_physics_body(body);
    }
    fn install_higen(&mut self, runtime: crate::HiGenRuntime) {
        self.install_higen(runtime);
    }
    fn world_graph(&mut self) -> &mut WorldSystemGraph {
        &mut self.world_graph
    }
    fn systems(&mut self) -> &mut Schedule {
        &mut self.systems
    }
    fn add_agent(&mut self, npc: NpcAgent) {
        self.add_agent(npc);
    }
    fn set_simulation_activation(
        &mut self,
        activation: crate::SimulationActivationConfig,
    ) -> Result<()> {
        self.set_simulation(activation)
    }
    fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    ) {
        self.locomotion_sets.insert(skeleton.id, (bank, stack));
    }
    fn add_extractor(&mut self, extractor: Box<dyn crate::WorldExtractor>) {
        self.extractors.push(extractor);
    }
}

/// Load a [`engine_sim::ScenePackage`] into a fresh GPU-backed [`EngineRuntime`].
/// A failed build cleanly drops the incomplete runtime.
pub fn load_scene<S>(
    package: &crate::scene::ScenePackage<S>,
    mut config: EngineConfig,
    assets: &Path,
    npcs: usize,
    create: impl FnOnce(EngineConfig) -> Result<EngineRuntime>,
) -> Result<(EngineRuntime, S)> {
    config.streaming = package.streaming_config();
    config.simulation = package.simulation_config();
    let trace = config.trace.clone();
    let startup = trace.startup();
    let _total = startup.span("Startup", "LoadScene");
    let mut runtime = {
        let _scope = startup.span("Startup", "CreateRuntime");
        create(config)?
    };
    let io = runtime.io.clone();
    let state = package.load_into(&mut runtime, &io, assets, npcs, Some(&trace))?;
    runtime
        .validate_systems()
        .with_context(|| format!("compiling scene {}", package.label()))?;
    Ok((runtime, state))
}
