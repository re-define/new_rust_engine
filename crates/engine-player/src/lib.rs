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
    let project = if let Some(file) = &args.project {
        project::Project::open::<P>(file, args.assets.clone())?
    } else {
        package::installed::<P>(&exe)?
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
        let install = args
            .project
            .is_none()
            .then(|| root.canonicalize())
            .transpose()?;
        if let Some(dir) = &args.report {
            anyhow::ensure!(
                !dir.try_exists()?,
                "choose a new report directory {}",
                dir.display()
            );
            check_output(dir, install.as_deref())?;
        }
        let dirs = archive_dirs(&project.manifest.id, &args, install.as_deref())?;
        session::run::<P>(project, args, dirs)
    }
    #[cfg(not(windows))]
    anyhow::bail!("the interactive player currently requires Windows")
}

/// Installed payloads are always opened in place. A missing default cache
/// costs persistence only. Explicit paths must succeed or report their error.
#[cfg(windows)]
fn archive_dirs(
    id: &str,
    args: &cli::Args,
    install: Option<&std::path::Path>,
) -> Result<engine_assets::ArchiveDirs> {
    let writable = if args.no_cache {
        None
    } else {
        let result = desktop::cache_dir(id, args.cache.as_deref()).and_then(|dir| {
            check_output(&dir, install)?;
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("create cache {}", dir.display()))?;
            // Existing directories may be readable but not writable. Check
            // once before starting any workers or assembling Vulkan pipelines.
            tempfile::NamedTempFile::new_in(&dir)
                .and_then(|probe| probe.close())
                .with_context(|| format!("write cache {}", dir.display()))?;
            Ok(dir.canonicalize()?.join("baked_dags"))
        });
        match result {
            Ok(dir) => Some(dir),
            Err(error) if args.cache.is_none() && install.is_some() => {
                eprintln!(
                    "User cache unavailable, using packaged archives and memory only: {error:#}"
                );
                None
            }
            Err(error) => return Err(error),
        }
    };
    Ok(engine_assets::ArchiveDirs {
        installed: install.map(|dir| dir.join("data/baked_dags")),
        writable,
    })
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
