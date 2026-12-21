//! Studio composes the scene registry and dispatches one requested operation.
mod bake;
mod benchmark;
mod camera;
mod capture;
mod cli;
mod gpu_report;
mod graphs;
mod interactive;
mod memory_report;
mod packages;
mod stream_report;
mod video;

use anyhow::{Context, Result};
use cli::{Mode, Options};
use packages::{catalog, resolve_root};
use std::path::Path;

pub(crate) fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub(crate) fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

pub(crate) fn p95_index(len: usize) -> usize {
    (len * 95).div_ceil(100).saturating_sub(1)
}

fn main() -> Result<()> {
    let args = Options::parse(std::env::args().skip(1))?;
    if matches!(args.mode, Mode::Help) {
        println!("{}", cli::HELP);
        return Ok(());
    }
    let registry = catalog()?;
    let root = resolve_root("scenes");
    let assets = args.assets.unwrap_or_else(|| resolve_root("assets"));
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
    let mut scene = registry.open(packages::resolve_scene(
        &root,
        args.scene.as_deref().unwrap_or("afterlight"),
    ))?;
    if let Some(path) = &args.camera {
        let data =
            std::fs::read(path).with_context(|| format!("reading camera {}", path.display()))?;
        let camera = serde_json::from_slice(&data)
            .with_context(|| format!("parsing camera {}", path.display()))?;
        scene
            .set_camera(camera)
            .with_context(|| format!("invalid camera {}", path.display()))?;
    }
    let npcs = args.npcs.unwrap_or_else(|| scene.default_npcs());
    let first = if matches!(args.mode, Mode::Benchmark(_)) {
        benchmark::WARMUP_FRAMES + 1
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
        overrides: args.overrides,
        rdg: args.rdg,
        ui: args.ui,
    };
    let result = match args.mode {
        Mode::Bake => bake::run_bake_dags(&assets, vec![scene]),
        Mode::CookCells(path) => {
            let (engine, _) = packages::load_offscreen(&scene, &assets, &run)?;
            let count = scene.cook_cells(&engine, &path, npcs)?;
            let rows = engine
                .world
                .resource::<engine_render_core::static_scene::StaticScene>()
                .map_or(0, |s| s.original_rows());
            println!(
                "Cooked {count} world cells and {rows} render-only instances in {}",
                path.display()
            );
            Ok(())
        }
        Mode::Benchmark(frames) => benchmark::run_benchmark(
            scene,
            &assets,
            run,
            frames,
            args.benchmark,
            args.stream_report.as_deref(),
        ),
        Mode::Graphs(dir) => graphs::run(scene, &assets, &dir, run, args.graph_frame.unwrap_or(12)),
        Mode::Shots(dir) => capture::shots(scene, &assets, &dir, run, args.positions),
        Mode::Audit(dir) => capture::run_flicker_audit(scene, &assets, &dir, run),
        Mode::Record(out) => capture::run_video_capture(
            scene,
            &assets,
            &out,
            args.keyframes.as_deref(),
            args.stream_report.as_deref(),
            run,
            args.timing,
        ),
        Mode::Interactive => interactive::run_interactive_studio(scene, assets, run),
        Mode::Help | Mode::List => unreachable!(),
    };
    if let Some(path) = args.trace {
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
        if let Some(path) = args.resource_report {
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
