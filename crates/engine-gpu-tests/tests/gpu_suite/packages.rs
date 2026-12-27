//! Lightweight headless scene composition helpers for GPU integration tests.

use anyhow::Result;
use engine_runtime::scene::{SceneClock, ScenePackage, SceneRegistry};
use engine_runtime::{EngineConfig, EngineRuntime};
use std::path::Path;

pub type StudioScene = ScenePackage<SceneClock>;

pub fn catalog() -> Result<SceneRegistry<SceneClock>> {
    let mut registry = SceneRegistry::default();
    scene_afterlight::register(&mut registry)?;
    scene_meadow::register(&mut registry)?;
    Ok(registry)
}

#[derive(Clone, Copy, Default)]
pub struct EffectOverrides {
    pub clouds: Option<engine_render_api::CloudMode>,
    pub particles: Option<engine_render_api::ParticleMode>,
    pub pcg: Option<engine_render_api::PcgMode>,
}

#[derive(Clone, Default)]
pub struct StudioRun {
    pub size: [u32; 2],
    pub npcs: usize,
    pub hour: Option<f32>,
    pub render: engine_render_api::RenderOptions,
    pub debug_view: engine_runtime::telemetry::DebugViewId,
    pub overrides: EffectOverrides,
    pub rdg: engine_render_api::RdgDebugConfig,
    pub trace: engine_runtime::Trace,
    pub validation: engine_runtime::ResourceValidation,
}

pub fn config(assets: &Path, run: &StudioRun) -> EngineConfig {
    let [width, height] = run.size;
    EngineConfig {
        render: run.render,
        rdg: run.rdg,
        reconstruction_factory: Some(render_ngx::create),
        trace: run.trace.clone(),
        validation: run.validation.clone(),
        width,
        height,
        dag_cache_dir: Some(assets.join("baked_dag")),
        ..Default::default()
    }
}

impl StudioRun {
    pub fn set_clock(&self, engine: &mut EngineRuntime) {
        if let Some(hour) = self.hour {
            engine.studio.hour_override = Some(hour.rem_euclid(24.));
            engine.studio.day_cycle_enabled = false;
        }
        engine.render_config.debug_view = self.debug_view;
        engine.studio.environment_controls.debug_view = self.debug_view;
        let opts = &mut engine.render_config.options;
        if let Some(clouds) = self.overrides.clouds {
            opts.clouds = clouds;
        }
        if let Some(particles) = self.overrides.particles {
            opts.particles = particles;
        }
        if let Some(pcg) = self.overrides.pcg {
            opts.pcg = pcg;
        }
    }
}

pub fn load_offscreen(
    scene: &StudioScene,
    assets: &Path,
    run: &StudioRun,
) -> Result<(EngineRuntime, SceneClock)> {
    let (mut engine, clock) =
        engine_runtime::load_scene(scene, config(assets, run), assets, run.npcs, |cfg| {
            EngineRuntime::new(cfg, None)
        })?;
    run.set_clock(&mut engine);
    Ok((engine, clock))
}
