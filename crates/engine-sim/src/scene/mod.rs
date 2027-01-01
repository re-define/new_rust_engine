//! Scene packages consist of a validated manifest and a registered builder.
//! The application chooses which builders to link. No GPU is needed to inspect or build a package.

mod clock;
mod manifest;
mod project;
mod registry;
#[cfg(test)]
mod tests;

use crate::NpcAgent;
use anyhow::Result;
pub use clock::{AuditShot, CelestialFrame, SceneClock};
use engine_assets::{AssetRegistry, SkeletonAsset};
use engine_core::AssetHandle;
use engine_physics::PhysicsBodySpawn;
use engine_render_api::RenderConfig;
use engine_uaf::{MotionBank, TraitStack};
use engine_world::{ChunkBlueprint, World};
use manifest::ExternalChunk;
pub use project::{
    LoadedProjectAsset, ProjectAssetBindings, SceneAssetEntry, SceneAssetKind, ScenePlacement,
    copy_asset_into_project, create_new_project, infer_asset_id, load_declared_asset,
    normalize_manifest_path, register_project_builder, resolve_asset_path,
};
pub(crate) use project::{canonicalize_base, classify_asset_origin_with_base};
pub use registry::{ScenePackage, SceneRegistry};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

/// Default file for a scene directory. Named variants are opened by explicit path.
pub const SCENE_MANIFEST: &str = "scene.json";

/// Resolve ownership in source coordinates before a row can migrate into a
/// different render tile. Multiple builder submissions form a single catalog.
struct CellBatch {
    external: HashSet<[i32; 3]>,
    authored: BTreeMap<(i32, i32, i32), ChunkBlueprint>,
}

impl CellBatch {
    fn new(external: &[ExternalChunk]) -> Self {
        Self {
            external: external.iter().map(|entry| entry.coord).collect(),
            authored: BTreeMap::new(),
        }
    }

    fn needs(&self, coord: glam::IVec3) -> bool {
        !self.external.contains(&coord.to_array())
    }

    fn add(&mut self, cells: impl IntoIterator<Item = ChunkBlueprint>) {
        for cell in cells {
            let c = cell.coord;
            if self.needs(c) {
                self.authored.insert((c.z, c.x, c.y), cell);
            }
        }
    }

    fn install(self, world: &mut World, assets: &AssetRegistry) -> Result<()> {
        if self.authored.is_empty() {
            return Ok(());
        }
        engine_world::static_scene::install_cells(world, assets, self.authored.into_values())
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
        runtime.install(&mut self.world, &mut self.higen);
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
    /// Skip procedural placement when a render archive or an explicit cell file
    /// owns this source coordinate. Still register the assets referenced by the file.
    pub fn needs_source_cell(&self, coord: glam::IVec3) -> bool {
        self.cells.as_ref().is_some_and(|batch| batch.needs(coord))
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
        self.host.set_locomotion_for_skeleton(skeleton, bank, stack);
    }
}
