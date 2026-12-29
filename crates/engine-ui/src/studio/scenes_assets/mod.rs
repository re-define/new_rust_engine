//! Scenes & Assets Manager sidebar tab:
//! - Open any scene project folder or `scene.json` manifest via native OS picker
//! - Create a new folder-based scene project (`scene.json` + `assets/`)
//! - One-click switch between discovered & recent scene folders
//! - Manage Local (project folder) and External (anywhere on disk) asset references
//! - Launch the floating 3D/2D Asset Preview sub-window for any asset used in the loaded scene.

mod sections;

use super::{StudioView, UiCommand};
use engine_telemetry::{
    AssetCategory, AssetOriginKind, ProjectSessionId, SceneProjectSnapshot, TelemetrySnapshot,
};
use gpui::{
    App, ClickEvent, Context, IntoElement, PathPromptOptions, Window, div, prelude::*, px, rgb,
};
use std::{path::PathBuf, sync::Arc};

pub(super) struct Panel {
    category: Option<AssetCategory>,
    origin: Option<AssetOriginKind>,
    used_only: bool,
    scenes_expanded: bool,
}

impl Panel {
    pub(super) fn new() -> Self {
        Self {
            category: None,
            origin: None,
            used_only: false,
            scenes_expanded: true,
        }
    }
}

pub(super) fn origin_color(origin: AssetOriginKind) -> u32 {
    match origin {
        AssetOriginKind::Local => 0x1e5a38,
        AssetOriginKind::External => 0x7a4c14,
        AssetOriginKind::Procedural => 0x2c3648,
    }
}

pub(super) fn category_color(cat: AssetCategory) -> u32 {
    match cat {
        AssetCategory::Mesh => 0x234f7a,
        AssetCategory::Material => 0x5c3478,
        AssetCategory::Texture => 0x1e606b,
        AssetCategory::Skeleton => 0x6b3a3a,
    }
}

impl StudioView {
    // Keep the exact catalog behind the clicked row. Clone metadata only when clicked.
    pub(super) fn preview_click(
        proj: &SceneProjectSnapshot,
        index: usize,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let catalog = Arc::clone(&proj.assets);
        let session = proj.session;
        cx.listener(move |this, _, _, cx| {
            this.open_asset_preview(session, catalog[index].clone(), cx)
        })
    }

    fn prompt_paths(
        options: PathPromptOptions,
        command: impl Fn(PathBuf) -> UiCommand + 'static,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            let paths = match rx.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    eprintln!("[Studio UI] Cannot open file picker: {error:#}");
                    return;
                }
            };
            // The picker may outlive the Studio window.
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    this.command(command(path), cx);
                }
            });
        })
        .detach();
    }

    fn prompt_open_scene_folder(
        session: ProjectSessionId,
        directories: bool,
        cx: &mut Context<Self>,
    ) {
        let prompt = if directories {
            "Select Scene Project Folder (containing scene.json)"
        } else {
            "Select Scene Manifest (.json)"
        };
        Self::prompt_paths(
            PathPromptOptions {
                files: !directories,
                directories,
                multiple: false,
                prompt: Some(prompt.into()),
            },
            move |path| session.load_scene_folder(path),
            cx,
        );
    }

    fn prompt_new_scene_project(
        session: ProjectSessionId,
        scenes_root: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let dir = if scenes_root.is_dir() {
            scenes_root
        } else {
            match std::env::current_dir() {
                Ok(current) => current,
                Err(error) => {
                    eprintln!("[Studio UI] Cannot resolve project directory: {error}");
                    return;
                }
            }
        };
        let rx = cx.prompt_for_new_path(&dir, Some("new_scene_project"));
        cx.spawn(async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    eprintln!("[Studio UI] Cannot open project picker: {error:#}");
                    return;
                }
            };
            let title = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("New Scene Project")
                .to_owned();
            let _ = this.update(cx, |this, cx| {
                this.command(session.create_scene_project(path, title), cx);
            });
        })
        .detach();
    }

    fn prompt_add_asset(
        session: ProjectSessionId,
        copy_into_project: bool,
        cx: &mut Context<Self>,
    ) {
        let prompt = if copy_into_project {
            "Import Asset Into Project Folder (.glb, .gltf, .png, .jpg)"
        } else {
            "Link External Asset Reference (.glb, .gltf, .png, .jpg)"
        };
        Self::prompt_paths(
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some(prompt.into()),
            },
            move |path| session.add_asset_reference(path, copy_into_project),
            cx,
        );
    }

    fn prompt_add_asset_root(session: ProjectSessionId, cx: &mut Context<Self>) {
        Self::prompt_paths(
            PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Mount External Asset Search Folder".into()),
            },
            move |path| session.add_asset_search_root(path),
            cx,
        );
    }

    pub(super) fn render_scenes_assets_panel(
        &self,
        t: &TelemetrySnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(proj) = t.sections.get::<SceneProjectSnapshot>() else {
            return div()
                .p(px(8.0))
                .rounded(px(4.0))
                .bg(rgb(0x0f151f))
                .text_size(px(11.0))
                .text_color(rgb(0x8899ae))
                .child("Waiting for Scene Project & Asset inventory...");
        };

        if let Some(target) = &proj.pending_switch {
            return Self::render_switch_prompt(proj, target, cx);
        }

        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .flex_1()
            .min_h_0()
            .child(self.render_project_card(proj, cx))
            .child(self.render_discovered_scenes_section(proj, cx))
            .child(self.render_scene_assets_section(proj, cx))
    }
}
