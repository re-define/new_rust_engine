//! Shared scene paths and the same runtime loader for headless and WSI tests.

use anyhow::Result;
use engine_render_api::reconstruction::ReconstructionFactory;
use engine_runtime::assets::ArchiveDirs;
use engine_runtime::scene::{SceneClock, ScenePackage, SceneRegistry};
use engine_runtime::{EngineConfig, EngineRuntime};
use std::path::{Path, PathBuf};

pub type StudioScene = ScenePackage<SceneClock>;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

pub fn assets() -> PathBuf {
    root().join("assets")
}

pub fn scratch() -> Result<tempfile::TempDir> {
    let dir = root().join("target/tmp");
    std::fs::create_dir_all(&dir)?;
    Ok(tempfile::Builder::new()
        .prefix("gpu-cells-")
        .tempdir_in(dir)?)
}

pub fn catalog() -> Result<SceneRegistry<SceneClock>> {
    let mut registry = SceneRegistry::default();
    scene_afterlight::register(&mut registry)?;
    scene_meadow::register(&mut registry)?;
    Ok(registry)
}

pub fn afterlight() -> Result<StudioScene> {
    catalog()?.open(root().join("scenes/afterlight"))
}

pub fn meadow() -> Result<StudioScene> {
    catalog()?.open(root().join("scenes/meadow"))
}

#[derive(Default)]
pub struct StudioRun {
    pub size: [u32; 2],
    pub npcs: usize,
    pub hour: Option<f32>,
    pub render: engine_render_api::RenderOptions,
    pub validation: engine_runtime::ResourceValidation,
}

impl StudioRun {
    pub fn load_offscreen(&self, scene: &StudioScene) -> Result<(EngineRuntime, SceneClock)> {
        self.load_with(scene, render_ngx::create, |cfg| {
            EngineRuntime::new(cfg, None)
        })
    }

    pub fn load_with(
        &self,
        scene: &StudioScene,
        factory: ReconstructionFactory,
        create: impl FnOnce(EngineConfig) -> Result<EngineRuntime>,
    ) -> Result<(EngineRuntime, SceneClock)> {
        let assets = assets();
        let [width, height] = self.size;
        let cfg = EngineConfig {
            render: self.render,
            reconstruction_factory: Some(factory),
            validation: self.validation.clone(),
            width,
            height,
            dag_dirs: ArchiveDirs::cache(assets.join(ArchiveDirs::DEV_DAG_DIR)),
            ..Default::default()
        };
        let (mut engine, clock) =
            engine_runtime::load_scene(scene, cfg, &assets, self.npcs, create)?;
        if let Some(hour) = self.hour {
            engine.studio.hour_override = Some(hour.rem_euclid(24.));
            engine.studio.day_cycle_enabled = false;
        }
        Ok((engine, clock))
    }
}
