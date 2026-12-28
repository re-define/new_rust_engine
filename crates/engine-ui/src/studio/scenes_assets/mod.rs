//! Scenes & Assets Manager sidebar tab:
//! - Open any scene project folder or `scene.json` manifest via native OS picker
//! - Create a new folder-based scene project (`scene.json` + `assets/`)
//! - One-click switch between discovered & recent scene folders
//! - Manage Local (project folder) and External (anywhere on disk) asset references
//! - Launch the floating 3D/2D Asset Preview sub-window for any asset used in the loaded scene.

mod sections;

use super::{StudioView, UiCommand};
use engine_telemetry::{
    AssetCategory, AssetOriginKind, SceneProjectSnapshot, TelemetrySnapshot,
};
use gpui::{Context, IntoElement, PathPromptOptions, div, prelude::*, px, rgb};

pub(super) struct Panel {
    pub(super) category: Option<AssetCategory>,
    pub(super) origin: Option<AssetOriginKind>,
    pub(super) used_only: bool,
    pub(super) scenes_expanded: bool,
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
    pub(super) fn prompt_open_scene_folder(&mut self, directories: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(
                if directories {
                    "Select Scene Project Folder (containing scene.json)"
                } else {
                    "Select Scene Manifest (.json)"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.command(UiCommand::load_scene_folder(path), cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn prompt_new_scene_project(
        &mut self,
        scenes_root: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let dir = if scenes_root.is_dir() {
            scenes_root
        } else {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        };
        let rx = cx.prompt_for_new_path(&dir, Some("new_scene_project"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let title = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("New Scene Project")
                    .to_owned();
                let _ = this.update(cx, |this, cx| {
                    this.command(UiCommand::create_scene_project(path, title), cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn prompt_add_asset(&mut self, copy_into_project: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(
                if copy_into_project {
                    "Import Asset Into Project Folder (.glb, .gltf, .png, .jpg)"
                } else {
                    "Link External Asset Reference (.glb, .gltf, .png, .jpg)"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    for path in paths {
                        this.command(
                            UiCommand::add_asset_reference(path, copy_into_project, true),
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn prompt_add_asset_root(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Mount External Asset Search Folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.command(UiCommand::add_asset_search_root(dir), cx);
                });
            }
        })
        .detach();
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
