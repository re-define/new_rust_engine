//! Publish a complete, relocatable directory. The staging directory is on
//! the destination volume. Nothing refers back to the source after cooking.
use crate::project::{Project, contained, read_json, relative};
use anyhow::{Context, Result, ensure};
use engine_baker::OfflineBaker;
use engine_sim::{game::GameProject, resolve_asset_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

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
        let n = file.read(&mut buffer)?;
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
pub(crate) struct Index {
    version: u32,
    executable: String,
    files: BTreeMap<String, Fingerprint>,
}

fn scan(root: &Path, path: &Path, out: &mut BTreeMap<String, Fingerprint>) -> Result<()> {
    let info = path.symlink_metadata()?;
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
    if info.is_dir() {
        for entry in fs::read_dir(path)? {
            scan(root, &entry?.path(), out)?;
        }
    } else {
        ensure!(info.is_file(), "unsupported file type {}", path.display());
        let key = relative(path.strip_prefix(root)?)?;
        ensure!(
            out.insert(key, fingerprint(path)?).is_none(),
            "duplicate package path"
        );
    }
    Ok(())
}

impl Index {
    fn build(dir: &Path, executable: &str) -> Result<Self> {
        let mut files = BTreeMap::new();
        scan(dir, &dir.join("data"), &mut files)?;
        scan(dir, &dir.join(executable), &mut files)?;
        Ok(Self {
            version: 1,
            executable: executable.into(),
            files,
        })
    }

    fn read(exe: &Path) -> Result<Self> {
        let dir = exe.parent().context("executable has no parent")?;
        let expected: Self = read_json(&dir.join(INDEX))?;
        ensure!(
            expected.version == 1
                && exe
                    .file_name()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&expected.executable)),
            "incompatible package or executable name"
        );
        let actual = Self::build(dir, &expected.executable)?;
        for (key, record) in &expected.files {
            ensure!(
                actual.files.get(key) == Some(record),
                "missing or modified game file {key}"
            );
        }
        ensure!(
            actual.files.len() == expected.files.len(),
            "unindexed files under data"
        );
        Ok(expected)
    }

    /// The renderer's content-addressed directories also accept newly
    /// derived pages. Seed only missing or damaged entries in writable space.
    pub(crate) fn seed_cache(&self, root: &Path, cache: &Path) -> Result<()> {
        for (key, record) in &self.files {
            if !key.starts_with("data/baked_dags/") && !key.starts_with("data/baked_vtex/") {
                continue;
            }
            let dst = cache.join(key.strip_prefix("data/").unwrap());
            if dst.try_exists()? && fingerprint(&dst)? == *record {
                continue;
            }
            let dir = dst.parent().unwrap();
            fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            io::copy(&mut fs::File::open(root.join(key))?, &mut temp)?;
            temp.persist(dst)?;
        }
        Ok(())
    }
}

pub(crate) fn installed<P: GameProject>(exe: &Path) -> Result<(Project, Index)> {
    let index = Index::read(exe)?;
    let project = Project::open::<P>(&exe.parent().unwrap().join(MANIFEST), None)?;
    ensure!(
        project.manifest.export.executable == index.executable,
        "project and package executable differ"
    );
    Ok((project, index))
}

#[derive(Default)]
struct Copies(BTreeMap<PathBuf, PathBuf>);

impl Copies {
    fn add(&mut self, base: &Path, name: &Path, target: &Path) -> Result<()> {
        let source = contained(base, name)?;
        let dest = target.join(name);
        if let Some(previous) = self.0.get(&dest) {
            ensure!(
                *previous == source,
                "conflicting sources for {}",
                dest.display()
            );
            return Ok(());
        }
        if name
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gltf") || e.eq_ignore_ascii_case("glb"))
        {
            let parent = name.parent().unwrap();
            let deps = engine_assets::gltf_dependencies(&fs::read(&source)?)
                .with_context(|| format!("read dependencies of {}", source.display()))?;
            for dep in deps {
                let file = contained(source.parent().unwrap(), &dep)?;
                self.record(target.join(parent).join(dep), file)?;
            }
        }
        self.record(dest, source)
    }

    fn record(&mut self, dest: PathBuf, source: PathBuf) -> Result<()> {
        if let Some(previous) = self.0.insert(dest.clone(), source.clone()) {
            ensure!(
                previous == source,
                "conflicting sources for {}",
                dest.display()
            );
        }
        Ok(())
    }

    fn collect(project: &Project, data: &Path) -> Result<Self> {
        let target = &data.join("assets");
        let scene_out = &data.join(project.manifest.entry.parent().unwrap());
        let mut copies = Self::default();
        for file in &project.manifest.assets {
            copies.add(&project.assets, file, target)?;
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
            if let Ok(file) = resolved.strip_prefix(scene.directory()) {
                copies.add(scene.directory(), file, scene_out)?;
            } else {
                copies.add(&project.assets, name, target)?;
            }
        }
        Ok(copies)
    }

    fn copy(self) -> Result<()> {
        for (to, from) in self.0 {
            fs::create_dir_all(to.parent().unwrap())?;
            let mut output =
                fs::File::create_new(&to).with_context(|| format!("create {}", to.display()))?;
            io::copy(&mut fs::File::open(from)?, &mut output)?;
        }
        Ok(())
    }
}

/// Validate the same rendered and simulated content used for publishing.
/// No source asset search path remains once this is called on the staged copy.
pub(crate) fn verify(project: &Project) -> Result<engine_sim::CpuSceneContext> {
    Copies::collect(project, Path::new("data"))?;
    let (mut ctx, _) =
        project
            .scene
            .build_cpu(&project.assets, project.scene.default_npcs(), None)?;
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
    let copies = Copies::collect(&project, &data)?;
    fs::create_dir_all(&assets)?;
    let count = project.scene.default_npcs();
    let (ctx, _) = project.scene.build_cpu(&project.assets, count, None)?;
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
    let ctx = verify(&staged)?;
    let mut baker = OfflineBaker::new(data.join("baked_dags"), data.join("baked_vtex"))?;
    let bake = baker.bake_registry(&ctx.assets, &ctx.workers)?;
    drop(ctx);
    let binary = &project.manifest.export.executable;
    let player = root.join(binary);
    fs::copy(exe, &player)?;

    let index = Index::build(root, binary)?;
    serde_json::to_writer_pretty(fs::File::create_new(root.join(INDEX))?, &index)?;
    Index::read(&player)?;
    fs::rename(root, destination).context("publish complete game directory")?;
    drop(stage.keep());
    println!(
        "Published {} ({} cells, {} DAGs, {} stream pages, {} textures, {} indexed files)",
        destination.display(),
        cells,
        bake.unique_dags,
        bake.stream_pages,
        bake.vtex_total,
        index.files.len()
    );
    Ok(())
}
