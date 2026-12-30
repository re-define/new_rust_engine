//! Static game executable entry point. Standalone runs resolve data relative
//! to the executable and never search the caller's working directory.
mod cli;
#[cfg(windows)]
mod desktop;
mod package;
mod project;
#[cfg(windows)]
mod report;
#[cfg(windows)]
mod session;

use anyhow::{Context, Result};
use engine_sim::game::GameProject;
pub use project::{ExportSettings, GameManifest, Profile, RuntimeSettings};
use std::{env, process::ExitCode};

pub fn run<P: GameProject>() -> ExitCode {
    match start::<P>() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Game startup or run failed: {err:#}");
            #[cfg(windows)]
            if env::args_os().len() == 1 {
                desktop::error_dialog(&format!("{err:#}"));
            }
            ExitCode::FAILURE
        }
    }
}

fn start<P: GameProject>() -> Result<()> {
    let args = cli::Args::read(env::args_os().skip(1))?;
    let exe = env::current_exe().context("resolve executable location")?;
    let (project, index) = if let Some(file) = &args.project {
        (
            project::Project::open::<P>(file, args.assets.clone())?,
            None,
        )
    } else {
        let (project, index) = package::installed::<P>(&exe)?;
        (project, Some(index))
    };
    if let Some(out) = &args.export {
        return package::export::<P>(project, &exe, out);
    }
    if args.verify {
        package::verify(&project)?;
        println!("Verified {} with {}", project.manifest.id, P::LOGIC);
        return Ok(());
    }
    #[cfg(windows)]
    {
        let root = exe.parent().context("missing player directory")?;
        let install = index.as_ref().map(|_| root.canonicalize()).transpose()?;
        let cache = desktop::cache_dir(&project.manifest.id, args.cache.as_deref())?;
        if let Some(dir) = &args.report {
            anyhow::ensure!(
                !dir.try_exists()?,
                "choose a new report directory {}",
                dir.display()
            );
            check_output(dir, install.as_deref())?;
        }
        check_output(&cache, install.as_deref())?;
        std::fs::create_dir_all(&cache)
            .with_context(|| format!("create cache {}", cache.display()))?;
        let cache = cache.canonicalize()?;
        if let Some(index) = index {
            index.seed_cache(root, &cache)?;
        }
        session::run::<P>(project, args, cache)
    }
    #[cfg(not(windows))]
    anyhow::bail!("the interactive player currently requires Windows")
}

#[cfg(windows)]
fn check_output(dir: &std::path::Path, install: Option<&std::path::Path>) -> Result<()> {
    let Some(game) = install else { return Ok(()) };
    let path = std::path::absolute(dir)?;
    for ancestor in path.ancestors() {
        if ancestor.try_exists()? {
            anyhow::ensure!(
                !ancestor.canonicalize()?.starts_with(game),
                "write outside the installed game: {}",
                dir.display()
            );
            return Ok(());
        }
    }
    anyhow::bail!("missing output volume for {}", dir.display())
}
