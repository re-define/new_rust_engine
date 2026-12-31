//! Check CLI destinations before launch. Once the scene supplies its capture
//! itinerary, check those generated names before creating any output files.

use super::{Mode, Options};
use crate::packages;
use anyhow::{Context, Result, bail, ensure};
use engine_harness::{capture, graphs};
use engine_runtime::{
    assets::gltf_dependencies,
    scene::{AuditShot, SceneAssetKind, resolve_asset_path},
};
use same_file::Handle;
use std::{
    collections::{HashMap, HashSet},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

struct FilePath {
    path: PathBuf,
    handle: Option<Handle>,
}

impl FilePath {
    fn resolve(path: &Path) -> Result<Self> {
        Self::identify(path).with_context(|| format!("check Studio path {}", path.display()))
    }

    fn identify(path: &Path) -> Result<Self> {
        let absolute = std::path::absolute(path)?;
        for ancestor in absolute.ancestors() {
            // Only a missing component can be created later. In particular a
            // dangling link must fail canonicalization, not become a new path.
            match ancestor.symlink_metadata() {
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
                Ok(_) => {}
            }
            let mut resolved = ancestor.canonicalize()?;
            if ancestor != absolute {
                ensure!(resolved.metadata()?.is_dir(), "parent is not a directory");
            }
            for component in absolute.strip_prefix(ancestor)?.components() {
                match component {
                    Component::Normal(name) => resolved.push(name),
                    Component::ParentDir => {
                        resolved.pop();
                    }
                    Component::CurDir => {}
                    _ => bail!("unexpected root in relative suffix"),
                }
            }
            let handle = resolved
                .try_exists()?
                .then(|| Handle::from_path(&resolved))
                .transpose()?;
            let path = if cfg!(windows) {
                PathBuf::from(resolved.as_os_str().to_ascii_lowercase())
            } else {
                resolved
            };
            return Ok(Self { path, handle });
        }
        bail!("no existing ancestor for {}", absolute.display())
    }

    fn require_kind(&self, directory: bool) -> Result<()> {
        if let Some(existing) = &self.handle {
            let metadata = existing
                .as_file()
                .metadata()
                .with_context(|| format!("query Studio path {}", self.path.display()))?;
            if directory {
                ensure!(
                    metadata.is_dir(),
                    "expected an output directory at {}",
                    self.path.display()
                );
            } else {
                ensure!(
                    metadata.is_file(),
                    "expected an output file at {}",
                    self.path.display()
                );
            }
        }
        Ok(())
    }
}

impl Options {
    pub(crate) fn unverified_reports(&self, mut error: anyhow::Error) -> anyhow::Error {
        for (flag, path) in [
            ("--trace", &self.trace),
            ("--resource-report", &self.resource_report),
        ] {
            if let Some(path) = path {
                error = error.context(format!(
                    "skipped {flag} {} because capture paths could not be verified",
                    path.display()
                ));
            }
        }
        error
    }

    pub(crate) fn needs_capture_tour(&self) -> bool {
        matches!(self.mode, Mode::Audit(_) | Mode::QualityGate(_))
            || (matches!(self.mode, Mode::Shots(_)) && self.positions.is_empty())
    }

    pub(crate) fn validate_distinct_outputs(&self, shots: Option<&[AuditShot]>) -> Result<()> {
        self.existing_outputs(shots).map(drop)
    }

    pub(crate) fn validate_scene_outputs(
        &self,
        scene: &packages::StudioScene,
        assets: &Path,
        shots: Option<&[AuditShot]>,
    ) -> Result<()> {
        let outputs = self.existing_outputs(shots)?;
        if outputs.is_empty() {
            return Ok(());
        }
        check_scene_inputs(scene, assets, &outputs)
    }

    fn existing_outputs(&self, shots: Option<&[AuditShot]>) -> Result<HashMap<Handle, PathBuf>> {
        let mut paths: Vec<_> = [
            self.benchmark.profile.as_ref(),
            self.benchmark.memory_report.as_ref(),
            self.stream_report.as_ref(),
            self.trace.as_ref(),
            self.resource_report.as_ref(),
        ]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
        let directory = match &self.mode {
            Mode::Graphs(dir) => {
                paths.extend(graphs::output_paths(dir));
                Some(dir)
            }
            Mode::Shots(dir) => {
                let count = if self.positions.is_empty() {
                    ensure!(
                        shots.is_none_or(|route| !route.is_empty()),
                        "scene has no default stills, supply --at with --shots"
                    );
                    shots.map_or(0, <[AuditShot]>::len)
                } else {
                    self.positions.len()
                };
                paths.extend(capture::shot_paths(dir, count));
                Some(dir)
            }
            Mode::Audit(dir) | Mode::QualityGate(dir) => {
                if let Some(shots) = shots {
                    let quality = matches!(self.mode, Mode::QualityGate(_));
                    paths.extend(capture::audit_paths(dir, shots, quality)?);
                }
                Some(dir)
            }
            Mode::Record(video) => {
                paths.push(video.clone());
                if let Some(dir) = &self.keyframes {
                    paths.extend(capture::keyframe_paths(dir, &self.timing));
                }
                self.keyframes.as_ref()
            }
            _ => None,
        };
        let directory = directory.map(|dir| FilePath::resolve(dir)).transpose()?;
        if let Some(dir) = &directory {
            dir.require_kind(true)?;
        }
        if paths.is_empty() {
            return Ok(HashMap::new());
        }

        let root = packages::resolve_root("scenes");
        let (_, scene) = self.scene_location(&root);
        let manifest = if scene.is_dir() {
            scene.join(engine_runtime::scene::SCENE_MANIFEST)
        } else {
            scene
        };
        let mut inputs = vec![FilePath::resolve(&manifest)?];
        if let Some(camera) = &self.camera {
            inputs.push(FilePath::resolve(camera)?);
        }
        let mut outputs = Vec::with_capacity(paths.len() + inputs.len());
        let mut files = HashMap::new();
        for path in paths {
            let output = FilePath::resolve(&path)?;
            output.require_kind(false)?;
            if let Some(handle) = output.handle
                && let Some(other) = files.insert(handle, output.path.clone())
            {
                bail!(
                    "output {} conflicts with {}",
                    path.display(),
                    other.display()
                );
            }
            if let Some(dir) = &directory {
                ensure!(
                    !dir.path.starts_with(&output.path),
                    "output file {} conflicts with output directory {}",
                    path.display(),
                    dir.path.display()
                );
            }
            outputs.push(output.path);
        }
        for input in inputs {
            if let Some(handle) = input.handle
                && let Some(other) = files.get(&handle)
            {
                bail!(
                    "output {} conflicts with input {}",
                    other.display(),
                    input.path.display()
                );
            }
            outputs.push(input.path);
        }
        // Path ordering compares components, so any file also required as a
        // parent directory sits next to a descendant. Avoid pairwise scans
        // for long lists of explicitly requested stills.
        outputs.sort_unstable();
        for pair in outputs.windows(2) {
            ensure!(
                !pair[1].starts_with(&pair[0]),
                "conflicting Studio paths {} and {}",
                pair[0].display(),
                pair[1].display()
            );
        }
        Ok(files)
    }
}

/// Only existing outputs can alias a source file. Keep their handles live,
/// but open at most one candidate input at a time, after comparing lengths.
fn check_scene_inputs(
    scene: &packages::StudioScene,
    assets: &Path,
    outputs: &HashMap<Handle, PathBuf>,
) -> Result<()> {
    let mut lengths = HashSet::new();
    let mut linked = false;
    for (file, path) in outputs {
        let metadata = file
            .as_file()
            .metadata()
            .with_context(|| format!("inspect output {}", path.display()))?;
        lengths.insert(metadata.len());
        #[cfg(windows)]
        {
            linked |= winapi_util::file::information(file.as_file())
                .with_context(|| format!("count links for {}", path.display()))?
                .number_of_links()
                > 1;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            linked |= metadata.nlink() > 1;
        }
    }
    let check = |path: &Path| -> Result<bool> {
        let metadata = match path.metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
            result => result.with_context(|| format!("inspect scene input {}", path.display()))?,
        };
        if lengths.contains(&metadata.len()) {
            let handle = Handle::from_path(path)
                .with_context(|| format!("compare scene input {}", path.display()))?;
            if let Some(output) = outputs.get(&handle) {
                bail!(
                    "output {} conflicts with scene input {}",
                    output.display(),
                    path.display()
                );
            }
        }
        Ok(metadata.is_file())
    };
    for file in scene.package_files() {
        check(&scene.directory().join(file))?;
    }
    for entry in scene.declared_assets() {
        let path = resolve_asset_path(scene.directory(), scene.asset_roots(), assets, &entry.path);
        if !check(&path)? || entry.kind.resolve(&path) != SceneAssetKind::Model {
            continue;
        }
        let dir = path.parent().context("model has no parent directory")?;
        // External model URIs are relative to the model directory. A hard
        // link can put a second name for the same file outside that tree.
        if !linked {
            let parent = FilePath::resolve(dir)?;
            if !outputs.values().any(|path| path.starts_with(&parent.path)) {
                continue;
            }
        }
        let dependencies = std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| gltf_dependencies(&bytes))
            .with_context(|| format!("inspect model dependencies {}", path.display()))?;
        for dep in dependencies {
            check(&dir.join(dep))?;
        }
    }
    Ok(())
}
