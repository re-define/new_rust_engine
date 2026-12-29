//! GPU Composition Root Runtime (`EngineRuntime`): composes pure-CPU [`engine_sim::SimRuntime`]
//! with [`RenderThread`], [`Reconstruction`], [`StudioState`], and full-lifecycle [`EnginePlugin`]s.

mod inspection;
mod types;
pub use engine_sim::{AgentGraphStep, PosePublicationStats};
pub use types::{
    AgentBehavior, AgentController, AgentMotion, AgentUpdate, AgentView, AnimationEvents,
    EngineConfig, FrameOutcome, FrameTimings, MoverUafCheckpoint, NpcAgent, NpcMoverSystem,
    PreparedSurface,
};

use crate::plugin::PluginApp;
use crate::render_thread::{RenderThread, RenderThreadMetrics};
use crate::studio::StudioState;
use crate::telemetry::EngineBridgeEnd;
use anyhow::{Context, Result};
use engine_assets::{AssetRegistry, SkeletonAsset};
use engine_core::AssetHandle;
use engine_core::time::FrameInput;
use engine_physics::PhysicsBodySpawn;
use engine_render_core::reconstruction::{Reconstruction, ReconstructionMode};
use engine_render_core::{CameraSnapshot, CloudMode, RenderConfig};
use engine_rhi_vulkan::{SwapchainConfig, VulkanDevice, VulkanSwapchain};
pub use engine_sim::graph::{BuiltinStep, WorldSystemGraph, wprod, wsys};
pub use engine_sim::{
    ExtractionCache, PhysicsFeedback, QueryStamp, RenderWorld, SceneQueries, SimConfig,
    SimFrameOutcome, SimRuntime, SimStepOptions, SkinSlices, SnapshotInput,
};
use engine_uaf::{MotionBank, TraitStack};
use engine_world::{Schedule, World};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::Arc;

/// Top-level 4-Thread GPU Engine Composition Root (`SimRuntime` + `RenderThread` + `StudioState`).
pub struct EngineRuntime {
    /// Pure-CPU Game-Thread simulation & extraction engine (`World`, `PhysicsThread`, `WorkerPool`,
    /// `AssetRegistry`, Mover/UAF, `ExtractionCache`, `WorldSystemGraph`).
    pub sim: SimRuntime,
    pub render_thread: RenderThread,
    pub reconstruction: Reconstruction,
    /// Interactive Studio / Editor UI selection, chunk inspection, and frame timeline state.
    pub studio: StudioState,
    pub(crate) ui_commands: crate::UiCommandRegistry,
    installed_plugins: Vec<&'static str>,
}

impl Deref for EngineRuntime {
    type Target = SimRuntime;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.sim
    }
}

impl DerefMut for EngineRuntime {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sim
    }
}

impl EngineRuntime {
    pub fn new(cfg: EngineConfig, swapchain: Option<VulkanSwapchain>) -> Result<Self> {
        let enable_surface = swapchain.is_some();
        let (device, resolve) = Self::create_device(&cfg, enable_surface)?;
        Self::new_with_device(cfg, device, swapchain, resolve)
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
    pub fn new_with_prepared_surface(
        cfg: EngineConfig,
        mut surface: PreparedSurface,
    ) -> Result<Self> {
        surface
            .reconstruction
            .resize_native([cfg.width.max(16), cfg.height.max(16)]);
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
        let surface = Self::prepare_surface(
            &cfg,
            window_handle,
            display_handle,
            SwapchainConfig::default(),
        )?;
        Self::new_with_device(
            cfg,
            surface.device,
            Some(surface.swapchain),
            surface.reconstruction,
        )
    }

    fn new_with_device(
        mut cfg: EngineConfig,
        device: Arc<VulkanDevice>,
        swapchain: Option<VulkanSwapchain>,
        reconstruction: Reconstruction,
    ) -> Result<Self> {
        cfg.render.reconstruction = reconstruction.request;
        let startup_plugins = std::mem::take(&mut cfg.plugins);

        // Assemble RenderSystemGraph and run every startup plugin's `build_render` hook BEFORE
        // RenderThread validates and packs transient lifetimes.
        let mut pipeline = (cfg.pipeline)();
        for plugin in &startup_plugins {
            plugin
                .build_render(&mut pipeline)
                .with_context(|| format!("EnginePlugin::build_render({})", plugin.name()))?;
        }

        let assets = AssetRegistry::new();
        let (workers, io) = engine_sim::create_default_pools(
            cfg.worker_threads,
            cfg.streaming.io_workers,
            &cfg.trace,
        )?;
        let sim_cfg = SimConfig {
            trace: cfg.trace.clone(),
            render: cfg.render,
            rdg: cfg.rdg,
            worker_threads: cfg.worker_threads,
            world_arena_mib: cfg.world_arena_mib,
            streaming: cfg.streaming,
            simulation: cfg.simulation,
            dag_cache_dir: cfg.dag_cache_dir.clone(),
        };
        let sim = SimRuntime::new_with_shared(
            sim_cfg,
            Arc::clone(&assets),
            io.clone(),
            Arc::clone(&workers),
        )?;
        let render_thread = RenderThread::spawn(
            Arc::clone(&device),
            assets,
            workers,
            &cfg,
            pipeline,
            swapchain,
            io,
            reconstruction.clone(),
        )?;

        let mut runtime = Self {
            sim,
            render_thread,
            reconstruction,
            studio: StudioState::new([cfg.width, cfg.height]),
            ui_commands: crate::UiCommandRegistry::default(),
            installed_plugins: Vec::new(),
        };
        runtime.add_plugin(crate::DefaultUiPlugin)?;
        for plugin in startup_plugins {
            runtime.install_plugin_ref(plugin.as_ref())?;
        }
        Ok(runtime)
    }

    fn install_plugin_ref(&mut self, plugin: &dyn crate::EnginePlugin) -> Result<()> {
        let name = plugin.name();
        anyhow::ensure!(
            !self.installed_plugins.contains(&name),
            "duplicate EnginePlugin {name:?}"
        );
        {
            let mut app = PluginApp::new(self);
            plugin
                .build(&mut app)
                .with_context(|| format!("EnginePlugin::build({name})"))?;
        }
        self.installed_plugins.push(name);
        Ok(())
    }

    /// Install an [`crate::EnginePlugin`] onto this live runtime (GT/ECS/Extractor/UI hooks;
    /// reject duplicate plugin names). For plugins that also register `RenderSystem`s, attach
    /// them via [`EngineConfig::with_plugin`] so `build_render` runs before `RenderThread` startup.
    pub fn add_plugin(&mut self, plugin: impl crate::EnginePlugin) -> Result<()> {
        self.install_plugin_ref(&plugin)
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

    /// Wait until all pipelined RenderThread + RhiThread + GPU frames have completed.
    pub fn flush_gpu(&mut self) -> Result<()> {
        self.finish_async_feedback()?;
        self.render_thread.flush()
    }

    // A flush has no FrameOutcome, and a synchronous request returns the new
    // frame only. In both cases apply the older reply before it is overwritten.
    fn finish_async_feedback(&mut self) -> Result<()> {
        if self.render_thread.collect_pending()?.is_some() {
            apply_static_feedback(&mut self.sim.world, self.render_thread.latest_metrics());
        }
        Ok(())
    }

    /// Preserve the swapchain on failure at any stage before publishing a new scene.
    pub fn recover_scene_switch(self, error: anyhow::Error) -> SceneSwitchError {
        match self.into_prepared_surface() {
            Ok(surface) => SceneSwitchError {
                error,
                surface: Some(Box::new(surface)),
            },
            Err(recovery) => SceneSwitchError {
                error: error.context(format!("surface recovery also failed: {recovery:#}")),
                surface: None,
            },
        }
    }

    /// Cleanly tear down the current scene's simulation and GPU caches while preserving the live
    /// Vulkan device, swapchain, and reconstruction session so a new scene project can load
    /// immediately into the same Studio window.
    pub fn into_prepared_surface(self) -> Result<PreparedSurface> {
        let device = self.render_thread.device();
        let reconstruction = self.reconstruction;
        let swapchain = self
            .render_thread
            .into_swapchain()?
            .context("runtime does not own an interactive swapchain")?;
        drop(self.sim);
        Ok(PreparedSurface {
            device,
            swapchain,
            reconstruction,
        })
    }

    /// Execute one full end-to-end engine tick across GT (`SimRuntime`) -> Physics -> Workers -> RT -> RHI!
    pub fn step_frame(
        &mut self,
        camera: CameraSnapshot,
        input: FrameInput,
        readback_rgba: bool,
        bridge: Option<&mut EngineBridgeEnd>,
        celestial_phase: &str,
    ) -> Result<FrameOutcome> {
        let hour_of_day = camera.hour_of_day;
        let wind_strength = camera.wind_strength;
        let recycled_buffers = self.render_thread.take_buffers();
        let reconstruction = &self.reconstruction;
        let mut sim_out = self.sim.step_frame(
            camera,
            input,
            SimStepOptions {
                selected_entity: self.studio.selected_entity,
                use_scene_camera: self.studio.use_scene_camera,
                recycled_buffers,
            },
            |cam, frame_id| reconstruction.prepare_camera(cam, frame_id),
        )?;

        if bridge.is_some() || self.studio.hud.visible {
            self.studio.sample_wall_time();
        }
        if self.studio.hud.visible {
            self.compose_hud(&mut sim_out);
        }

        let rendered_view = (
            sim_out.snapshot.camera.world_pos,
            sim_out.snapshot.camera.target,
        );
        let active_lights = sim_out.snapshot.scene.lights.len() as u32;

        let mut render_config = self.sim.render_config;
        render_config.capture_timeline |= self.studio.panel == Some("timeline");
        if let Some(cov) = self.studio.cloud_override {
            apply_cloud_coverage(&mut render_config, cov);
            if render_config.stylized.shadow_tint_sky[3] > 0.5 {
                render_config.stylized.sky_zenith_cloud[3] = cov;
            }
        }

        if readback_rgba || render_config.capture_graph {
            self.finish_async_feedback()?;
        }
        let (metrics, rgba8) =
            self.render_thread
                .render_frame(sim_out.snapshot, render_config, readback_rgba)?;

        if metrics.fresh_delivery {
            apply_static_feedback(&mut self.sim.world, &metrics);
        }

        let outcome = FrameOutcome {
            rendered_view,
            time: sim_out.time,
            query_stamp: sim_out.query_stamp,
            simulation_stamp: sim_out.simulation_stamp,
            timings: sim_out.timings,
            metrics,
            gt_ms: sim_out.gt_ms,
            rgba8,
            contacts_this_frame: sim_out.contacts_this_frame,
        };
        if let Some(bridge) = bridge {
            self.publish_telemetry(
                bridge,
                inspection::TelemetryFrameContext {
                    stream_stats: &sim_out.stream,
                    hour_of_day,
                    wind_strength,
                    active_npcs: sim_out.active_npcs,
                    outcome: &outcome,
                    active_lights,
                    celestial_phase,
                },
            );
        }
        // Advance message retention epoch once per frame (2-frame double-buffered retention).
        self.sim.world.advance_message_epoch();
        Ok(outcome)
    }

    /// Preserve custom artwork from WorldExtractor producers. Cloning happens only
    /// when a producer still shares the frame, never for diagnostics alone.
    fn compose_hud(&self, frame: &mut SimFrameOutcome) {
        let stream = &frame.stream;
        let frame_ms = self.studio.smoothed_wall_ms;
        let data = crate::HudReadout {
            fps: 1000. / frame_ms,
            frame_ms,
            entities: stream.total_entities,
            total_agents: self.sim.agent_ids().len() as u32,
            active_agents: self.sim.agent_counts().active as u32,
            activated: stream.activated_chunks,
            loaded: stream.loaded_chunks,
            unloaded: stream.unloaded_blueprints,
            pending_reads: stream.pending_reads,
            pending_bytes: stream.pending_read_bytes,
            ready_bytes: stream.ready_bytes,
            deferred: stream.deferred_transitions,
        };
        let packets = &mut frame.snapshot.extensions;
        let mut hud = packets.remove::<crate::HudFrame>().unwrap_or_default();
        Arc::make_mut(&mut hud).draw_diagnostics(self.reconstruction.output, self.studio.hud, data);
        if !hud.is_empty() {
            packets.insert_arc(hud);
        }
    }
}

pub(crate) fn apply_cloud_coverage(render_config: &mut RenderConfig, cov: f32) {
    render_config.atmosphere.cloud_layer[2] = cov;
    render_config.options.clouds = if cov > 0.01 {
        CloudMode::Scene
    } else {
        CloudMode::Clear
    };
}

fn apply_static_feedback(world: &mut World, metrics: &RenderThreadMetrics) {
    if let Some(index) = world.representation_index_mut() {
        index.apply_resident_page_deltas(
            &metrics.resident_static_entered,
            &metrics.resident_static_exited,
        );
    }
}

impl engine_sim::SceneHost for EngineRuntime {
    fn world(&mut self) -> &mut World {
        self.sim.world()
    }
    fn assets(&self) -> Arc<AssetRegistry> {
        self.sim.assets()
    }
    fn render_config(&mut self) -> &mut RenderConfig {
        self.sim.render_config()
    }
    fn register_physics_body(&mut self, body: PhysicsBodySpawn) {
        self.sim.register_physics_body(body);
    }
    fn install_higen(&mut self, runtime: crate::HiGenRuntime) {
        self.sim.install_higen(runtime);
    }
    fn world_graph(&mut self) -> &mut WorldSystemGraph {
        self.sim.world_graph()
    }
    fn systems(&mut self) -> &mut Schedule {
        self.sim.systems()
    }
    fn add_agent(&mut self, npc: NpcAgent) {
        self.sim.add_agent(npc);
    }
    fn set_simulation_activation(
        &mut self,
        activation: crate::SimulationActivationConfig,
    ) -> Result<()> {
        self.sim.set_simulation_activation(activation)
    }
    fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    ) {
        self.sim.set_locomotion_for_skeleton(skeleton, bank, stack);
    }
    fn add_extractor(&mut self, extractor: Box<dyn crate::WorldExtractor>) {
        self.sim.add_extractor_boxed(extractor);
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
    let state = build_scene(&mut runtime, package, assets, npcs, &trace)?;
    Ok((runtime, state))
}

fn build_scene<S>(
    runtime: &mut EngineRuntime,
    package: &crate::scene::ScenePackage<S>,
    assets: &Path,
    npcs: usize,
    trace: &crate::Trace,
) -> Result<S> {
    let io = runtime.io.clone();
    let state = package.load_into(runtime, &io, assets, npcs, Some(trace))?;
    runtime
        .validate_systems()
        .with_context(|| format!("compiling scene {}", package.label()))?;
    Ok(state)
}

/// Recoverable error returned by [`load_scene_with_surface`], preserving the live
/// [`PreparedSurface`] whenever scene building or validation fails so interactive Studio
/// can roll back to the previous scene instead of dropping the swapchain.
pub struct SceneSwitchError {
    pub error: anyhow::Error,
    pub surface: Option<Box<PreparedSurface>>,
}

/// Transactional scene loader for interactive hot-switching: consumes a live [`PreparedSurface`]
/// to construct a new [`EngineRuntime`] and load `package`. If scene building or system validation
/// fails (e.g., malformed `scene.json` or missing external glTF), the live [`PreparedSurface`] is
/// safely recovered inside [`SceneSwitchError::surface`].
pub fn load_scene_with_surface<S>(
    package: &crate::scene::ScenePackage<S>,
    mut config: EngineConfig,
    surface: PreparedSurface,
    assets: &Path,
    npcs: usize,
) -> std::result::Result<(EngineRuntime, S), SceneSwitchError> {
    config.streaming = package.streaming_config();
    config.simulation = package.simulation_config();
    let trace = config.trace.clone();
    let startup = trace.startup();
    let _total = startup.span("Startup", "LoadScene");
    let mut runtime = match EngineRuntime::new_with_prepared_surface(config, surface) {
        Ok(rt) => rt,
        Err(error) => {
            return Err(SceneSwitchError {
                error,
                surface: None,
            });
        }
    };
    match build_scene(&mut runtime, package, assets, npcs, &trace) {
        Ok(state) => Ok((runtime, state)),
        Err(error) => Err(runtime.recover_scene_switch(error)),
    }
}
