//! Interactive Studio scene-project manager and live asset reference operations.

use crate::packages::{self, StudioScene};
use crate::preview_worker::PreviewWorker;
use anyhow::{Context, Result};
use engine_runtime::EngineRuntime;
use engine_runtime::assets::AssetRegistry;
use engine_runtime::inventory::build_scene_asset_inventory;
use engine_runtime::scene::{
    ProjectAssetBindings, SceneAssetEntry, SceneAssetKind, SceneClock, SceneRegistry,
    copy_asset_into_project, create_new_project, infer_asset_id, normalize_manifest_path,
};
use engine_runtime::telemetry::{
    ProjectSessionId, SceneProjectEntry, SceneProjectSnapshot, UiCommand, commands as ui_cmd,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

enum Destination {
    Open(PathBuf),
    Create(ui_cmd::CreateSceneProject),
}

impl Destination {
    fn path(&self) -> &Path {
        match self {
            Self::Open(path) => path,
            Self::Create(req) => &req.directory,
        }
    }
}

enum ProjectAction {
    Handled,
    Message(String),
    Link(ui_cmd::AddAssetReference),
    Unlink(String),
    Switch(Box<StudioScene>),
}

/// Interactive Studio scene-project session owning the active `ScenePackage`, discovered/recent
/// project folders, asset manifest edits, and the async `PreviewWorker`.
pub(super) struct StudioSession {
    registry: SceneRegistry<SceneClock>,
    scenes_root: PathBuf,
    assets_root: PathBuf,
    extra_manifests: Vec<PathBuf>,
    pub(super) active_scene: StudioScene,
    session: ProjectSessionId,
    pending_switch: Option<Destination>,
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
        let preview = PreviewWorker::spawn(assets, assets_root.join("baked_dag"))?;
        let mut session = Self {
            registry,
            scenes_root,
            assets_root,
            extra_manifests: Vec::new(),
            active_scene,
            session: ProjectSessionId(1),
            pending_switch: None,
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
        for path in &self.extra_manifests {
            if let Ok(pkg) = self.registry.open(path) {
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
            session: self.session,
            revision: self.revision,
            active_title: self.active_scene.label().to_owned(),
            active_builder: self.active_scene.builder_name().to_owned(),
            active_directory: self.active_scene.directory().to_path_buf(),
            scenes_root: self.scenes_root.clone(),
            asset_roots: self.active_scene.asset_roots().to_vec(),
            discovered_scenes,
            assets: Arc::from(inventory),
            manifest_dirty: self.manifest_dirty,
            pending_switch: self
                .pending_switch
                .as_ref()
                .map(|target| target.path().to_owned()),
            status_message: self.status_message.clone(),
            last_error: self.last_error.clone(),
        });
    }

    fn save_manifest(&mut self) -> Result<()> {
        self.active_scene
            .save_manifest()
            .context("Save manifest failed")?;
        self.manifest_dirty = false;
        Ok(())
    }

    fn catalog_action(&mut self, cmd: UiCommand) -> Result<ProjectAction> {
        let cmd = match cmd.downcast::<ui_cmd::RefreshSceneCatalog>() {
            Ok(_) => {
                return Ok(ProjectAction::Message(
                    "Scene catalog & asset inventory refreshed".into(),
                ));
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::AddAssetReference>() {
            Ok(req) => return Ok(ProjectAction::Link(req)),
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::RemoveAssetReference>() {
            Ok(req) => return Ok(ProjectAction::Unlink(req.0)),
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::AddAssetSearchRoot>() {
            Ok(req) => {
                let norm = normalize_manifest_path(&req.0, self.active_scene.directory());
                let status = if self.active_scene.add_asset_root(norm.clone()) {
                    self.manifest_dirty = true;
                    "Mounted asset root"
                } else {
                    "Asset root already mounted"
                };
                return Ok(ProjectAction::Message(format!(
                    "{status}: {}",
                    norm.display()
                )));
            }
            Err(cmd) => cmd,
        };
        if cmd.downcast::<ui_cmd::SaveSceneManifest>().is_ok() {
            self.save_manifest()?;
            return Ok(ProjectAction::Message(format!(
                "Saved {}",
                self.active_scene.manifest_path().display()
            )));
        }
        Ok(ProjectAction::Handled)
    }

    /// Validate the command against the originating registry before touching files, bindings or
    /// the preview worker. A refresh can change the catalog many times within one live session.
    fn route(&mut self, cmd: UiCommand) -> Result<ProjectAction> {
        if cmd.project_session() != Some(self.session) {
            if cmd.project_session().is_some()
                && cmd.type_id() != std::any::TypeId::of::<ui_cmd::CloseAssetPreview>()
                && cmd.type_id() != std::any::TypeId::of::<ui_cmd::RequestAssetPreview>()
            {
                eprintln!("[Studio] Rejected command from an earlier project: {cmd:?}");
            }
            return Ok(ProjectAction::Handled);
        }
        let cmd = match cmd.downcast::<ui_cmd::RequestAssetPreview>() {
            Ok(req) => {
                self.preview.request(req.0);
                return Ok(ProjectAction::Handled);
            }
            Err(cmd) => cmd,
        };
        let cmd = match cmd.downcast::<ui_cmd::CloseAssetPreview>() {
            Ok(_) => {
                self.preview.clear();
                return Ok(ProjectAction::Handled);
            }
            Err(cmd) => cmd,
        };

        let target = if self.pending_switch.is_some() {
            let Ok(response) = cmd.downcast::<ui_cmd::ResolveSceneSwitch>() else {
                eprintln!("[Studio] Project edit rejected while a scene switch is pending");
                return Ok(ProjectAction::Handled);
            };
            if response.revision != self.revision {
                return Ok(ProjectAction::Handled);
            }
            match response.choice {
                ui_cmd::SwitchChoice::Cancel => {
                    self.pending_switch = None;
                    return Ok(ProjectAction::Message(
                        "Scene switch cancelled. Changes kept.".into(),
                    ));
                }
                ui_cmd::SwitchChoice::Save => self.save_manifest()?,
                // Retain in-memory edits until set_active_scene commits the switch. A failed
                // open or GPU rollback still needs the modified original scene.
                ui_cmd::SwitchChoice::Discard => {}
            }
            self.pending_switch
                .take()
                .expect("switch awaiting a decision")
        } else {
            let target = match cmd.downcast::<ui_cmd::LoadSceneFolder>() {
                Ok(req) => Destination::Open(req.0),
                Err(cmd) => match cmd.downcast::<ui_cmd::CreateSceneProject>() {
                    Ok(req) => Destination::Create(req),
                    Err(cmd) => return self.catalog_action(cmd),
                },
            };
            if self.manifest_dirty {
                self.pending_switch = Some(target);
                return Ok(ProjectAction::Message(
                    "Unsaved manifest changes. Choose Save, Discard or Cancel in 'ui assets'."
                        .into(),
                ));
            }
            target
        };

        // Save before reading the destination, which can be the very same manifest.
        let path = match target {
            Destination::Open(path) => path,
            Destination::Create(req) => {
                create_new_project(&req.directory, &req.title).context("Create project failed")?
            }
        };
        let next = self.registry.open(path).context("Open scene failed")?;
        // Advance before the rest of this command batch drains. A GPU rollback also
        // constructs a new registry and must invalidate old pickers and preview windows.
        self.session.0 = self.session.0.wrapping_add(1);
        Ok(ProjectAction::Switch(Box::new(next)))
    }

    /// Returns the first accepted scene switch in this batch. Older commands become stale.
    pub(super) fn handle_command(
        &mut self,
        cmd: UiCommand,
        engine: &mut EngineRuntime,
    ) -> Option<StudioScene> {
        let result = match self.route(cmd) {
            Ok(ProjectAction::Handled) => return None,
            Ok(ProjectAction::Switch(scene)) => return Some(*scene),
            Ok(ProjectAction::Message(message)) => Ok(message),
            Ok(ProjectAction::Link(req)) => self
                .add_asset_reference(engine, req)
                .context("Add asset failed"),
            Ok(ProjectAction::Unlink(id)) => {
                let bindings = engine
                    .world
                    .resource_mut::<ProjectAssetBindings>()
                    .expect("scene loader installs project bindings");
                self.active_scene.unlink_asset(bindings, &id).map(|()| {
                    self.manifest_dirty = true;
                    format!("Removed asset reference '{id}'")
                })
            }
            Err(e) => Err(e),
        };
        match result {
            Ok(message) => {
                self.status_message = Some(message);
                self.last_error = None;
                self.refresh_snapshot(engine);
            }
            Err(e) => self.set_error(format!("{e:#}"), engine),
        }
        None
    }

    fn add_asset_reference(
        &mut self,
        engine: &mut EngineRuntime,
        req: ui_cmd::AddAssetReference,
    ) -> Result<String> {
        let stored_path = if req.copy_into_project {
            copy_asset_into_project(&req.path, self.active_scene.directory())?
        } else {
            normalize_manifest_path(&req.path, self.active_scene.directory())
        };
        let entry = SceneAssetEntry {
            id: infer_asset_id(&stored_path),
            path: stored_path,
            kind: SceneAssetKind::Auto,
            shading: None,
            srgb: true,
        };
        let bindings = engine
            .sim
            .world
            .resource_mut::<ProjectAssetBindings>()
            .expect("scene loader installs project bindings");
        let (assigned_id, added) =
            self.active_scene
                .link_asset(bindings, &engine.sim.assets, &self.assets_root, entry)?;
        self.manifest_dirty |= added;
        let mode_str = if !added {
            "Already linked"
        } else if req.copy_into_project {
            "Imported local"
        } else {
            "Linked external"
        };
        Ok(format!("{mode_str} '{assigned_id}'"))
    }
}

#[cfg(test)]
mod tests;
