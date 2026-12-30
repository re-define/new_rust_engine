//! Scene loading, `SceneHost` forwarding, and transactional surface-preserving hot-switching.

use super::{EngineConfig, EngineRuntime, NpcAgent, PreparedSurface, WorldSystemGraph};
use anyhow::{Context, Result};
use engine_assets::{AssetRegistry, SkeletonAsset};
use engine_core::AssetHandle;
use engine_physics::PhysicsBodySpawn;
use engine_render_core::RenderConfig;
use engine_uaf::{MotionBank, TraitStack};
use engine_world::{Schedule, World};
use std::path::Path;
use std::sync::Arc;

impl EngineRuntime {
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
