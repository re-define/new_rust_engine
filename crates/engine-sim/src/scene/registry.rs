//! Scene builder registry, package discovery, manifest editing, offline cell cooking, and CPU/GPU loading.

use super::SCENE_MANIFEST;
use super::manifest::{ExternalChunk, Manifest};
use super::{
    CellBatch, CpuSceneContext, ProjectAssetBindings, SceneAssetEntry, SceneBuilder, SceneHost,
    ScenePlacement, load_declared_asset,
};
use crate::camera::CameraPath;
use anyhow::{Context, Result, ensure};
use engine_assets::AssetRegistry;
use engine_render_api::RenderConfig;
use engine_world::{StreamingConfig, World};
use glam::DVec3;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) type Build<S> = fn(&mut SceneBuilder<'_>, &Path, usize) -> Result<S>;

struct Factory<S> {
    build: Build<S>,
    adjust_eye: fn(DVec3) -> DVec3,
}

pub struct SceneRegistry<S> {
    builders: BTreeMap<&'static str, Factory<S>>,
}

impl<S> Default for SceneRegistry<S> {
    fn default() -> Self {
        Self {
            builders: BTreeMap::new(),
        }
    }
}

impl<S> SceneRegistry<S> {
    pub fn register(
        &mut self,
        name: &'static str,
        build: Build<S>,
        adjust_eye: fn(DVec3) -> DVec3,
    ) -> Result<()> {
        ensure!(!name.trim().is_empty(), "empty scene builder name");
        ensure!(
            !self.builders.contains_key(name),
            "duplicate scene builder {name}"
        );
        self.builders.insert(name, Factory { build, adjust_eye });
        Ok(())
    }

    /// An explicit path can point at a package directory or at its manifest.
    pub fn open(&self, path: impl AsRef<Path>) -> Result<ScenePackage<S>> {
        let path = path.as_ref();
        let file = if path.is_dir() {
            path.join(SCENE_MANIFEST)
        } else {
            path.to_owned()
        };
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("cannot read {}", file.display()))?;
        self.parse(&text, &file)
            .with_context(|| format!("invalid scene {}", file.display()))
    }

    pub(super) fn parse(&self, text: &str, file: &Path) -> Result<ScenePackage<S>> {
        let manifest: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        manifest.validate()?;
        let factory = self
            .builders
            .get(manifest.builder.as_str())
            .with_context(|| format!("unregistered scene builder {:?}", manifest.builder))?;
        Ok(ScenePackage {
            directory: file
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .to_owned(),
            manifest_path: file.to_owned(),
            manifest,
            build: factory.build,
            adjust_eye: factory.adjust_eye,
        })
    }

    pub fn discover(&self, root: &Path) -> Result<Vec<ScenePackage<S>>> {
        let mut entries = Vec::new();
        for entry in
            std::fs::read_dir(root).with_context(|| format!("cannot list {}", root.display()))?
        {
            let manifest = entry?.path().join(SCENE_MANIFEST);
            if manifest.is_file() {
                entries.push(manifest);
            }
        }
        entries.sort();
        entries.into_iter().map(|file| self.open(file)).collect()
    }

    /// Discover all valid scene manifests under `root` (both `*/scene.json` and variant manifests
    /// such as `*/combat.json`), skipping non-scene JSON files gracefully.
    pub fn discover_with_variants(&self, root: &Path) -> Vec<ScenePackage<S>> {
        let Ok(read_dir) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = read_dir
            .flatten()
            .map(|entry| entry.path())
            .filter(|dir| dir.is_dir())
            .collect();
        dirs.sort();
        let mut manifests = Vec::new();
        for dir in dirs {
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut dir_jsons = Vec::new();
            for f in files.flatten() {
                let p = f.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                {
                    dir_jsons.push(p);
                }
            }
            dir_jsons.sort_by(|a, b| {
                let a_main = a.file_name().and_then(|n| n.to_str()) == Some(SCENE_MANIFEST);
                let b_main = b.file_name().and_then(|n| n.to_str()) == Some(SCENE_MANIFEST);
                b_main.cmp(&a_main).then_with(|| a.cmp(b))
            });
            manifests.extend(dir_jsons);
        }
        manifests
            .into_iter()
            .filter_map(|file| self.open(file).ok())
            .collect()
    }
}

/// S belongs to the host and may hold per-scene state such as a lighting rig.
pub struct ScenePackage<S> {
    directory: PathBuf,
    manifest_path: PathBuf,
    pub(super) manifest: Manifest,
    build: Build<S>,
    adjust_eye: fn(DVec3) -> DVec3,
}

impl<S> ScenePackage<S> {
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }
    pub fn builder_name(&self) -> &str {
        &self.manifest.builder
    }
    pub fn label(&self) -> &str {
        &self.manifest.title
    }
    pub fn default_npcs(&self) -> usize {
        self.manifest.npcs
    }
    pub fn camera(&self) -> &CameraPath {
        &self.manifest.camera
    }
    pub fn asset_roots(&self) -> &[PathBuf] {
        &self.manifest.asset_roots
    }
    pub fn declared_assets(&self) -> &[SceneAssetEntry] {
        &self.manifest.assets
    }
    /// Scene-relative disk payloads other than the separately resolved asset library.
    pub fn package_files(&self) -> impl Iterator<Item = &Path> {
        self.manifest
            .chunks
            .iter()
            .map(|c| c.file.as_path())
            .chain(self.manifest.render_blocks.as_deref())
            .chain(self.manifest.audio.clips.iter().map(|c| Path::new(&c.file)))
    }
    pub fn placements(&self) -> &[ScenePlacement] {
        &self.manifest.placements
    }

    pub fn add_asset_root(&mut self, root: PathBuf) -> bool {
        if self.manifest.asset_roots.contains(&root) {
            return false;
        }
        self.manifest.asset_roots.push(root);
        true
    }

    /// Resolve a reference before publishing it. Import never creates a scene instance.
    pub fn link_asset(
        &mut self,
        bindings: &mut ProjectAssetBindings,
        assets: &AssetRegistry,
        global_assets: &Path,
        mut entry: SceneAssetEntry,
    ) -> Result<(String, bool)> {
        if let Some(existing) = self.manifest.assets.iter().find(|a| a.path == entry.path) {
            return Ok((existing.id.clone(), false));
        }
        let base = entry.id.clone();
        let mut suffix = 1u32;
        while self.manifest.assets.iter().any(|a| a.id == entry.id) {
            entry.id = format!("{base}_{suffix}");
            suffix += 1;
        }
        let id = entry.id.clone();
        let asset = load_declared_asset(
            assets,
            self.directory(),
            self.asset_roots(),
            global_assets,
            &entry,
        )?;
        bindings.entries.insert(id.clone(), asset);
        self.manifest.assets.push(entry);
        Ok((id, true))
    }

    /// Unlinking a library reference must never delete authored scene objects.
    pub fn unlink_asset(&mut self, bindings: &mut ProjectAssetBindings, id: &str) -> Result<()> {
        ensure!(
            !self.manifest.placements.iter().any(|p| p.asset == id),
            "Asset '{id}' is used by scene placements"
        );
        let index = self
            .manifest
            .assets
            .iter()
            .position(|a| a.id == id)
            .with_context(|| format!("Unknown asset reference '{id}'"))?;
        self.manifest.assets.remove(index);
        bindings.entries.remove(id);
        Ok(())
    }

    /// Persist this scene package's current manifest (including local/external asset references,
    /// search roots, and placements) back to its `scene.json` file on disk.
    pub fn save_manifest(&self) -> Result<()> {
        self.manifest.validate()?;
        let text = serde_json::to_string_pretty(&self.manifest)?;
        std::fs::write(&self.manifest_path, text)
            .with_context(|| format!("write manifest {}", self.manifest_path.display()))?;
        Ok(())
    }

    /// Replace only the view track. Keep cell files relative to the original
    /// package, and keep the previous track if validation fails.
    pub fn set_camera(&mut self, camera: CameraPath) -> Result<()> {
        camera.validate()?;
        self.manifest.camera = camera;
        Ok(())
    }

    pub fn sample_camera(&self, progress: f32) -> (DVec3, DVec3) {
        let (eye, target) = self.camera().sample(progress);
        ((self.adjust_eye)(eye), target)
    }

    /// Export the current registered sources, never the simulated live rows.
    /// Publish the manifest last so an incomplete cook cannot be discovered.
    pub fn cook_cells(
        mut self,
        world: &World,
        assets: &AssetRegistry,
        out: &Path,
        npcs: usize,
    ) -> Result<usize> {
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(out)
            .with_context(|| format!("create new package {}", out.display()))?;
        self.manifest.audio.copy_files(&self.directory, out)?;
        self.manifest.chunks.clear();
        let catalog = PathBuf::from("static.rpack");
        self.manifest.render_blocks =
            engine_world::static_scene::archive::cook(world, assets, &out.join(&catalog))?
                .then_some(catalog);
        self.manifest.npcs = npcs;
        let mut cells: Vec<_> = world.blueprints().iter().collect();
        cells.sort_unstable_by_key(|(c, _)| (c.z, c.x, c.y));
        for (&coord, source) in cells {
            let file = if coord.y == 0 {
                PathBuf::from(format!("cell_{}_{}.wcell", coord.x, coord.z))
            } else {
                PathBuf::from(format!("cell_{}_{}_{}.wcell", coord.x, coord.y, coord.z))
            };
            let bp = source.blueprint(coord)?;
            let dst = std::fs::File::create_new(out.join(&file))?;
            let info = bp.write_binary(std::io::BufWriter::new(dst))?;
            self.manifest.chunks.push(ExternalChunk {
                coord: [coord.x, coord.y, coord.z],
                file,
                info: Some(info),
            });
        }
        self.manifest.validate()?;
        let mut manifest = std::fs::File::create_new(out.join(SCENE_MANIFEST))?;
        serde_json::to_writer_pretty(&mut manifest, &self.manifest)?;
        Ok(self.manifest.chunks.len())
    }

    pub fn streaming_config(&self) -> StreamingConfig {
        self.manifest.streaming
    }

    pub fn simulation_config(&self) -> crate::SimulationActivationConfig {
        self.manifest.simulation
    }

    /// Build a scene package purely on the CPU without creating a Vulkan device,
    /// swapchain, render thread, or physics thread.
    pub fn build_cpu(
        &self,
        assets: &Path,
        npcs: usize,
        dag_cache_dir: Option<PathBuf>,
    ) -> Result<(CpuSceneContext, S)> {
        let worker_threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);
        self.manifest.simulation.validate()?;
        let io =
            engine_jobs::io::IoPool::new(self.manifest.streaming.io_workers, Default::default())?;
        let workers = Arc::new(engine_jobs::WorkerPool::from_config(
            engine_jobs::PoolConfig::new("cpu-scene-worker", worker_threads),
        ));
        let mut world = World::new(self.manifest.streaming, 128)?;
        crate::simulation::register_runtime_ecs_metadata(&mut world)?;
        world.set_io_pool(&io);
        if let Some(dir) = &dag_cache_dir {
            world.insert_resource(engine_world::static_scene::ReductionCache::new(dir));
        }
        world.insert_resource(self.manifest.simulation);
        world.insert_resource(crate::SceneQueries::default());

        let mut ctx = CpuSceneContext {
            world,
            assets: AssetRegistry::new(),
            io,
            workers,
            render_config: RenderConfig::default(),
            world_graph: crate::WorldSystemGraph::default(),
            systems: engine_world::Schedule::default(),
            bodies: crate::simulation::BodyBindings::default(),
            locomotion_sets: std::collections::HashMap::new(),
            higen: None,
        };
        let io_clone = ctx.io.clone();
        let state = self.load_into(&mut ctx, &io_clone, assets, npcs, None)?;
        Ok((ctx, state))
    }

    /// Populate any [`SceneHost`] (`CpuSceneContext` or `EngineRuntime`) from this scene package.
    pub fn load_into<H: SceneHost>(
        &self,
        host: &mut H,
        io: &engine_jobs::io::IoPool,
        assets: &Path,
        npcs: usize,
        trace: Option<&crate::Trace>,
    ) -> Result<S> {
        let timeline = engine_audio::AudioTimeline::load(&self.directory, &self.manifest.audio)
            .with_context(|| format!("load scene audio for {}", self.label()))?;
        host.world().insert_resource(timeline);
        let mut builder = SceneBuilder {
            host,
            cells: self
                .manifest
                .render_blocks
                .is_none()
                .then(CellBatch::default),
        };
        let state = {
            let _scope = trace.map(|t| t.startup().span("Startup", "SceneBuilder"));
            (self.build)(&mut builder, assets, npcs)
                .with_context(|| format!("building scene {}", self.label()))?
        };
        let cells = builder.cells;
        let asset_reg = host.assets();
        if let Some(cells) = cells {
            let _scope = trace.map(|t| t.startup().span("Startup", "BuildRenderCatalog"));
            cells
                .install(host.world(), &asset_reg, &self.manifest.chunks)
                .with_context(|| format!("publishing cells for {}", self.label()))?;
        }
        if let Some(file) = &self.manifest.render_blocks {
            let _scope = trace.map(|t| t.startup().span("Startup", "ReadRenderCatalog"));
            engine_world::static_scene::archive::install(
                host.world(),
                &asset_reg,
                io,
                self.directory.join(file),
            )?;
        }
        let _scope = trace.map(|t| t.startup().span("Startup", "RegisterCellsAndSystems"));
        for chunk in &self.manifest.chunks {
            let [x, y, z] = chunk.coord;
            host.world().register_chunk_file(
                glam::IVec3::new(x, y, z),
                self.directory.join(&chunk.file),
                chunk.info,
            )?;
        }

        let mut bindings = ProjectAssetBindings::default();
        for entry in &self.manifest.assets {
            let loaded = load_declared_asset(
                &asset_reg,
                &self.directory,
                &self.manifest.asset_roots,
                assets,
                entry,
            )?;
            bindings.entries.insert(entry.id.clone(), loaded);
        }
        for placement in &self.manifest.placements {
            let loaded = bindings
                .entries
                .get_mut(&placement.asset)
                .expect("manifest validates every placement reference");
            super::project::spawn_placement(host.world(), &asset_reg, placement, loaded)?;
        }
        host.world().insert_resource(bindings);
        Ok(state)
    }
}
