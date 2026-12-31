//! Studio composes the scene registry and dispatches one requested operation.
mod bake;
mod cli;
#[cfg(feature = "ui")]
mod interactive;
mod packages;
#[cfg(feature = "ui")]
mod preview_worker;
#[cfg(feature = "ui")]
mod studio_session;

use anyhow::{Context, Result};
use cli::{Mode, Options};
use engine_harness::ensure_parent_dir;
use engine_runtime::assets::ArchiveDirs;
use engine_runtime::scene::{SceneClock, SceneRegistry};
use packages::{StudioScene, catalog, resolve_root};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn open_scene(
    registry: &SceneRegistry<SceneClock>,
    root: &Path,
    assets: &Path,
    args: &Options,
) -> Result<StudioScene> {
    let (name, location) = args.scene_location(root);
    let mut scene = registry.open(location)?;
    if matches!(args.mode, Mode::QualityGate(_)) {
        anyhow::ensure!(
            scene.builder_name() == name,
            "quality tour {name} uses the wrong scene builder"
        );
    }
    if let Some(path) = &args.camera {
        let data =
            std::fs::read(path).with_context(|| format!("reading camera {}", path.display()))?;
        let camera = serde_json::from_slice(&data)
            .with_context(|| format!("parsing camera {}", path.display()))?;
        scene
            .set_camera(camera)
            .with_context(|| format!("invalid camera {}", path.display()))?;
    }
    if !args.needs_capture_tour() {
        args.validate_scene_outputs(&scene, assets, None)?;
    }
    Ok(scene)
}

fn write_diagnostic<T>(
    path: &Path,
    emit: impl FnOnce(std::io::BufWriter<std::fs::File>) -> Result<T>,
) -> Result<T> {
    let file = ensure_parent_dir(path)
        .and_then(|()| std::fs::File::create(path))
        .with_context(|| format!("create diagnostic {}", path.display()))?;
    emit(std::io::BufWriter::new(file))
        .with_context(|| format!("write diagnostic {}", path.display()))
}

fn combine_results(primary: Result<()>, additional: Result<()>) -> Result<()> {
    match (primary, additional) {
        (Ok(()), result) | (result, Ok(())) => result,
        (Err(first), Err(next)) => Err(first.context(format!("Additional failure: {next:#}"))),
    }
}

fn finish_diagnostics(
    trace_path: Option<PathBuf>,
    trace: &engine_runtime::Trace,
    resource_report: Option<PathBuf>,
    validation: &engine_runtime::ResourceValidation,
    mut result: Result<()>,
) -> Result<()> {
    if let Some(path) = trace_path {
        let export = write_diagnostic(&path, |writer| trace.export(writer)).map(|stats| {
            println!(
                "Trace {} | {} events, {} GPU passes, {} dropped",
                path.display(),
                stats.events,
                stats.gpu_passes,
                stats.dropped
            );
        });
        result = combine_results(result, export);
    }
    if validation.enabled() {
        if let Some(path) = resource_report {
            let report = write_diagnostic(&path, |writer| validation.report(writer));
            result = combine_results(result, report);
        }
        println!("Resource validation {:?}", validation.stats());
        result = combine_results(result, validation.finish());
    }
    result
}

// Authored stills and audit names only become available with the scene clock.
// Keep diagnostics unopened until those paths have also passed preflight.
fn dispatch_capture(
    mut args: Options,
    scene: &StudioScene,
    assets: &Path,
    run: &packages::StudioRun,
) -> Result<()> {
    let mut verified = !args.needs_capture_tour();
    let result =
        packages::load_offscreen(scene, assets, run).and_then(|(mut engine, mut clock)| {
            if !verified {
                args.validate_scene_outputs(scene, assets, Some(clock.audit_shots))?;
                verified = true;
            }
            match &args.mode {
                Mode::Shots(dir) => engine_harness::capture::run_shots(
                    &mut engine,
                    &mut clock,
                    scene,
                    run.size,
                    dir,
                    std::mem::take(&mut args.positions),
                ),
                Mode::Audit(dir) => engine_harness::capture::run_flicker_audit(
                    &mut engine,
                    &mut clock,
                    scene,
                    run.size,
                    dir,
                ),
                Mode::QualityGate(dir) => engine_harness::capture::run_quality_gate(
                    &mut engine,
                    &mut clock,
                    scene,
                    run.size,
                    dir,
                    packages::QUALITY_PROFILES,
                ),
                _ => unreachable!("capture mode required"),
            }
        });
    // Always audit after teardown. A tour lookup failure must not create
    // reports that could overwrite an unverified input or generated file.
    let result = if verified {
        result
    } else {
        result.map_err(|error| args.unverified_reports(error))
    };
    finish_diagnostics(
        args.trace.filter(|_| verified),
        &run.trace,
        args.resource_report.filter(|_| verified),
        &run.validation,
        result,
    )
}

fn dispatch_mode(
    args: Options,
    scene: StudioScene,
    #[cfg(feature = "ui")] root: PathBuf,
    assets: PathBuf,
    run: packages::StudioRun,
) -> Result<()> {
    match args.mode {
        Mode::Bake => bake::run_bake_dags(&assets, vec![scene]),
        Mode::CookCells(path) => {
            let (ctx, _) = scene.build_cpu(
                &assets,
                run.npcs,
                Some(assets.join(ArchiveDirs::DEV_DAG_DIR)),
            )?;
            let count = scene.cook_cells(&ctx.world, &ctx.assets, &path, run.npcs)?;
            let rows = ctx
                .world
                .resource::<engine_world::static_scene::StaticScene>()
                .map_or(0, |s| s.original_rows());
            println!(
                "Cooked {count} world cells and {rows} render-only instances in {} (pure CPU, zero Vulkan)",
                path.display()
            );
            Ok(())
        }
        Mode::Benchmark(frames) => {
            let t_boot = Instant::now();
            println!("=== NewRustEngine Live Benchmark ({}) ===", scene.label());
            let (mut engine, mut clock) = packages::load_offscreen(&scene, &assets, &run)?;
            engine_harness::benchmark::run_benchmark(
                &mut engine,
                &mut clock,
                &scene,
                engine_harness::benchmark::BenchmarkRun {
                    size: run.size,
                    trace: &run.trace,
                    boot_s: t_boot.elapsed().as_secs_f32(),
                    frames,
                    options: args.benchmark,
                    stream_report_path: args.stream_report.as_deref(),
                },
            )
        }
        Mode::Graphs(dir) => {
            let (mut engine, mut clock) = packages::load_offscreen(&scene, &assets, &run)?;
            engine_harness::graphs::capture_system_graphs(
                &mut engine,
                &mut clock,
                &scene,
                run.size,
                &dir,
                args.graph_frame.unwrap_or(12),
            )
        }
        Mode::Record(out) => {
            let t_boot = Instant::now();
            let (mut engine, mut clock) = packages::load_offscreen(&scene, &assets, &run)?;
            engine_harness::capture::run_video_capture(
                &mut engine,
                &mut clock,
                &scene,
                engine_harness::capture::VideoCaptureRun {
                    size: run.size,
                    npcs: run.npcs,
                    boot_s: t_boot.elapsed().as_secs_f32(),
                    assets_root: &assets,
                    out_mp4: &out,
                    keyframes_dir: args.keyframes.as_deref(),
                    stream_report_path: args.stream_report.as_deref(),
                    timing: args.timing,
                },
            )
        }
        Mode::Interactive => {
            #[cfg(feature = "ui")]
            {
                interactive::run_interactive_studio(scene, root, assets, run)
            }
            #[cfg(not(feature = "ui"))]
            {
                anyhow::bail!(
                    "citadel-studio was built without the `ui` feature; rebuild with `--features ui` or pass a headless mode (--benchmark, --shots, --bake-dags, --cook-cells, ...)"
                )
            }
        }
        Mode::Help | Mode::List | Mode::Shots(_) | Mode::Audit(_) | Mode::QualityGate(_) => {
            unreachable!()
        }
    }
}

fn main() -> Result<()> {
    let mut args = Options::parse(std::env::args().skip(1))?;
    if matches!(args.mode, Mode::Help) {
        println!("{}", cli::HELP);
        return Ok(());
    }
    let registry = catalog()?;
    let root = resolve_root("scenes");
    let assets = args.assets.take().unwrap_or_else(|| resolve_root("assets"));
    if matches!(args.mode, Mode::List) || (matches!(args.mode, Mode::Bake) && args.scene.is_none())
    {
        let scenes = registry.discover(&root)?;
        anyhow::ensure!(
            !scenes.is_empty(),
            "no scene packages in {}",
            root.display()
        );
        if matches!(args.mode, Mode::Bake) {
            return bake::run_bake_dags(&assets, scenes);
        }
        for scene in scenes {
            println!(
                "{}  {}  ({} NPCs)",
                scene.directory().display(),
                scene.label(),
                scene.default_npcs()
            );
        }
        return Ok(());
    }
    let scene = open_scene(&registry, &root, &assets, &args)?;
    let npcs = args.npcs.unwrap_or_else(|| scene.default_npcs());
    let first = if matches!(args.mode, Mode::Benchmark(_)) {
        engine_harness::benchmark::WARMUP_FRAMES + 1
    } else {
        1
    };
    let trace = args
        .trace
        .as_ref()
        .map(|_| engine_runtime::Trace::capture(first, args.trace_stride.unwrap_or(1), 262_144))
        .unwrap_or_default();
    let validation = if args.validation {
        engine_runtime::ResourceValidation::capture()
    } else {
        Default::default()
    };
    let run = packages::StudioRun {
        validation: validation.clone(),
        trace: trace.clone(),
        size: args.size,
        npcs,
        hour: args.hour,
        render: args.render,
        debug_view: args.debug_view,
        hud: args.hud,
        overrides: args.overrides,
        rdg: args.rdg,
        #[cfg(feature = "ui")]
        ui: args.ui,
    };
    if matches!(
        args.mode,
        Mode::Shots(_) | Mode::Audit(_) | Mode::QualityGate(_)
    ) {
        return dispatch_capture(args, &scene, &assets, &run);
    }
    let trace_path = args.trace.take();
    let resource_report = args.resource_report.take();
    let result = dispatch_mode(
        args,
        scene,
        #[cfg(feature = "ui")]
        root,
        assets,
        run,
    );
    finish_diagnostics(trace_path, &trace, resource_report, &validation, result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn studio_diagnostics_keep_runtime_error_and_try_independent_reports() -> Result<()> {
        let temp = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        fs::create_dir_all(&temp)?;
        let root = temp.join(format!("studio-diagnostics-{}", std::process::id()));
        fs::create_dir(&root)?;
        let report = root.join("validation.json");
        // Opening a directory for writing fails without relying on file permissions.
        let error = finish_diagnostics(
            Some(root.clone()),
            &engine_runtime::Trace::default(),
            Some(report.clone()),
            &engine_runtime::ResourceValidation::capture(),
            Err(anyhow::anyhow!("render frame failed")),
        )
        .unwrap_err();
        let detail = format!("{error:#}");
        let validation = fs::read(&report);
        fs::remove_dir_all(&root)?;
        assert!(detail.contains("render frame failed"), "{detail}");
        assert!(detail.contains("studio-diagnostics-"), "{detail}");
        let json: serde_json::Value = serde_json::from_slice(&validation?)?;
        assert_eq!(json["live"], serde_json::json!({}));
        Ok(())
    }
}
