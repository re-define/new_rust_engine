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
use engine_runtime::scene::{SceneClock, SceneRegistry};
use packages::{StudioScene, catalog, resolve_root};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn open_scene(
    registry: &SceneRegistry<SceneClock>,
    root: &Path,
    scene_name: Option<&str>,
    quality_gate: bool,
    camera_path: Option<&Path>,
) -> Result<StudioScene> {
    let name = scene_name.unwrap_or("afterlight");
    let mut scene = registry.open(if quality_gate {
        root.join(name)
    } else {
        packages::resolve_scene(root, name)
    })?;
    if quality_gate {
        anyhow::ensure!(
            scene.builder_name() == name,
            "quality tour {name} uses the wrong scene builder"
        );
    }
    if let Some(path) = camera_path {
        let data =
            std::fs::read(path).with_context(|| format!("reading camera {}", path.display()))?;
        let camera = serde_json::from_slice(&data)
            .with_context(|| format!("parsing camera {}", path.display()))?;
        scene
            .set_camera(camera)
            .with_context(|| format!("invalid camera {}", path.display()))?;
    }
    Ok(scene)
}

fn finish_diagnostics(
    trace_path: Option<PathBuf>,
    trace: &engine_runtime::Trace,
    resource_report: Option<PathBuf>,
    validation: &engine_runtime::ResourceValidation,
    result: Result<()>,
) -> Result<()> {
    if let Some(path) = trace_path {
        ensure_parent_dir(&path)?;
        let stats = trace.export(std::io::BufWriter::new(std::fs::File::create(&path)?))?;
        println!(
            "Trace {} | {} events, {} GPU passes, {} dropped",
            path.display(),
            stats.events,
            stats.gpu_passes,
            stats.dropped
        );
    }
    if validation.enabled() {
        if let Some(path) = resource_report {
            ensure_parent_dir(&path)?;
            validation.report(std::io::BufWriter::new(std::fs::File::create(&path)?))?;
        }
        println!("Resource validation {:?}", validation.stats());
        if result.is_ok() {
            validation.finish()?;
        }
    }
    result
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
            let (ctx, _) = scene.build_cpu(&assets, run.npcs, Some(assets.join("baked_dag")))?;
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
        Mode::Shots(dir) => {
            let (mut engine, mut clock) = packages::load_offscreen(&scene, &assets, &run)?;
            engine_harness::capture::run_shots(
                &mut engine,
                &mut clock,
                &scene,
                run.size,
                &dir,
                args.positions,
            )
        }
        Mode::Audit(ref dir) | Mode::QualityGate(ref dir) => {
            let (mut engine, mut clock) = packages::load_offscreen(&scene, &assets, &run)?;
            if matches!(args.mode, Mode::QualityGate(_)) {
                engine_harness::capture::run_quality_gate(
                    &mut engine,
                    &mut clock,
                    &scene,
                    run.size,
                    dir,
                    packages::QUALITY_PROFILES,
                )
            } else {
                engine_harness::capture::run_flicker_audit(
                    &mut engine,
                    &mut clock,
                    &scene,
                    run.size,
                    dir,
                )
            }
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
        Mode::Help | Mode::List => unreachable!(),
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
    let scene = open_scene(
        &registry,
        &root,
        args.scene.as_deref(),
        matches!(args.mode, Mode::QualityGate(_)),
        args.camera.as_deref(),
    )?;
    let npcs = args.npcs.unwrap_or_else(|| scene.default_npcs());
    let first = if matches!(args.mode, Mode::Benchmark(_)) {
        engine_harness::benchmark::WARMUP_FRAMES + 1
    } else {
        1
    };
    let trace_path = args.trace.take();
    let resource_report = args.resource_report.take();
    let trace = trace_path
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
