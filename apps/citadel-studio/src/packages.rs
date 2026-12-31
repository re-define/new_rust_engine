//! Studio composition root. Only this file links the built-in builders.
use anyhow::Result;
use engine_runtime::assets::ArchiveDirs;
use engine_runtime::scene::SceneClock;
use engine_runtime::{
    EngineConfig, EngineRuntime,
    scene::{ScenePackage, SceneRegistry},
};
use std::path::{Path, PathBuf};

pub type StudioScene = ScenePackage<SceneClock>;

// Reference shots are deliberately independent of each package's live tour.
// The quality gate rejects edits to the route until the baseline is reviewed.
use engine_harness::capture::QualityProfile;
pub const QUALITY_PROFILES: &[QualityProfile] = &[
    QualityProfile {
        builder: "afterlight",
        shots: &[
            ("market", 0., false),
            ("bar", 0.145, false),
            ("rooftops", 0.435, true),
            ("koi", 0.767, false),
            ("garden", 0.89, false),
        ],
        mean: [48., 72.],
        contrast: [45., 70.],
    },
    QualityProfile {
        builder: "meadow",
        shots: &[
            ("summer_hero", 0.06, false),
            ("autumn_hero", 0.45, false),
            ("winter_hero", 0.76, false),
        ],
        mean: [148., 172.],
        contrast: [55., 78.],
    },
];

pub fn catalog() -> Result<SceneRegistry<SceneClock>> {
    let mut registry = SceneRegistry::default();
    engine_runtime::scene::register_project_builder(&mut registry)?;
    scene_afterlight::register(&mut registry)?;
    scene_meadow::register(&mut registry)?;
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
    if arg.eq_ignore_ascii_case("combat") || arg.eq_ignore_ascii_case("afterlight-combat") {
        return root.join("afterlight").join("combat.json");
    }
    let path = Path::new(arg);
    if path.is_absolute()
        || path.components().count() > 1
        || path.is_file()
        || path.join(engine_runtime::scene::SCENE_MANIFEST).is_file()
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

#[derive(Clone, Copy, Default)]
pub struct EffectOverrides {
    pub clouds: Option<engine_render_api::CloudMode>,
    pub particles: Option<engine_render_api::ParticleMode>,
    pub pcg: Option<engine_render_api::PcgMode>,
}

/// Lightweight UI launch options decoupled from `engine-ui` so headless builds
/// (`--no-default-features`) can parse CLI flags without compiling `gpui`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UiLaunchConfig {
    pub auto_close_after_frames: Option<u64>,
    pub initial_tab: Option<&'static str>,
}

#[derive(Clone, Default)]
pub struct StudioRun {
    pub size: [u32; 2],
    pub npcs: usize,
    pub hour: Option<f32>,
    pub render: engine_render_api::RenderOptions,
    pub debug_view: engine_runtime::telemetry::DebugViewId,
    pub hud: bool,
    pub overrides: EffectOverrides,
    pub rdg: engine_render_api::RdgDebugConfig,
    #[cfg(feature = "ui")]
    pub ui: UiLaunchConfig,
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
        dag_dirs: ArchiveDirs::cache(assets.join(ArchiveDirs::DEV_DAG_DIR)),
        ..Default::default()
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

impl StudioRun {
    pub fn set_clock(&self, engine: &mut EngineRuntime) {
        if let Some(hour) = self.hour {
            engine.studio.hour_override = Some(hour.rem_euclid(24.));
            engine.studio.day_cycle_enabled = false;
        }
        engine.render_config.debug_view = self.debug_view;
        engine.studio.hud.visible = self.hud;
        engine.studio.environment_controls.debug_view = self.debug_view;
        // Apply explicit CLI effect overrides on top of scene-authored defaults.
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
        engine.studio.environment_controls.cloud_coverage =
            if engine.render_config.stylized.shadow_tint_sky[3] > 0.5 {
                engine.render_config.stylized.sky_zenith_cloud[3].clamp(0.0, 1.0)
            } else {
                match engine.render_config.options.clouds {
                    engine_render_api::CloudMode::Clear => 0.0,
                    engine_render_api::CloudMode::Scene => {
                        engine.render_config.atmosphere.cloud_layer[2].clamp(0.0, 1.0)
                    }
                    engine_render_api::CloudMode::Overcast => 1.0,
                }
            };
        engine.studio.environment_controls.exposure_ev = match engine.render_config.options.exposure
        {
            engine_render_api::CameraExposure::Auto
            | engine_render_api::CameraExposure::Physical { .. } => 0.0,
            engine_render_api::CameraExposure::Fixed { gain_ev } => gain_ev,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_packages_load_by_name_directory_and_manifest_without_a_gpu() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenes");
        let registry = catalog()?;
        let discovered = registry.discover(&root)?;
        let mut files = Vec::new();
        let mut expected_variants = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(&root)? {
            let folder = entry?.path();
            if !folder.is_dir() {
                continue;
            }
            // Discovery tolerates unrelated JSON. A checked-in scene with a broken
            // builder or schema must not disappear from Studio unnoticed.
            for file in std::fs::read_dir(&folder)? {
                let path = file?.path();
                if !path.is_file()
                    || !path
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("json"))
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path)?;
                let object: serde_json::Value =
                    serde_json::from_str(text.trim_start_matches('\u{feff}'))
                        .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
                if object.get("builder").is_some() {
                    registry.open(&path)?;
                    expected_variants.insert(path);
                }
            }
            let manifest = folder.join("scene.json");
            if manifest.is_file() {
                files.push(manifest);
            }
        }
        files.sort();
        assert_eq!(
            discovered
                .iter()
                .map(StudioScene::manifest_path)
                .collect::<Vec<_>>(),
            files,
            "missing, repeated or unordered scene"
        );
        // Each reviewed route and the generic project must keep working by directory.
        let mut reviewed = std::collections::BTreeSet::new();
        for profile in QUALITY_PROFILES {
            let name = profile.builder;
            assert!(reviewed.insert(name), "duplicate quality profile {name}");
            assert_eq!(registry.open(root.join(name))?.builder_name(), name);
        }
        for required in ["afterlight", "meadow"] {
            assert!(
                reviewed.contains(required),
                "missing quality profile {required}"
            );
        }
        assert_eq!(
            registry.open(root.join("showcase"))?.builder_name(),
            "project"
        );
        let variants = registry.discover_with_variants(&root);
        assert_eq!(variants.len(), expected_variants.len());
        for scene in &variants {
            assert!(
                expected_variants.remove(scene.manifest_path()),
                "duplicate or unexpected manifest {}",
                scene.manifest_path().display()
            );
        }
        for alias in ["combat", "afterlight-combat"] {
            let combat = registry.open(resolve_scene(&root, alias))?;
            assert_eq!(combat.builder_name(), "afterlight-combat");
            assert!(
                variants
                    .iter()
                    .any(|p| p.manifest_path() == combat.manifest_path()),
                "{alias}"
            );
        }
        for direct in discovered {
            let name = direct.directory().file_name().unwrap().to_str().unwrap();
            let package = registry.open(resolve_scene(&root, name))?;
            assert_eq!(direct.manifest_path(), package.manifest_path(), "{name}");
            assert_eq!(direct.label(), package.label(), "{name}");
            for i in 0..=100 {
                let (eye, target) = package.sample_camera(i as f32 / 100.0);
                assert!(
                    eye.is_finite() && target.is_finite() && eye.distance(target) > 0.001,
                    "{name} at {i}%"
                );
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
