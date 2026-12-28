//! Scene packages consist of a validated manifest and a registered builder.
//! The application chooses which builders to link. No GPU is needed to inspect or build a package.
mod clock;
mod project;
use crate::{NpcAgent, camera::CameraPath};
use anyhow::{Context, Result, ensure};
pub use clock::{AuditShot, CelestialFrame, SceneClock};
pub(crate) use project::{canonicalize_base, classify_asset_origin_with_base};
pub use project::{
    LoadedProjectAsset, ProjectAssetBindings, SceneAssetEntry, SceneAssetKind, ScenePlacement,
    classify_asset_origin, copy_asset_into_project, create_new_project, infer_asset_id,
    load_declared_asset, normalize_manifest_path, register_project_builder, resolve_asset_path,
    spawn_placement, spawn_single_mesh_instance,
};
use engine_assets::{AssetRegistry, SkeletonAsset};
use engine_core::AssetHandle;
use engine_physics::PhysicsBodySpawn;
use engine_render_api::RenderConfig;
use engine_uaf::{MotionBank, TraitStack};
use engine_world::{ChunkBlueprint, StreamingConfig, World};
use glam::DVec3;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Resolve ownership in source coordinates before a row can migrate into a
/// different render tile. Multiple builder submissions form a single catalog.
#[derive(Default)]
struct CellBatch(BTreeMap<(i32, i32, i32), ChunkBlueprint>);
impl CellBatch {
    fn add(&mut self, cells: impl IntoIterator<Item = ChunkBlueprint>) {
        for cell in cells {
            let c = cell.coord;
            self.0.insert((c.z, c.x, c.y), cell);
        }
    }
    fn install(
        mut self,
        world: &mut World,
        assets: &AssetRegistry,
        external: &[ExternalChunk],
    ) -> Result<()> {
        for ExternalChunk {
            coord: [x, y, z], ..
        } in external
        {
            self.0.remove(&(*z, *x, *y));
        }
        if self.0.is_empty() {
            return Ok(());
        }
        engine_world::static_scene::install_cells(world, assets, self.0.into_values())
    }
}

/// Pure-CPU scene build context for offline asset baking (`--bake-dags`) and world cell
/// cooking (`--cook-cells`) without initializing Vulkan, swapchains, render threads, or
/// physics threads.
pub struct CpuSceneContext {
    pub world: World,
    pub assets: Arc<AssetRegistry>,
    pub io: engine_jobs::io::IoPool,
    pub workers: Arc<engine_jobs::WorkerPool>,
    pub render_config: RenderConfig,
    pub world_graph: crate::WorldSystemGraph,
    pub systems: engine_world::Schedule,
    pub bodies: crate::simulation::BodyBindings,
    pub locomotion_sets:
        std::collections::HashMap<engine_core::AssetId, (Arc<MotionBank>, TraitStack)>,
    pub higen: Option<crate::HiGenRuntime>,
}

/// Host abstraction implemented by both pure-CPU [`CpuSceneContext`] and full GPU `EngineRuntime`.
/// Allows [`SceneBuilder`] and all `scene-*` packages to stay 100% decoupled from Vulkan & rendering.
pub trait SceneHost {
    fn world(&mut self) -> &mut World;
    fn assets(&self) -> Arc<AssetRegistry>;
    fn render_config(&mut self) -> &mut RenderConfig;
    fn register_physics_body(&mut self, body: PhysicsBodySpawn);
    fn install_higen(&mut self, runtime: crate::HiGenRuntime);
    fn world_graph(&mut self) -> &mut crate::WorldSystemGraph;
    fn systems(&mut self) -> &mut engine_world::Schedule;
    fn add_agent(&mut self, npc: NpcAgent);
    fn set_simulation_activation(
        &mut self,
        activation: crate::SimulationActivationConfig,
    ) -> Result<()>;
    fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    );
    fn add_extractor(&mut self, extractor: Box<dyn crate::WorldExtractor>) {
        let _ = extractor;
    }
}

impl SceneHost for CpuSceneContext {
    fn world(&mut self) -> &mut World {
        &mut self.world
    }
    fn assets(&self) -> Arc<AssetRegistry> {
        Arc::clone(&self.assets)
    }
    fn render_config(&mut self) -> &mut RenderConfig {
        &mut self.render_config
    }
    fn register_physics_body(&mut self, body: PhysicsBodySpawn) {
        self.bodies.register(&mut self.world, body);
    }
    fn install_higen(&mut self, runtime: crate::HiGenRuntime) {
        self.higen = Some(runtime);
    }
    fn world_graph(&mut self) -> &mut crate::WorldSystemGraph {
        &mut self.world_graph
    }
    fn systems(&mut self) -> &mut engine_world::Schedule {
        &mut self.systems
    }
    fn add_agent(&mut self, npc: NpcAgent) {
        crate::simulation::bind_agent(&mut self.world, npc);
    }
    fn set_simulation_activation(
        &mut self,
        activation: crate::SimulationActivationConfig,
    ) -> Result<()> {
        activation.validate()?;
        self.world.insert_resource(activation);
        Ok(())
    }
    fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    ) {
        self.locomotion_sets.insert(skeleton.id, (bank, stack));
    }
}

/// Content creation API. Render, physics and job threads stay private to the runtime host.
pub struct SceneBuilder<'a> {
    host: &'a mut dyn SceneHost,
    cells: Option<CellBatch>,
}

impl SceneBuilder<'_> {
    pub fn world(&mut self) -> &mut World {
        self.host.world()
    }
    pub fn assets(&self) -> Arc<AssetRegistry> {
        self.host.assets()
    }
    /// Cooked render archives provide the original placements. Builders can
    /// still register their mesh library, but can skip expanding the world.
    pub fn needs_source_cells(&self) -> bool {
        self.cells.is_some()
    }
    /// Publish at the end of scene construction. Later submissions replace
    /// the same source coordinate. Explicit files override all builder rows.
    pub fn publish_cells(&mut self, cells: impl IntoIterator<Item = ChunkBlueprint>) {
        if let Some(batch) = &mut self.cells {
            batch.add(cells);
        }
    }
    pub fn render_config(&mut self) -> &mut RenderConfig {
        self.host.render_config()
    }
    pub fn register_physics_body(&mut self, body: PhysicsBodySpawn) {
        self.host.register_physics_body(body);
    }
    /// Install a runtime `engine-procgen` `HiGen` multi-tier procedural scatter layer mounting into `FastGeoPage`s.
    pub fn install_higen(&mut self, runtime: crate::HiGenRuntime) {
        self.host.install_higen(runtime);
    }
    /// Register named world tasks with dependencies on engine systems.
    pub fn world_graph(&mut self) -> &mut crate::WorldSystemGraph {
        self.host.world_graph()
    }
    /// Register ECS schedule systems executing within a specific [`engine_world::Phase`].
    pub fn systems(&mut self) -> &mut engine_world::Schedule {
        self.host.systems()
    }
    /// Register an extensible `WorldExtractor` executed during frame snapshot extraction.
    pub fn add_extractor(&mut self, extractor: impl crate::WorldExtractor) {
        self.host.add_extractor(Box::new(extractor));
    }
    pub fn add_agent(&mut self, npc: NpcAgent) {
        self.host.add_agent(npc);
    }
    /// Override per-module simulation activation bands (Physics, UAF, Mover, AI) for this scene.
    pub fn set_simulation_activation(
        &mut self,
        activation: crate::SimulationActivationConfig,
    ) -> Result<()> {
        self.host.set_simulation_activation(activation)
    }
    /// Optional skeleton-specific bank and graph. Other rigs keep using the scene default.
    pub fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    ) {
        self.host
            .set_locomotion_for_skeleton(skeleton, bank, stack);
    }
}

/// Deserialize either legacy 2D `[x, z]` (mapped to `[x, 0, z]`) or full 3D `[x, y, z]`.
fn deserialize_chunk_coord<'de, D>(deserializer: D) -> std::result::Result<[i32; 3], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<i32>::deserialize(deserializer)?;
    match raw.as_slice() {
        [x, z] => Ok([*x, 0, *z]),
        [x, y, z] => Ok([*x, *y, *z]),
        _ => Err(serde::de::Error::custom(
            "expected chunk coord as [x, z] or [x, y, z]",
        )),
    }
}

/// Serialize flat (`y == 0`) chunk coords compactly as `[x, z]` and vertical partitions as `[x, y, z]`.
fn serialize_chunk_coord<S>(coord: &[i32; 3], serializer: S) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::Serialize;
    if coord[1] == 0 {
        [coord[0], coord[2]].serialize(serializer)
    } else {
        coord.serialize(serializer)
    }
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalChunk {
    #[serde(
        deserialize_with = "deserialize_chunk_coord",
        serialize_with = "serialize_chunk_coord"
    )]
    coord: [i32; 3],
    file: PathBuf,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    builder: String,
    title: String,
    npcs: usize,
    #[serde(default)]
    streaming: StreamingConfig,
    #[serde(default)]
    simulation: crate::SimulationActivationConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    asset_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assets: Vec<SceneAssetEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    placements: Vec<ScenePlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    chunks: Vec<ExternalChunk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    render_blocks: Option<PathBuf>,
    camera: CameraPath,
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported scene version {}",
            self.version
        );
        ensure!(!self.title.trim().is_empty(), "scene title is empty");
        let mut asset_ids = std::collections::HashSet::new();
        for asset in &self.assets {
            ensure!(
                !asset.id.trim().is_empty() && asset_ids.insert(asset.id.as_str()),
                "empty or duplicate scene asset id {:?}",
                asset.id
            );
            ensure!(
                !asset.path.as_os_str().is_empty(),
                "scene asset {:?} has an empty path",
                asset.id
            );
        }
        for placement in &self.placements {
            ensure!(
                asset_ids.contains(placement.asset.as_str()),
                "placement {:?} references undeclared scene asset {:?}",
                placement.name,
                placement.asset
            );
            ensure!(
                placement.position.iter().all(|v| v.is_finite())
                    && placement.rotation_deg.iter().all(|v| v.is_finite())
                    && placement.scale.iter().all(|v| v.is_finite() && *v > 0.0),
                "invalid transform on placement {:?}",
                placement.name
            );
        }
        let mut coords = std::collections::HashSet::new();
        for chunk in &self.chunks {
            ensure!(
                coords.insert(chunk.coord),
                "duplicate external chunk {:?}",
                chunk.coord
            );
            ensure!(
                !chunk.file.as_os_str().is_empty() && chunk.file.is_relative(),
                "expected a scene-relative chunk file"
            );
        }
        if let Some(file) = &self.render_blocks {
            ensure!(
                self.streaming.representation.is_some()
                    && !file.as_os_str().is_empty()
                    && file
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))),
                "expected a relative render catalog and representation grid"
            );
        }
        self.streaming.validate()?;
        self.simulation.validate()?;
        self.camera.validate()
    }
}

type Build<S> = fn(&mut SceneBuilder<'_>, &Path, usize) -> Result<S>;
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
            path.join("scene.json")
        } else {
            path.to_owned()
        };
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("cannot read {}", file.display()))?;
        self.parse(&text, &file)
            .with_context(|| format!("invalid scene {}", file.display()))
    }

    fn parse(&self, text: &str, file: &Path) -> Result<ScenePackage<S>> {
        let manifest: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        manifest.validate()?;
        let factory = self
            .builders
            .get(manifest.builder.as_str())
            .with_context(|| format!("unregistered scene builder {:?}", manifest.builder))?;
        Ok(ScenePackage {
            directory: file.parent().unwrap_or(Path::new(".")).to_owned(),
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
            let manifest = entry?.path().join("scene.json");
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
            // Place primary `scene.json` before secondary variants (e.g. `combat.json`).
            dir_jsons.sort_by(|a, b| {
                let a_main = a.file_name().and_then(|n| n.to_str()) == Some("scene.json");
                let b_main = b.file_name().and_then(|n| n.to_str()) == Some("scene.json");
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
    manifest: Manifest,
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

    /// Add (or deduplicate by ID) a local/external asset reference in this scene's manifest,
    /// returning the assigned unique `id`.
    pub fn add_declared_asset(&mut self, mut entry: SceneAssetEntry) -> String {
        if let Some(existing) = self.manifest.assets.iter().find(|a| a.path == entry.path) {
            return existing.id.clone();
        }
        let base = entry.id.clone();
        let mut idx = 1u32;
        while self.manifest.assets.iter().any(|a| a.id == entry.id) {
            entry.id = format!("{base}_{idx}");
            idx += 1;
        }
        let id = entry.id.clone();
        self.manifest.assets.push(entry);
        id
    }

    /// Remove a declared asset entry and any placements referencing it.
    pub fn remove_declared_asset(&mut self, id: &str) -> bool {
        let before = self.manifest.assets.len();
        self.manifest.assets.retain(|a| a.id != id);
        if self.manifest.assets.len() != before {
            self.manifest.placements.retain(|p| p.asset != id);
            true
        } else {
            false
        }
    }

    pub fn add_placement(&mut self, placement: ScenePlacement) {
        self.manifest.placements.push(placement);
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
            bp.write_binary(std::io::BufWriter::new(dst))?;
            self.manifest.chunks.push(ExternalChunk {
                coord: [coord.x, coord.y, coord.z],
                file,
            });
        }
        self.manifest.validate()?;
        let mut manifest = std::fs::File::create_new(out.join("scene.json"))?;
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
    /// swapchain, render thread, or physics thread. Used by headless `--bake-dags`
    /// and `--cook-cells` in zero-GPU environments.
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
        crate::simulation::register_runtime_ecs_metadata(&mut world);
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

    /// Populate any [`SceneHost`] (`CpuSceneContext` or `EngineRuntime`) from this scene package:
    /// executes the scene builder, installs cells / cooked static archives, and registers external chunk files.
    pub fn load_into<H: SceneHost>(
        &self,
        host: &mut H,
        io: &engine_jobs::io::IoPool,
        assets: &Path,
        npcs: usize,
        trace: Option<&crate::Trace>,
    ) -> Result<S> {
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
            host.world()
                .register_chunk_file(glam::IVec3::new(x, y, z), self.directory.join(&chunk.file));
        }

        // Load all local & external assets declared in `scene.json` and spawn any declared placements.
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
            if let Some(loaded) = bindings.entries.get(&placement.asset) {
                spawn_placement(host.world(), &asset_reg, placement, loaded)?;
            }
        }
        host.world().insert_resource(bindings);
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_replacement_precedes_render_tile_extraction() -> Result<()> {
        use engine_core::EntityTags as T;
        use engine_world::static_scene::StaticScene;
        let assets = AssetRegistry::new();
        let mesh = assets
            .insert_named("block", engine_assets::primitives::unit_cube())
            .id;
        let mut w = World::new(
            StreamingConfig {
                chunk_size_m: 16.,
                representation: Some(engine_world::RepresentationConfig {
                    leaf_m: 64.,
                    levels: 2,
                    aggregate_m: 100.,
                    hysteresis_m: 2.,
                    prewarm_m: 8.,
                    max_error_px: 1.5,
                    warmup_frames: 5,
                }),
                ..Default::default()
            },
            8,
        )?;
        let cell = |x, position| ChunkBlueprint {
            coord: glam::IVec3::new(x, 0, -1),
            shared_entities: vec![engine_world::EntitySpawnDesc {
                mesh,
                world_position: DVec3::new(position, 0., -4.),
                tags: T::SPATIALLY_LOADED | T::VISIBLE,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut batch = CellBatch::default();
        batch.add([cell(1, 20.), cell(2, 36.)]);
        batch.add([cell(2, 40.)]);
        batch.install(
            &mut w,
            &assets,
            &[ExternalChunk {
                coord: [1, 0, -1],
                file: "empty.json".into(),
            }],
        )?;
        let pages = w.resource::<StaticScene>().unwrap().pages();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].rows.len(), 1);
        assert_eq!(pages[0].rows[0].model_at(pages[0].origin).w_axis.x, 40.);
        Ok(())
    }

    #[test]
    fn manifest_supports_both_2d_and_3d_external_chunk_coords() -> Result<()> {
        let mut r = SceneRegistry::default();
        let no_op: Build<()> = |_, _, _| Ok(());
        r.register("vertical", no_op, |eye| eye)?;
        let spec = serde_json::json!({
            "version": 1, "title": "Vertical", "builder": "vertical", "npcs": 0,
            "chunks": [
                {"coord": [2, -3], "file": "cell_2_-3.wcell"},
                {"coord": [2, 1, -3], "file": "cell_2_1_-3.wcell"}
            ],
            "camera": {"tour_seconds": 1, "fly_speed": 2, "fov_y_degrees": 60, "near": 0.1, "keys": [
                {"t": 0, "eye": [0, 0, 1], "target": [0, 0, 0]},
                {"t": 1, "eye": [1, 0, 1], "target": [1, 0, 0]}
            ]}
        });
        let pkg = r.parse(&spec.to_string(), Path::new("vert/scene.json"))?;
        assert_eq!(pkg.manifest.chunks[0].coord, [2, 0, -3]);
        assert_eq!(pkg.manifest.chunks[1].coord, [2, 1, -3]);
        // Duplicate 2D & equivalent 3D coord `[2, 0, -3]` must be rejected.
        let mut dup = spec.clone();
        dup["chunks"][1]["coord"] = serde_json::json!([2, 0, -3]);
        assert!(
            r.parse(&dup.to_string(), Path::new("vert/scene.json"))
                .is_err()
        );
        Ok(())
    }
    #[test]
    fn reject_invalid_manifests_before_creating_a_world() -> Result<()> {
        let mut r = SceneRegistry::default();
        let no_op: Build<()> = |_, _, _| Ok(());
        r.register("example", no_op, |eye| eye)?;
        assert!(r.register("example", no_op, |eye| eye).is_err());
        let spec = serde_json::json!({
            "version":1,"title":"Test","builder":"example","npcs":0,
            "streaming":{"loading_range_m":50},
            "camera":{"tour_seconds":1,"fly_speed":2,"fov_y_degrees":60,"near":0.1,"keys":[
                {"t":0,"eye":[0,0,1],"target":[0,0,0]},
                {"t":1,"eye":[1,0,1],"target":[1,0,0]}]}
        });
        let parse = |v: &serde_json::Value| r.parse(&v.to_string(), Path::new("test/scene.json"));
        let mut p = parse(&spec)?;
        assert_eq!(p.directory(), Path::new("test"));
        assert_eq!(p.manifest.streaming.loading_range_m, 50.0);
        assert_eq!(p.sample_camera(0.5).0, DVec3::new(0.5, 0.0, 1.0));
        let mut override_path = spec["camera"].clone();
        override_path["fly_speed"] = 16.into();
        p.set_camera(serde_json::from_value(override_path.clone())?)?;
        assert_eq!(p.camera().fly_speed, 16.);
        override_path["keys"][0]["t"] = 1.into();
        assert!(
            p.set_camera(serde_json::from_value(override_path)?)
                .is_err()
        );
        assert_eq!(p.sample_camera(0.5).0, DVec3::new(0.5, 0.0, 1.0));
        for (key, value) in [
            ("/builder", serde_json::json!("missing")),
            ("/version", serde_json::json!(2)),
            ("/streaming", serde_json::json!({"max_spawns_per_frame":0})),
            ("/streaming/loading_range_m", serde_json::json!(4000)),
            ("/camera/keys/1/t", serde_json::json!(0)),
            ("/camera/tour_seconds", serde_json::json!(0)),
            ("/camera/keys/1/target", serde_json::json!([1, 0, 1])),
        ] {
            let mut bad = spec.clone();
            *bad.pointer_mut(key).unwrap() = value;
            assert!(parse(&bad).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn build_cpu_and_cook_cells_run_without_vulkan() -> Result<()> {
        let mut r = SceneRegistry::default();
        let build: Build<usize> = |b, _, npcs| {
            let mesh = b
                .assets()
                .insert_named("cpu_cube", engine_assets::primitives::unit_cube())
                .id;
            b.publish_cells([ChunkBlueprint {
                coord: glam::IVec3::ZERO,
                detail_entities: vec![engine_world::EntitySpawnDesc {
                    mesh,
                    world_position: DVec3::new(2.0, 0.0, 2.0),
                    tags: engine_core::EntityTags::SPATIALLY_LOADED
                        | engine_core::EntityTags::VISIBLE,
                    ..Default::default()
                }],
                ..Default::default()
            }]);
            Ok(npcs)
        };
        r.register("cpu_demo", build, |eye| eye)?;
        let spec = serde_json::json!({
            "version": 1, "title": "CpuDemo", "builder": "cpu_demo", "npcs": 3,
            "camera": {"tour_seconds": 1, "fly_speed": 2, "fov_y_degrees": 60, "near": 0.1, "keys": [
                {"t": 0, "eye": [0, 0, 1], "target": [0, 0, 0]},
                {"t": 1, "eye": [1, 0, 1], "target": [1, 0, 0]}
            ]}
        });
        let pkg = r.parse(&spec.to_string(), Path::new("cpu_demo/scene.json"))?;
        let (ctx, count) = pkg.build_cpu(Path::new("."), 3, None)?;
        assert_eq!(count, 3);
        assert_eq!(ctx.world.blueprints().len(), 1);
        assert!(ctx.assets.type_revision::<engine_assets::MeshAsset>() >= 1);

        let dir = std::env::temp_dir().join(format!(
            "new_rust_engine_cpu_cook_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cooked = pkg.cook_cells(&ctx.world, &ctx.assets, &dir, 3)?;
        assert_eq!(cooked, 1);
        assert!(dir.join("scene.json").is_file());
        assert!(dir.join("cell_0_0.wcell").is_file());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn scene_project_folder_resolves_local_and_external_assets_and_saves_manifest() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ext_dir = tmp.path().join("shared_kit");
        std::fs::create_dir_all(&ext_dir)?;
        let ext_tex_path = ext_dir.join("albedo_ext.png");
        let local_src_path = ext_dir.join("albedo_copy.png");
        let tiny_png = image::RgbaImage::from_pixel(4, 4, image::Rgba([220, 140, 80, 255]));
        tiny_png.save(&ext_tex_path)?;
        tiny_png.save(&local_src_path)?;

        let proj_dir = tmp.path().join("my_scene");
        let manifest_path = create_new_project(&proj_dir, "My Studio Scene")?;
        let mut reg = SceneRegistry::default();
        register_project_builder(&mut reg)?;
        let mut pkg = reg.open(&manifest_path)?;
        assert_eq!(pkg.builder_name(), "project");

        // 1. Copy one asset locally into <project>/assets/ and link the other externally.
        let local_rel = copy_asset_into_project(&local_src_path, pkg.directory())?;
        let local_id = pkg.add_declared_asset(SceneAssetEntry {
            id: infer_asset_id(&local_rel),
            path: local_rel,
            kind: SceneAssetKind::Texture,
            shading: None,
            srgb: true,
        });
        let ext_norm = normalize_manifest_path(&ext_tex_path, pkg.directory());
        let ext_id = pkg.add_declared_asset(SceneAssetEntry {
            id: infer_asset_id(&ext_tex_path),
            path: ext_norm,
            kind: SceneAssetKind::Texture,
            shading: None,
            srgb: true,
        });
        pkg.add_placement(ScenePlacement {
            name: "LocalCard".into(),
            asset: local_id.clone(),
            position: [0.0, 0.0, 0.0],
            rotation_deg: [0.0; 3],
            scale: [1.0; 3],
            cast_shadow: true,
        });
        pkg.save_manifest()?;

        // 2. Reload from disk and build purely on CPU.
        let reloaded = reg.open(&proj_dir)?;
        assert_eq!(reloaded.declared_assets().len(), 2);
        assert_eq!(reloaded.placements().len(), 1);
        let (ctx, _) = reloaded.build_cpu(tmp.path(), 0, None)?;
        let inv = crate::build_scene_asset_inventory(
            &ctx.world,
            &ctx.assets,
            reloaded.directory(),
            reloaded.declared_assets(),
        );
        let local_row = inv
            .iter()
            .find(|a| a.manifest_asset_id.as_deref() == Some(local_id.as_str()) && a.category == engine_telemetry::AssetCategory::Texture)
            .expect("local texture in inventory");
        let ext_row = inv
            .iter()
            .find(|a| a.manifest_asset_id.as_deref() == Some(ext_id.as_str()) && a.category == engine_telemetry::AssetCategory::Texture)
            .expect("external texture in inventory");
        assert_eq!(local_row.origin, engine_telemetry::AssetOriginKind::Local);
        assert_eq!(ext_row.origin, engine_telemetry::AssetOriginKind::External);
        Ok(())
    }
}
