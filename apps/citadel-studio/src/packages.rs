//! Studio composition root. Only this file links the built-in builders.
use anyhow::Result;
use engine_runtime::{
    EngineConfig, EngineRuntime,
    scene::{ScenePackage, SceneRegistry},
};
use scene_shared::SceneClock;
use std::path::{Path, PathBuf};

pub type StudioScene = ScenePackage<SceneClock>;

/// Interactive, recorded and benchmark frames share the scene's active camera.
pub fn scene_view(
    scene: &StudioScene,
    engine: &EngineRuntime,
    progress: f32,
) -> (glam::DVec3, glam::DVec3) {
    engine
        .world
        .resource::<engine_runtime::SceneControls>()
        .map_or_else(|| scene.sample_camera(progress), |c| c.view)
}

pub fn catalog() -> Result<SceneRegistry<SceneClock>> {
    let mut registry = SceneRegistry::default();
    scene_highpass::register(&mut registry)?;
    scene_greenreach::register(&mut registry)?;
    scene_traversal::register(&mut registry)?;
    Ok(registry)
}

pub fn resolve_root(folder: &str) -> PathBuf {
    if Path::new(folder).is_dir() {
        return PathBuf::from(folder);
    }
    if let Ok(exe) = std::env::current_exe() {
        for parent in exe.ancestors().skip(1) {
            let path = parent.join(folder);
            if path.is_dir() {
                return path;
            }
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(folder)
}

pub fn resolve_scene(root: &Path, arg: &str) -> PathBuf {
    let path = Path::new(arg);
    if path.is_absolute()
        || path.components().count() > 1
        || path.is_file()
        || path.join("scene.json").is_file()
    {
        return path.to_owned();
    }
    let named = root.join(path);
    if named.exists() {
        named
    } else {
        root.join(arg.to_ascii_lowercase())
    }
}

#[derive(Clone, Default)]
pub struct StudioRun {
    pub size: [u32; 2],
    pub npcs: usize,
    pub render: engine_render_core::RenderOptions,
    pub trace: engine_runtime::Trace,
    pub validation: engine_runtime::ResourceValidation,
}
pub fn config(assets: &Path, run: &StudioRun) -> EngineConfig {
    let [width, height] = run.size;
    EngineConfig {
        render: run.render,
        trace: run.trace.clone(),
        validation: run.validation.clone(),
        width,
        height,
        dag_cache_dir: Some(assets.join("baked_dag")),
        ..Default::default()
    }
}
pub fn load_offscreen(
    scene: &StudioScene,
    assets: &Path,
    run: &StudioRun,
) -> Result<(EngineRuntime, SceneClock)> {
    scene.load(config(assets, run), assets, run.npcs, |cfg| {
        EngineRuntime::new(cfg, None)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_packages_load_by_name_directory_and_manifest_without_a_gpu() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenes");
        let registry = catalog()?;
        let discovered = registry.discover(&root)?;
        for name in ["highpass", "greenreach", "traversal"] {
            let directory = root.join(name);
            assert!(discovered.iter().any(|p| p.directory() == directory));
            let package = registry.open(resolve_scene(&root, name))?;
            let direct = registry.open(directory.join("scene.json"))?;
            assert_eq!(direct.label(), package.label());
            for i in 0..=100 {
                let (eye, target) = package.sample_camera(i as f32 / 100.0);
                assert!(eye.is_finite() && target.is_finite() && eye.distance(target) > 0.001);
            }
        }
        assert!(
            registry
                .open(resolve_scene(&root, "missing-scene"))
                .is_err()
        );
        Ok(())
    }
}
