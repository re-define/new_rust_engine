//! Studio composition root. Only this file links the built-in builders.
use anyhow::Result;
use engine_runtime::{
    EngineConfig, EngineRuntime,
    scene::{ScenePackage, SceneRegistry},
};
use scene_shared::SceneLightRig;
use std::path::{Path, PathBuf};

pub type StudioScene = ScenePackage<SceneLightRig>;

pub fn catalog() -> Result<SceneRegistry<SceneLightRig>> {
    let mut registry = SceneRegistry::default();
    scene_kovir::register(&mut registry)?;
    scene_mover_lab::register(&mut registry)?;
    scene_skybridge::register(&mut registry)?;
    scene_citadel::register(&mut registry)?;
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

#[derive(Clone, Copy)]
pub struct StudioRun {
    pub size: [u32; 2],
    pub npcs: usize,
    pub render: engine_render_core::modules::RenderOptions,
}
pub fn config(
    assets: &Path,
    StudioRun {
        size: [width, height],
        render,
        ..
    }: StudioRun,
) -> EngineConfig {
    EngineConfig {
        render,
        width,
        height,
        dag_cache_dir: Some(assets.join("baked_dag")),
        ..Default::default()
    }
}

pub fn load_offscreen(
    scene: &StudioScene,
    assets: &Path,
    run: StudioRun,
) -> Result<(EngineRuntime, SceneLightRig)> {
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
        for name in ["kovir", "skybridge", "citadel", "mover-lab", "mover-crowd"] {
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
