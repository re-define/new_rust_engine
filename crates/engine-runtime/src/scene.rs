//! Scene packages consist of a validated manifest and a registered builder.
//! The application chooses which builders to link. No GPU is needed to inspect a package.
use crate::{
    EngineConfig, EngineRuntime, NpcAgent,
    camera::CameraPath,
    runtime::{RespawnPolicy, RotationMotor},
};
use anyhow::{Context, Result, ensure};
use engine_assets::{AssetRegistry, SkeletonAsset};
use engine_core::{AssetHandle, EntityId};
use engine_physics::PhysicsBodySpawn;
use engine_render_core::RenderConfig;
use engine_uaf::{MotionBank, TraitStack};
use engine_world::{StreamingConfig, World};
use glam::{DVec3, Vec3};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Content creation API. Render, physics and job threads stay private to the runtime.
pub struct SceneBuilder<'a> {
    runtime: &'a mut EngineRuntime,
    directory: &'a Path,
    cooked_blocks: bool,
}

impl SceneBuilder<'_> {
    pub fn directory(&self) -> &Path {
        self.directory
    }
    pub fn world(&mut self) -> &mut World {
        &mut self.runtime.world
    }
    pub fn assets(&self) -> Arc<AssetRegistry> {
        Arc::clone(&self.runtime.assets)
    }
    /// Route eligible static visuals to Render ECS and publish gameplay cells to World ECS.
    pub fn publish_cells(
        &mut self,
        cells: impl IntoIterator<Item = engine_world::ChunkBlueprint>,
    ) -> Result<()> {
        // Scene builders still register their source assets and runtime actors.
        // The package supplies both static blocks and the remaining cell payloads.
        if self.cooked_blocks {
            return Ok(());
        }
        engine_render_core::static_scene::install_cells(
            &mut self.runtime.world,
            &self.runtime.assets,
            cells,
        )
    }
    pub fn render_config(&mut self) -> &mut RenderConfig {
        &mut self.runtime.render_config
    }
    pub fn select(&mut self, entity: EntityId) {
        self.runtime.selected_entity = Some(entity);
    }
    pub fn register_physics_body(&mut self, body: PhysicsBodySpawn) {
        self.runtime.register_physics_body(body);
    }
    pub fn register_trigger_zone(&mut self, id: EntityId, impulse: Vec3) {
        self.runtime.register_trigger_zone(id, impulse);
    }
    pub fn add_motor(&mut self, motor: RotationMotor) {
        self.runtime.world.insert_component(motor.entity, motor);
    }
    pub fn set_respawn_policy(&mut self, policy: RespawnPolicy) {
        self.runtime.respawn_policy = Some(policy);
    }
    /// Register named world tasks with dependencies on engine systems.
    pub fn world_graph(&mut self) -> &mut crate::WorldSystemGraph {
        &mut self.runtime.world_graph
    }
    pub fn systems(&mut self) -> &mut engine_world::Schedule {
        &mut self.runtime.systems
    }
    pub fn set_simulation_origins(&mut self, origins: &[glam::DVec3]) -> anyhow::Result<()> {
        self.runtime.world.set_simulation_origins(origins)
    }
    pub fn add_agent(&mut self, npc: NpcAgent) {
        self.runtime.add_agent(npc);
    }
    /// Optional skeleton-specific bank and graph. Other rigs keep using the scene default.
    pub fn set_locomotion_for_skeleton(
        &mut self,
        skeleton: AssetHandle<SkeletonAsset>,
        bank: Arc<MotionBank>,
        stack: TraitStack,
    ) {
        self.runtime
            .locomotion_sets
            .insert(skeleton.id, (bank, stack));
    }

    pub fn set_locomotion(
        &mut self,
        bank: Arc<MotionBank>,
        skeleton: Option<AssetHandle<SkeletonAsset>>,
        stack: TraitStack,
    ) {
        self.runtime.motion_bank = Some(bank);
        self.runtime.shared_skeleton = skeleton;
        self.runtime.uaf_stack = stack;
    }
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalChunk {
    coord: [i32; 2],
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
}

/// S belongs to the host and may hold per-scene state such as a lighting rig.
pub struct ScenePackage<S> {
    directory: PathBuf,
    manifest: Manifest,
    build: Build<S>,
    adjust_eye: fn(DVec3) -> DVec3,
}

impl<S> ScenePackage<S> {
    pub fn directory(&self) -> &Path {
        &self.directory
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

    pub fn sample_camera(&self, progress: f32) -> (DVec3, DVec3) {
        let (eye, target) = self.camera().sample(progress);
        ((self.adjust_eye)(eye), target)
    }

    /// Export the current registered sources, never the simulated live rows.
    /// Publish the manifest last so an incomplete cook cannot be discovered.
    pub fn cook_cells(mut self, runtime: &EngineRuntime, out: &Path, npcs: usize) -> Result<usize> {
        let world = &runtime.world;
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(out)
            .with_context(|| format!("create new package {}", out.display()))?;
        self.manifest.chunks.clear();
        let catalog = PathBuf::from("static.rpack");
        self.manifest.render_blocks = engine_render_core::static_scene::archive::cook(
            world,
            &runtime.assets,
            &out.join(&catalog),
        )?
        .then_some(catalog);
        self.manifest.npcs = npcs;
        let mut cells: Vec<_> = world.blueprints().iter().collect();
        cells.sort_unstable_by_key(|(c, _)| (c.z, c.x));
        for (&coord, source) in cells {
            ensure!(coord.y == 0, "cannot cook a non-horizontal partition");
            let file = PathBuf::from(format!("cell_{}_{}.wcell", coord.x, coord.z));
            let bp = source.blueprint(coord)?;
            let dst = std::fs::File::create_new(out.join(&file))?;
            bp.write_binary(std::io::BufWriter::new(dst))?;
            self.manifest.chunks.push(ExternalChunk {
                coord: [coord.x, coord.z],
                file,
            });
        }
        self.manifest.validate()?;
        let mut manifest = std::fs::File::create_new(out.join("scene.json"))?;
        serde_json::to_writer_pretty(&mut manifest, &self.manifest)?;
        Ok(self.manifest.chunks.len())
    }

    /// Each load gets a fresh world. A failed build drops the incomplete runtime.
    pub fn load(
        &self,
        mut config: EngineConfig,
        assets: &Path,
        npcs: usize,
        create: impl FnOnce(EngineConfig) -> Result<EngineRuntime>,
    ) -> Result<(EngineRuntime, S)> {
        config.streaming = self.manifest.streaming;
        let mut runtime = create(config)?;
        let state = (self.build)(
            &mut SceneBuilder {
                runtime: &mut runtime,
                directory: &self.directory,
                cooked_blocks: self.manifest.render_blocks.is_some(),
            },
            assets,
            npcs,
        )
        .with_context(|| format!("building scene {}", self.label()))?;
        if let Some(file) = &self.manifest.render_blocks {
            engine_render_core::static_scene::archive::install(
                &mut runtime.world,
                &runtime.assets,
                &runtime.io,
                self.directory.join(file),
            )?;
        }
        for chunk in &self.manifest.chunks {
            let [x, z] = chunk.coord;
            runtime
                .world
                .register_chunk_file(glam::IVec3::new(x, 0, z), self.directory.join(&chunk.file));
        }
        runtime
            .validate_systems()
            .with_context(|| format!("compiling scene {}", self.label()))?;
        Ok((runtime, state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_manifests_before_creating_a_world() -> Result<()> {
        let mut r = SceneRegistry::default();
        let no_op: Build<()> = |_, _, _| Ok(());
        r.register("example", no_op, |eye| eye)?;
        assert!(r.register("example", no_op, |eye| eye).is_err());
        let spec = serde_json::json!({
            "version":1,"title":"Test","builder":"example","npcs":0,
            "streaming":{"active_radius_m":50},
            "camera":{"tour_seconds":1,"fly_speed":2,"fov_y_degrees":60,"near":0.1,"keys":[
                {"t":0,"eye":[0,0,1],"target":[0,0,0]},
                {"t":1,"eye":[1,0,1],"target":[1,0,0]}]}
        });
        let parse = |v: &serde_json::Value| r.parse(&v.to_string(), Path::new("test/scene.json"));
        let p = parse(&spec)?;
        assert_eq!(p.directory(), Path::new("test"));
        assert_eq!(p.manifest.streaming.active_radius_m, 50.0);
        assert_eq!(p.sample_camera(0.5).0, DVec3::new(0.5, 0.0, 1.0));
        for (key, value) in [
            ("/builder", serde_json::json!("missing")),
            ("/version", serde_json::json!(2)),
            ("/streaming", serde_json::json!({"max_spawns_per_frame":0})),
            ("/streaming/active_radius_m", serde_json::json!(4000)),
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
}
