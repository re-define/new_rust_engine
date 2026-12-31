//! Publish a complete, relocatable directory. The staging directory is on
//! the destination volume. Nothing refers back to the source after cooking.
use crate::project::{Project, contained, read_json, relative, unique_entries};
use anyhow::{Context, Result, ensure};
use engine_baker::OfflineBaker;
use engine_sim::{CpuSceneContext, SceneAssetKind, game::GameProject, resolve_asset_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

pub(crate) const DAG_DIR: &str = "baked_dags";
const INDEX: &str = "package.json";
const MANIFEST: &str = "data/game.json";

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Fingerprint {
    bytes: u64,
    sha256: String,
}

fn fingerprint(path: &Path) -> Result<Fingerprint> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut bytes = 0;
    loop {
        let n = file
            .read(&mut buffer)
            .with_context(|| format!("hash {}", path.display()))?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        hash.update(&buffer[..n]);
    }
    Ok(Fingerprint {
        bytes,
        sha256: format!("{:x}", hash.finalize()),
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u32,
    executable: String,
    #[serde(deserialize_with = "unique_entries")]
    files: BTreeMap<String, Fingerprint>,
}

fn package_metadata(path: &Path) -> Result<fs::Metadata> {
    let info = path
        .symlink_metadata()
        .with_context(|| format!("inspect {}", path.display()))?;
    ensure!(
        !info.is_symlink(),
        "package contains a link {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            info.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                == 0,
            "package contains a reparse point {}",
            path.display()
        );
    }
    Ok(info)
}

/// Walk actual names, never paths supplied by the index. Both publication
/// and validation use the same normalization and reject links before descent.
fn scan(
    root: &Path,
    executable: &str,
    mut visit: impl FnMut(&Path, String, u64) -> Result<()>,
) -> Result<()> {
    let data = root.join("data");
    ensure!(
        package_metadata(&data)?.is_dir(),
        "expected directory {}",
        data.display()
    );
    let mut pending = vec![data];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).with_context(|| format!("list {}", dir.display()))? {
            let path = entry?.path();
            let info = package_metadata(&path)?;
            if info.is_dir() {
                pending.push(path);
            } else {
                ensure!(info.is_file(), "unsupported file type {}", path.display());
                visit(&path, relative(path.strip_prefix(root)?)?, info.len())?;
            }
        }
    }
    let exe = root.join(executable);
    let info = package_metadata(&exe)?;
    ensure!(info.is_file(), "expected executable file {}", exe.display());
    visit(&exe, relative(Path::new(executable))?, info.len())
}

impl Index {
    const VERSION: u32 = 1;

    fn build(dir: &Path, executable: &str) -> Result<Self> {
        let mut files = BTreeMap::new();
        scan(dir, executable, |path, key, _| {
            ensure!(
                files.insert(key, fingerprint(path)?).is_none(),
                "duplicate package path"
            );
            Ok(())
        })?;
        Ok(Self {
            version: Self::VERSION,
            executable: executable.into(),
            files,
        })
    }

    fn read(exe: &Path) -> Result<String> {
        let dir = exe.parent().context("executable has no parent")?;
        let index = dir.join(INDEX);
        ensure!(
            package_metadata(&index)?.is_file(),
            "expected a file at {}",
            index.display()
        );
        let mut expected: Self = read_json(&index)?;
        ensure!(
            expected.version == Self::VERSION,
            "unsupported {INDEX} version {}, expected {}",
            expected.version,
            Self::VERSION
        );
        ensure!(
            exe.file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case(&expected.executable)),
            "incompatible executable name for {INDEX}"
        );
        // Consume the private map as files match. No second index, hashing
        // unlisted payloads or reading files whose size already disagrees.
        scan(dir, &expected.executable, |path, key, len| {
            let record = expected
                .files
                .remove(&key)
                .with_context(|| format!("unindexed or duplicate game file {key}"))?;
            ensure!(
                record.bytes == len && fingerprint(path)? == record,
                "missing or modified game file {key}"
            );
            Ok(())
        })?;
        if let Some((key, _)) = expected.files.first_key_value() {
            anyhow::bail!("missing or modified game file {key}");
        }
        Ok(expected.executable)
    }
}

pub(crate) fn installed<P: GameProject>(exe: &Path) -> Result<Project> {
    let executable = Index::read(exe)?;
    let project = Project::open::<P>(&exe.parent().unwrap().join(MANIFEST), None)?;
    ensure!(
        project.manifest.export.executable == executable,
        "project and package executable differ"
    );
    Ok(project)
}

#[derive(Default)]
struct Copies(BTreeMap<PathBuf, CopySource>);

struct CopySource {
    from: PathBuf,
    to: PathBuf,
    scanned_model: bool,
}

impl Copies {
    fn add(&mut self, base: &Path, name: &Path, target: &Path, kind: SceneAssetKind) -> Result<()> {
        let source = self.record(target.join(name), contained(base, name)?)?;
        // A manifest entry or a buffer URI may already have scheduled this
        // file for copying without discovering its own model dependencies.
        if kind.resolve(name) == SceneAssetKind::Model && !source.scanned_model {
            source.scanned_model = true;
            let parent = name.parent().unwrap();
            let bytes = fs::read(&source.from)
                .with_context(|| format!("read model {}", source.from.display()))?;
            let deps = engine_assets::gltf_dependencies(&bytes)
                .with_context(|| format!("read dependencies of {}", source.from.display()))?;
            // The importer resolves URIs beside the referenced name, even
            // when a source file is an alias of another file in the project.
            let model_dir = base.join(parent);
            if !deps.is_empty() && !parent.as_os_str().is_empty() {
                ensure!(
                    model_dir.canonicalize()?.starts_with(base.canonicalize()?),
                    "model directory outside root {}",
                    model_dir.display()
                );
            }
            let output = target.join(parent);
            for dep in deps {
                let file = contained(&model_dir, &dep)?;
                self.record(output.join(dep), file)?;
            }
        }
        Ok(())
    }

    fn record(&mut self, to: PathBuf, from: PathBuf) -> Result<&mut CopySource> {
        let key = if cfg!(windows) {
            PathBuf::from(to.as_os_str().to_ascii_lowercase())
        } else {
            to.clone()
        };
        match self.0.entry(key) {
            Entry::Vacant(entry) => Ok(entry.insert(CopySource {
                from,
                to,
                scanned_model: false,
            })),
            Entry::Occupied(entry) => {
                ensure!(
                    entry.get().from == from,
                    "conflicting sources for {}",
                    to.display()
                );
                Ok(entry.into_mut())
            }
        }
    }

    fn collect(project: &Project, data: &Path) -> Result<Self> {
        let target = &data.join("assets");
        let scene_out = &data.join(project.manifest.entry.parent().unwrap());
        let mut copies = Self::default();
        for file in &project.manifest.assets {
            copies.add(&project.assets, file, target, SceneAssetKind::Auto)?;
        }
        let scene = &project.scene;
        for entry in scene.declared_assets() {
            let name = &entry.path;
            let resolved = resolve_asset_path(
                scene.directory(),
                scene.asset_roots(),
                &project.assets,
                name,
            );
            // A custom development library can itself be under the scene
            // directory. Only declared scene search paths survive the cook.
            if let Ok(file) = resolved.strip_prefix(scene.directory())
                && (file == name
                    || scene
                        .asset_roots()
                        .iter()
                        .any(|root| file == root.join(name)))
            {
                copies.add(scene.directory(), file, scene_out, entry.kind)?;
            } else {
                copies.add(&project.assets, name, target, entry.kind)?;
            }
        }
        Ok(copies)
    }

    fn copy(self) -> Result<()> {
        for CopySource { to, from, .. } in self.0.into_values() {
            fs::create_dir_all(to.parent().unwrap())?;
            let mut output =
                fs::File::create_new(&to).with_context(|| format!("create {}", to.display()))?;
            io::copy(&mut fs::File::open(from)?, &mut output)?;
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct MotionInput {
    bytes: u64,
    crc32: u32,
    bindings: usize,
}

type MotionInputs = BTreeMap<PathBuf, MotionInput>;

struct Prepared {
    ctx: CpuSceneContext,
    copies: Copies,
    motion: MotionInputs,
}

impl Prepared {
    /// Discover motion data through the real scene builder. A bank may share
    /// inputs with another rig or a manifest entry, but never disagree on bytes.
    fn load(project: &Project, data: &Path) -> Result<Self> {
        let mut copies = Copies::collect(project, data)?;
        let (ctx, _) =
            project
                .scene
                .build_cpu(&project.assets, project.scene.default_npcs(), None)?;
        let target = data.join("assets");
        let mut motion = MotionInputs::new();
        for (bank, _) in ctx.locomotion_sets.values() {
            for (path, bytes, crc32) in bank.asset_inputs()? {
                match motion.entry(path.to_owned()) {
                    Entry::Vacant(entry) => {
                        copies.record(target.join(path), contained(&project.assets, path)?)?;
                        entry.insert(MotionInput {
                            bytes,
                            crc32,
                            bindings: 1,
                        });
                    }
                    Entry::Occupied(mut entry) => {
                        let input = entry.get_mut();
                        ensure!(
                            (input.bytes, input.crc32) == (bytes, crc32),
                            "inconsistent motion input across banks: {}",
                            path.display()
                        );
                        input.bindings += 1;
                    }
                }
            }
        }
        Ok(Self {
            ctx,
            copies,
            motion,
        })
    }
}

/// Validate the same rendered and simulated content used for publishing.
/// No source asset search path remains once this is called on the staged copy.
pub(crate) fn verify(project: &Project) -> Result<CpuSceneContext> {
    verify_contents(project, None)
}

fn verify_contents(project: &Project, source: Option<&MotionInputs>) -> Result<CpuSceneContext> {
    let Prepared {
        mut ctx, motion, ..
    } = Prepared::load(project, Path::new("data"))?;
    if let Some(source) = source {
        // Optional authored inputs can disappear without failing compilation:
        // the default graph and a bank without a search index are both legal.
        for (path, expected) in source {
            let actual = motion
                .get(path)
                .with_context(|| format!("missing staged motion input {}", path.display()))?;
            ensure!(
                actual == expected,
                "changed staged motion input {}",
                path.display()
            );
        }
        if let Some(path) = motion.keys().find(|path| !source.contains_key(*path)) {
            anyhow::bail!("unexpected staged motion input {}", path.display());
        }
    }
    engine_world::static_scene::archive::prepare_for_bake(&mut ctx.world, &ctx.assets)?;
    ctx.systems.validate()?;
    ctx.world_graph.validate()?;
    for (&coord, source) in ctx.world.blueprints() {
        source
            .blueprint(coord)
            .with_context(|| format!("verify cell {coord}"))?;
    }
    Ok(ctx)
}

pub(crate) fn export<P: GameProject>(
    project: Project,
    exe: &Path,
    destination: &Path,
) -> Result<()> {
    ensure!(
        cfg!(all(windows, target_arch = "x86_64", not(debug_assertions))),
        "export requires a Windows x64 release build"
    );
    ensure!(
        !destination.try_exists()?,
        "choose a new export directory {}",
        destination.display()
    );
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".export-")
        .tempdir_in(parent)?;
    let root = stage.path();
    let data = root.join("data");
    let assets = data.join("assets");
    let scene_out = data.join(project.manifest.entry.parent().unwrap());
    fs::create_dir_all(&assets)?;
    let count = project.scene.default_npcs();
    let Prepared {
        ctx,
        copies,
        motion,
    } = Prepared::load(&project, &data)?;
    let cells = project
        .scene
        .cook_cells(&ctx.world, &ctx.assets, &scene_out, count)?;
    drop(ctx);
    copies.copy()?;
    serde_json::to_writer_pretty(
        fs::File::create_new(root.join(MANIFEST))?,
        &project.manifest,
    )?;
    // Bake only meshes reachable from the final cooked catalog, including
    // cold aggregates. Temporary source reduction meshes are not distributable.
    let staged = Project::open::<P>(&root.join(MANIFEST), None)?;
    let ctx = verify_contents(&staged, Some(&motion))?;
    let mut baker = OfflineBaker::new(
        data.join(DAG_DIR),
        data.join(engine_assets::ArchiveDirs::VTEX_DIR),
    )?;
    let bake = baker.bake_registry(&ctx.assets, &ctx.workers)?;
    drop(ctx);
    let binary = &project.manifest.export.executable;
    let player = root.join(binary);
    fs::copy(exe, &player)?;

    let index = Index::build(root, binary)?;
    serde_json::to_writer_pretty(fs::File::create_new(root.join(INDEX))?, &index)?;
    let file_count = index.files.len();
    drop(index);
    Index::read(&player)?;
    fs::rename(root, destination).context("publish complete game directory")?;
    drop(stage.keep());
    crate::status(format_args!(
        "Published {} ({} cells, {} DAGs, {} stream pages, {} textures, {} indexed files)",
        destination.display(),
        cells,
        bake.unique_dags,
        bake.stream_pages,
        bake.vtex_total,
        file_count
    ));
    Ok(())
}
