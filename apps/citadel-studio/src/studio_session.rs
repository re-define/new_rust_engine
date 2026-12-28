//! Interactive Studio scene-project manager and live asset reference operations.

use crate::packages::{self, StudioScene};
use crate::preview_worker::PreviewWorker;
use anyhow::{Context, Result};
use engine_runtime::EngineRuntime;
use engine_runtime::assets::{AssetRegistry, MeshAsset};
use engine_runtime::inventory::{build_scene_asset_inventory, find_mesh_material};
use engine_runtime::scene::{
    ProjectAssetBindings, SceneAssetEntry, SceneAssetKind, SceneClock, ScenePlacement,
    SceneRegistry, copy_asset_into_project, create_new_project, infer_asset_id,
    load_declared_asset, normalize_manifest_path, spawn_placement, spawn_single_mesh_instance,
};
use engine_runtime::telemetry::{
    SceneProjectEntry, SceneProjectSnapshot, UiCommand, commands as ui_cmd,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

/// Interactive Studio scene-project session owning the active `ScenePackage`, discovered/recent
/// project folders, asset manifest edits, and the async `PreviewWorker`.
pub(super) struct StudioSession {
    registry: SceneRegistry<SceneClock>,
    scenes_root: PathBuf,
    assets_root: PathBuf,
    extra_manifests: Vec<PathBuf>,
    pub(super) active_scene: StudioScene,
    manifest_dirty: bool,
    status_message: Option<String>,
    last_error: Option<String>,
    revision: u64,
    pub(super) preview: PreviewWorker,
}

impl StudioSession {
    pub(super) fn new(
        active_scene: StudioScene,
        scenes_root: PathBuf,
        assets_root: PathBuf,
        assets: Arc<AssetRegistry>,
    ) -> Result<Self> {
        let registry = packages::catalog()?;
        let dag_cache_dir = Some(assets_root.join("baked_dag"));
        let preview = PreviewWorker::spawn(assets, dag_cache_dir)?;
        let mut session = Self {
            registry,
            scenes_root,
            assets_root,
            extra_manifests: Vec::new(),
            active_scene,
            manifest_dirty: false,
            status_message: None,
            last_error: None,
            revision: 0,
            preview,
        };
        session.remember_manifest(session.active_scene.manifest_path().to_path_buf());
        Ok(session)
    }

    fn remember_manifest(&mut self, path: PathBuf) {
        let canon = std::fs::canonicalize(&path).unwrap_or(path);
        if !self.extra_manifests.contains(&canon) {
            self.extra_manifests.push(canon);
        }
    }

    pub(super) fn set_active_scene(
        &mut self,
        scene: StudioScene,
        engine: &mut EngineRuntime,
        status: String,
    ) {
        self.remember_manifest(scene.manifest_path().to_path_buf());
        self.active_scene = scene;
        self.manifest_dirty = false;
        self.status_message = Some(status);
        self.last_error = None;
        self.preview.set_context(
            Arc::clone(&engine.assets),
            Some(self.assets_root.join("baked_dag")),
        );
        self.refresh_snapshot(engine);
    }

    pub(super) fn set_error(&mut self, err: String, engine: &mut EngineRuntime) {
        self.last_error = Some(err);
        self.status_message = None;
        self.refresh_snapshot(engine);
    }

    pub(super) fn refresh_snapshot(&mut self, engine: &mut EngineRuntime) {
        self.revision = self.revision.wrapping_add(1);
        let active_canon = std::fs::canonicalize(self.active_scene.manifest_path())
            .unwrap_or_else(|_| self.active_scene.manifest_path().to_path_buf());

        let mut seen = HashSet::new();
        let mut discovered_scenes = Vec::new();

        let mut push_pkg = |pkg: &StudioScene| {
            let canon = std::fs::canonicalize(pkg.manifest_path())
                .unwrap_or_else(|_| pkg.manifest_path().to_path_buf());
            if !seen.insert(canon.clone()) {
                return;
            }
            discovered_scenes.push(SceneProjectEntry {
                title: pkg.label().to_owned(),
                builder: pkg.builder_name().to_owned(),
                directory: pkg.directory().to_path_buf(),
                manifest_path: pkg.manifest_path().to_path_buf(),
                is_active: canon == active_canon,
            });
        };

        for pkg in self.registry.discover_with_variants(&self.scenes_root) {
            push_pkg(&pkg);
        }
        let extras = self.extra_manifests.clone();
        for path in extras {
            if let Ok(pkg) = self.registry.open(&path) {
                push_pkg(&pkg);
            }
        }
        push_pkg(&self.active_scene);

        let inventory = build_scene_asset_inventory(
            &engine.world,
            &engine.assets,
            self.active_scene.directory(),
            self.active_scene.declared_assets(),
        );

        engine.studio.scene_project = Arc::new(SceneProjectSnapshot {
            revision: self.revision,
            active_title: self.active_scene.label().to_owned(),
            active_builder: self.active_scene.builder_name().to_owned(),
            active_directory: self.active_scene.directory().to_path_buf(),
            scenes_root: self.scenes_root.clone(),
            asset_roots: self.active_scene.asset_roots().to_vec(),
            discovered_scenes,
            assets: Arc::from(inventory),
            manifest_dirty: self.manifest_dirty,
            status_message: self.status_message.clone(),
            last_error: self.last_error.clone(),
        });
    }

    /// Process a custom Studio command. Returns `Some(new_scene)` if a hot scene switch was requested
    /// and validated successfully.
    pub(super) fn handle_command(
        &mut self,
        cmd: UiCommand,
        engine: &mut EngineRuntime,
        cam_eye: [f64; 3],
        cam_target: [f64; 3],
    ) -> Option<StudioScene> {
        let cmd = match cmd.downcast::<ui_cmd::RequestAssetPreview>() {
            Ok(req) => {
                self.preview.request(req.0);
                return None;
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::CloseAssetPreview>() {
            Ok(_) => {
                self.preview.clear();
                return None;
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::RefreshSceneCatalog>() {
            Ok(_) => {
                self.status_message = Some("Scene catalog & asset inventory refreshed".into());
                self.last_error = None;
                self.refresh_snapshot(engine);
                return None;
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::LoadSceneFolder>() {
            Ok(req) => match self.registry.open(&req.0) {
                Ok(pkg) => return Some(pkg),
                Err(e) => {
                    self.set_error(format!("Open scene failed: {e:#}"), engine);
                    return None;
                }
            },
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::CreateSceneProject>() {
            Ok(req) => {
                let res = create_new_project(&req.directory, &req.title)
                    .and_then(|manifest| self.registry.open(manifest));
                match res {
                    Ok(pkg) => return Some(pkg),
                    Err(e) => {
                        self.set_error(format!("Create project failed: {e:#}"), engine);
                        return None;
                    }
                }
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::AddAssetReference>() {
            Ok(req) => {
                if let Err(e) = self.add_asset_reference(engine, req, cam_eye, cam_target) {
                    self.set_error(format!("Add asset failed: {e:#}"), engine);
                }
                return None;
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::AddAssetSearchRoot>() {
            Ok(req) => {
                let norm = normalize_manifest_path(&req.0, self.active_scene.directory());
                if self.active_scene.add_asset_root(norm.clone()) {
                    self.manifest_dirty = true;
                    self.status_message = Some(format!("Mounted asset root: {}", norm.display()));
                } else {
                    self.status_message =
                        Some(format!("Asset root already mounted: {}", norm.display()));
                }
                self.last_error = None;
                self.refresh_snapshot(engine);
                return None;
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::RemoveAssetReference>() {
            Ok(req) => {
                if self.active_scene.remove_declared_asset(&req.0) {
                    if let Some(bindings) = engine.world.resource_mut::<ProjectAssetBindings>() {
                        bindings.entries.remove(&req.0);
                    }
                    self.manifest_dirty = true;
                    self.status_message = Some(format!("Removed asset reference '{}'", req.0));
                    self.last_error = None;
                    self.refresh_snapshot(engine);
                }
                return None;
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::SpawnAssetInstance>() {
            Ok(req) => {
                if let Err(e) = self.spawn_asset_in_front(engine, req, cam_eye, cam_target) {
                    self.set_error(format!("Place asset failed: {e:#}"), engine);
                }
                return None;
            }
            Err(cmd) => cmd,
        };
        if cmd.downcast::<ui_cmd::SaveSceneManifest>().is_ok() {
            match self.active_scene.save_manifest() {
                Ok(()) => {
                    self.manifest_dirty = false;
                    self.status_message = Some(format!(
                        "Saved {}",
                        self.active_scene.manifest_path().display()
                    ));
                    self.last_error = None;
                    self.refresh_snapshot(engine);
                }
                Err(e) => self.set_error(format!("Save scene.json failed: {e:#}"), engine),
            }
        }
        None
    }

    fn placement_position(cam_eye: [f64; 3], cam_target: [f64; 3]) -> [f64; 3] {
        let dx = cam_target[0] - cam_eye[0];
        let dy = cam_target[1] - cam_eye[1];
        let dz = cam_target[2] - cam_eye[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let (nx, ny, nz) = if len > 1e-6 {
            (dx / len, dy / len, dz / len)
        } else {
            (0.0, 0.0, -1.0)
        };
        [
            cam_eye[0] + nx * 4.5,
            (cam_eye[1] + ny * 4.5).max(0.0),
            cam_eye[2] + nz * 4.5,
        ]
    }

    fn add_asset_reference(
        &mut self,
        engine: &mut EngineRuntime,
        req: ui_cmd::AddAssetReference,
        cam_eye: [f64; 3],
        cam_target: [f64; 3],
    ) -> Result<()> {
        let stored_path = if req.copy_into_project {
            copy_asset_into_project(&req.path, self.active_scene.directory())?
        } else {
            normalize_manifest_path(&req.path, self.active_scene.directory())
        };
        let existing_id = self
            .active_scene
            .declared_assets()
            .iter()
            .find(|a| a.path == stored_path)
            .map(|a| a.id.clone());

        let (assigned_id, loaded) = if let Some(existing_id) = existing_id {
            let cached = engine
                .world
                .resource::<ProjectAssetBindings>()
                .and_then(|b| b.entries.get(&existing_id).cloned());
            let loaded = match cached {
                Some(loaded) => loaded,
                None => {
                    let existing_entry = self
                        .active_scene
                        .declared_assets()
                        .iter()
                        .find(|a| a.id == existing_id)
                        .cloned()
                        .context("declared asset missing")?;
                    load_declared_asset(
                        &engine.assets,
                        self.active_scene.directory(),
                        self.active_scene.asset_roots(),
                        &self.assets_root,
                        &existing_entry,
                    )?
                }
            };
            (existing_id, loaded)
        } else {
            let base = infer_asset_id(&stored_path);
            let mut candidate_id = base.clone();
            let mut idx = 1u32;
            while self
                .active_scene
                .declared_assets()
                .iter()
                .any(|a| a.id == candidate_id)
            {
                candidate_id = format!("{base}_{idx}");
                idx += 1;
            }
            let entry = SceneAssetEntry {
                id: candidate_id,
                path: stored_path,
                kind: SceneAssetKind::Auto,
                shading: None,
                srgb: true,
            };
            let loaded = load_declared_asset(
                &engine.assets,
                self.active_scene.directory(),
                self.active_scene.asset_roots(),
                &self.assets_root,
                &entry,
            )?;
            let assigned_id = self.active_scene.add_declared_asset(entry);
            (assigned_id, loaded)
        };
        let mut spawned_count = 0usize;
        if req.spawn_in_scene {
            let pos = Self::placement_position(cam_eye, cam_target);
            let placement = ScenePlacement {
                name: format!("Placed_{assigned_id}"),
                asset: assigned_id.clone(),
                position: pos,
                rotation_deg: [0.0; 3],
                scale: [1.0; 3],
                cast_shadow: true,
            };
            spawned_count =
                spawn_placement(&mut engine.sim.world, &engine.sim.assets, &placement, &loaded)?
                    .len();
            self.active_scene.add_placement(placement);
        }
        if let Some(bindings) = engine.world.resource_mut::<ProjectAssetBindings>() {
            bindings.entries.insert(assigned_id.clone(), loaded);
        } else {
            let mut bindings = ProjectAssetBindings::default();
            bindings.entries.insert(assigned_id.clone(), loaded);
            engine.world.insert_resource(bindings);
        }
        self.manifest_dirty = true;
        let mode_str = if req.copy_into_project {
            "Imported local"
        } else {
            "Linked external"
        };
        self.status_message = Some(if spawned_count > 0 {
            format!("{mode_str} '{assigned_id}' and placed {spawned_count} instance(s)")
        } else {
            format!("{mode_str} '{assigned_id}'")
        });
        self.last_error = None;
        self.refresh_snapshot(engine);
        Ok(())
    }

    fn spawn_asset_in_front(
        &mut self,
        engine: &mut EngineRuntime,
        req: ui_cmd::SpawnAssetInstance,
        cam_eye: [f64; 3],
        cam_target: [f64; 3],
    ) -> Result<()> {
        let pos = Self::placement_position(cam_eye, cam_target);
        if let Some(ref manifest_id) = req.manifest_asset_id {
            let loaded = engine
                .world
                .resource::<ProjectAssetBindings>()
                .and_then(|b| b.entries.get(manifest_id).cloned());
            if let Some(loaded) = loaded {
                let placement = ScenePlacement {
                    name: format!("Placed_{manifest_id}"),
                    asset: manifest_id.clone(),
                    position: pos,
                    rotation_deg: [0.0; 3],
                    scale: [1.0; 3],
                    cast_shadow: true,
                };
                let count = spawn_placement(
                    &mut engine.sim.world,
                    &engine.sim.assets,
                    &placement,
                    &loaded,
                )?
                .len();
                self.active_scene.add_placement(placement);
                self.manifest_dirty = true;
                self.status_message =
                    Some(format!("Placed '{manifest_id}' ({count} instance(s))"));
                self.last_error = None;
                self.refresh_snapshot(engine);
                return Ok(());
            }
        }
        let mat = find_mesh_material(&engine.world, req.asset_id).map(|h| h.id);
        let label = engine
            .assets
            .record::<MeshAsset>(req.asset_id)
            .map(|r| r.key)
            .unwrap_or_else(|| format!("Asset_{:#x}", req.asset_id.0));
        spawn_single_mesh_instance(
            &mut engine.sim.world,
            &engine.sim.assets,
            req.asset_id,
            mat,
            format!("Placed_{label}"),
            pos.into(),
        )?;
        self.status_message = Some(format!("Placed mesh '{label}' in front of camera"));
        self.last_error = None;
        self.refresh_snapshot(engine);
        Ok(())
    }
}
