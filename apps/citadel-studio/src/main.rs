//! Studio composes the scene registry and dispatches one requested operation.
mod bake;
mod benchmark;
mod camera;
mod capture;
mod cli;
mod gpu_report;
mod graphs;
mod interactive;
mod packages;
mod video;

use anyhow::Result;
use cli::{Mode, Options};
use packages::{catalog, resolve_root};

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
    let scene = registry.open(packages::resolve_scene(
        &root,
        args.scene.as_deref().unwrap_or("highpass"),
    ))?;
    let npcs = args.npcs.unwrap_or_else(|| scene.default_npcs());
    let run = packages::StudioRun {
        size: args.size,
        npcs,
        render: args.render,
    };
    match args.mode {
        Mode::Bake => bake::run_bake_dags(&assets, vec![scene]),
        Mode::CookCells(path) => {
            let (engine, _) = packages::load_offscreen(&scene, &assets, run)?;
            let count = scene.cook_cells(&engine.world, &path, npcs)?;
            println!("Cooked {count} world cells in {}", path.display());
            Ok(())
        }
        Mode::Benchmark(frames) => benchmark::run_benchmark(
            scene,
            &assets,
            run,
            frames,
            args.shadow_limit,
            args.geometry,
            args.profile.as_deref().map(|p| (p, args.profile_mode)),
        ),
        Mode::Graphs(dir) => graphs::run(scene, &assets, &dir, run, args.graph_frame.unwrap_or(12)),
        Mode::Audit(dir) => capture::run_flicker_audit(scene, &assets, &dir, run),
        Mode::Record(out) => capture::run_video_capture(
            scene,
            &assets,
            &out,
            args.keyframes.as_deref(),
            run,
            args.timing,
        ),
        Mode::Interactive => interactive::run_interactive_studio(scene, assets, run),
        Mode::Help | Mode::List => unreachable!(),
    }
}
