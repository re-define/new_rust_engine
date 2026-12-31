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
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::{
    env, fmt,
    io::{self, Write},
    process::ExitCode,
};

// A GUI process can outlive both pipes inherited from the launcher. Only the
// console copy is optional. Errors still reach the caller via the exit status
// (or the launch dialog), and requested report files use fallible I/O.
fn diagnostic(message: fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

fn status(message: fmt::Arguments<'_>) {
    if let Err(error) = writeln!(io::stdout().lock(), "{message}") {
        diagnostic(format_args!("stdout unavailable ({error}): {message}"));
    }
}

pub fn run<P: GameProject>() -> ExitCode {
    match start::<P>() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            diagnostic(format_args!("Game startup or run failed: {err:#}"));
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
        status(format_args!(
            "Verified {} with {}",
            project.manifest.id,
            P::LOGIC
        ));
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
                !output_exists(dir)?,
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
    install: Option<&Path>,
) -> Result<engine_assets::ArchiveDirs> {
    let writable = if args.no_cache {
        None
    } else {
        let result = desktop::cache_dir(id, args.cache.as_deref())
            .and_then(|dir| prepare_cache(&dir, install));
        match result {
            Ok(dir) => Some(dir),
            Err(error) if args.cache.is_none() && install.is_some() => {
                diagnostic(format_args!(
                    "User cache unavailable, using packaged archives and memory only: {error:#}"
                ));
                None
            }
            Err(error) => return Err(error),
        }
    };
    Ok(engine_assets::ArchiveDirs {
        installed: install.map(|dir| dir.join("data").join(package::DAG_DIR)),
        writable,
    })
}

/// Existing subdirectories can have independent permissions or redirect
/// writes into the installation. Keep absent caches lazy as before.
#[cfg(windows)]
fn prepare_cache(dir: &Path, install: Option<&Path>) -> Result<PathBuf> {
    check_output(dir, install)?;
    std::fs::create_dir_all(dir).with_context(|| format!("create cache {}", dir.display()))?;
    let root = dir.canonicalize()?;
    let dags = root.join(package::DAG_DIR);
    let probe = |path: &Path| {
        tempfile::NamedTempFile::new_in(path)
            .and_then(|file| file.close())
            .with_context(|| format!("write cache {}", path.display()))
    };
    probe(&root)?;
    for path in [
        dags.clone(),
        dags.join(engine_world::static_scene::ReductionCache::DIRECTORY),
        root.join(engine_assets::ArchiveDirs::VTEX_DIR),
        root.join(engine_assets::ArchiveDirs::PIPELINE_CACHE_DIR),
    ] {
        if output_exists(&path)? {
            check_output(&path, install)?;
            probe(&path)?;
        }
    }
    Ok(dags)
}

#[cfg(windows)]
fn output_exists(path: &Path) -> Result<bool> {
    // A dangling link is an existing entry and must fail resolution. Only a
    // missing component can be treated as a future output directory.
    match path.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("inspect {}", path.display())),
        Ok(_) => Ok(true),
    }
}

#[cfg(windows)]
fn check_output(dir: &Path, install: Option<&Path>) -> Result<()> {
    let Some(game) = install else { return Ok(()) };
    let path = std::path::absolute(dir)?;
    for ancestor in path.ancestors() {
        if !output_exists(ancestor)? {
            continue;
        }
        let resolved = ancestor
            .canonicalize()
            .with_context(|| format!("resolve output {}", ancestor.display()))?;
        anyhow::ensure!(
            !resolved.starts_with(game),
            "write outside the installed game: {}",
            dir.display()
        );
        return Ok(());
    }
    anyhow::bail!("missing output volume for {}", dir.display())
}
