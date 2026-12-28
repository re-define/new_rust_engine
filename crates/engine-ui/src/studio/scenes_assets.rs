//! Scenes & Assets Manager sidebar tab:
//! - Open any scene project folder or `scene.json` manifest via native OS picker
//! - Create a new folder-based scene project (`scene.json` + `assets/`)
//! - One-click switch between discovered & recent scene folders
//! - Manage Local (project folder) and External (anywhere on disk) asset references
//! - Launch the floating 3D/2D Asset Preview sub-window for any asset used in the loaded scene.

use super::{StudioView, UiCommand};
use engine_telemetry::{
    AssetCategory, AssetOriginKind, SceneAssetSummary, SceneProjectSnapshot, TelemetrySnapshot,
};
use gpui::{Context, IntoElement, PathPromptOptions, div, prelude::*, px, rgb};

const MAX_RENDERED_ASSET_ROWS: usize = 160;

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
    fn prompt_open_scene_folder(&mut self, directories: bool, cx: &mut Context<Self>) {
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

    fn prompt_new_scene_project(&mut self, scenes_root: std::path::PathBuf, cx: &mut Context<Self>) {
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

    fn prompt_add_asset(&mut self, copy_into_project: bool, cx: &mut Context<Self>) {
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

    fn prompt_add_asset_root(&mut self, cx: &mut Context<Self>) {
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

        let btn = |id: &'static str, label: &'static str, bg: u32| {
            div()
                .id(id)
                .cursor_pointer()
                .rounded(px(3.0))
                .px(px(6.0))
                .py(px(3.0))
                .bg(rgb(bg))
                .hover(|s| s.bg(rgb(0x344e70)))
                .text_size(px(10.5))
                .text_color(rgb(0xe8f1fc))
                .child(label)
        };

        let active_dir = proj.active_directory.clone();
        let scenes_root = proj.scenes_root.clone();

        // 1. Scene Project Header & Folder Operations
        let project_actions = div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                btn("proj-open-dir", "Open Folder", 0x234466).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prompt_open_scene_folder(true, cx);
                    },
                )),
            )
            .child(
                btn("proj-open-json", "Open JSON", 0x1d354f).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prompt_open_scene_folder(false, cx);
                    },
                )),
            )
            .child(
                btn("proj-new", "New Project", 0x1f4d3a).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.prompt_new_scene_project(scenes_root.clone(), cx);
                    },
                )),
            )
            .child(
                btn(
                    "proj-save",
                    if proj.manifest_dirty { "Save *" } else { "Save" },
                    if proj.manifest_dirty {
                        0x7c4a12
                    } else {
                        0x1d2736
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.command(UiCommand::save_scene_manifest(), cx);
                })),
            )
            .child(btn("proj-reveal", "Reveal", 0x1d2736).on_click(cx.listener(
                move |_, _, _, cx| {
                    cx.reveal_path(&active_dir);
                },
            )))
            .child(
                btn("proj-refresh", "Refresh", 0x1d2736).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.command(UiCommand::refresh_scene_catalog(), cx);
                    },
                )),
            );

        let dir_label = proj
            .active_directory
            .to_string_lossy()
            .replace('\\', "/");

        let mut project_card = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(0x0f151f))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(0x7cc4fa))
                            .child("SCENE PROJECT FOLDER"),
                    )
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .text_size(px(10.0))
                            .bg(rgb(0x1f3045))
                            .text_color(rgb(0x9ec8f2))
                            .child(proj.active_builder.clone()),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(0xe8f1fc))
                    .child(proj.active_title.clone()),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(0x889cb5))
                    .child(dir_label),
            )
            .child(project_actions);

        if !proj.asset_roots.is_empty() {
            let roots_str = proj
                .asset_roots
                .iter()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .collect::<Vec<_>>()
                .join(", ");
            project_card = project_card.child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(0x7c95b0))
                    .child(format!("Asset Roots: {roots_str}")),
            );
        }

        if let Some(ref err) = proj.last_error {
            project_card = project_card.child(
                div()
                    .p(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(0x451a1a))
                    .text_size(px(10.0))
                    .text_color(rgb(0xfecaca))
                    .child(err.clone()),
            );
        } else if let Some(ref ok) = proj.status_message {
            project_card = project_card.child(
                div()
                    .p(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(0x133525))
                    .text_size(px(10.0))
                    .text_color(rgb(0xbbf7d0))
                    .child(ok.clone()),
            );
        }

        // 2. Discovered Scene Folders switcher
        let mut scenes_section = div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .p(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(0x0d131d))
            .child(
                div()
                    .id("proj-toggle-list")
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(10.5))
                    .text_color(rgb(0x9fb8d4))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.assets_panel.scenes_expanded = !this.assets_panel.scenes_expanded;
                        cx.notify();
                    }))
                    .child(format!(
                        "SCENE PROJECTS ({})",
                        proj.discovered_scenes.len()
                    ))
                    .child(if self.assets_panel.scenes_expanded {
                        "Hide −"
                    } else {
                        "Show +"
                    }),
            );

        if self.assets_panel.scenes_expanded {
            let mut list = div()
                .id("scene-projects-scroll")
                .flex()
                .flex_col()
                .gap(px(2.0))
                .max_h(px(108.0))
                .overflow_y_scroll();
            for (idx, entry) in proj.discovered_scenes.iter().enumerate() {
                let manifest = entry.manifest_path.clone();
                let is_active = entry.is_active;
                let dir_name = entry
                    .directory
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("scene");
                list = list.child(
                    div()
                        .id(("scene-item", idx))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(5.0))
                        .py(px(3.0))
                        .rounded(px(3.0))
                        .text_size(px(10.5))
                        .bg(rgb(if is_active { 0x204266 } else { 0x141d2b }))
                        .hover(|s| s.bg(rgb(0x274c73)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !is_active {
                                this.command(UiCommand::load_scene_folder(manifest.clone()), cx);
                            }
                        }))
                        .child(
                            div()
                                .text_color(rgb(0xe2e8f0))
                                .child(format!(
                                    "{}{}",
                                    if is_active { "● " } else { "" },
                                    entry.title
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(rgb(0x8fa8c7))
                                .child(format!("{dir_name} · {}", entry.builder)),
                        ),
                );
            }
            scenes_section = scenes_section.child(list);
        }

        // 3. Asset Management & Filter Controls
        let asset_actions = div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                btn("asset-link-ext", "+ Link External", 0x6b4314).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prompt_add_asset(false, cx);
                    },
                )),
            )
            .child(
                btn("asset-import-local", "+ Import Local", 0x1c5736).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prompt_add_asset(true, cx);
                    },
                )),
            )
            .child(
                btn("asset-mount-root", "+ Mount Root", 0x233349).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prompt_add_asset_root(cx);
                    },
                )),
            );

        let cat_count = |c: AssetCategory| {
            proj.assets.iter().filter(|a| a.category == c).count()
        };
        let mut cat_row = div().flex().flex_wrap().gap(px(3.0));
        cat_row = cat_row.child(
            div()
                .id("cat-all")
                .cursor_pointer()
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(3.0))
                .text_size(px(10.0))
                .bg(rgb(if self.assets_panel.category.is_none() {
                    0x2a5a85
                } else {
                    0x192230
                }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.assets_panel.category = None;
                    cx.notify();
                }))
                .child(format!("All {}", proj.assets.len())),
        );
        for c in AssetCategory::ALL {
            let id = match c {
                AssetCategory::Mesh => "cat-mesh",
                AssetCategory::Material => "cat-mat",
                AssetCategory::Texture => "cat-tex",
                AssetCategory::Skeleton => "cat-skel",
            };
            cat_row = cat_row.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .text_size(px(10.0))
                    .bg(rgb(if self.assets_panel.category == Some(c) {
                        category_color(c)
                    } else {
                        0x192230
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.assets_panel.category = Some(c);
                        cx.notify();
                    }))
                    .child(format!("{} {}", c.badge(), cat_count(c))),
            );
        }

        let origin_count = |o: AssetOriginKind| {
            proj.assets.iter().filter(|a| a.origin == o).count()
        };
        let mut origin_row = div().flex().flex_wrap().gap(px(3.0));
        for (id, label, target) in [
            ("orig-all", "All Origins".to_owned(), None),
            (
                "orig-local",
                format!("Local {}", origin_count(AssetOriginKind::Local)),
                Some(AssetOriginKind::Local),
            ),
            (
                "orig-ext",
                format!("Ext {}", origin_count(AssetOriginKind::External)),
                Some(AssetOriginKind::External),
            ),
            (
                "orig-proc",
                format!("Proc {}", origin_count(AssetOriginKind::Procedural)),
                Some(AssetOriginKind::Procedural),
            ),
        ] {
            origin_row = origin_row.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .text_size(px(10.0))
                    .bg(rgb(if self.assets_panel.origin == target {
                        target.map_or(0x2a5a85, origin_color)
                    } else {
                        0x192230
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.assets_panel.origin = target;
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        origin_row = origin_row.child(
            div()
                .id("orig-used-only")
                .cursor_pointer()
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(3.0))
                .text_size(px(10.0))
                .bg(rgb(if self.assets_panel.used_only {
                    0x26547c
                } else {
                    0x192230
                }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.assets_panel.used_only = !this.assets_panel.used_only;
                    cx.notify();
                }))
                .child("Used Only"),
        );

        // 4. Filtered Scene Asset List
        let filtered: Vec<&SceneAssetSummary> = proj
            .assets
            .iter()
            .filter(|a| {
                self.assets_panel
                    .category
                    .is_none_or(|c| a.category == c)
                    && self.assets_panel.origin.is_none_or(|o| a.origin == o)
                    && (!self.assets_panel.used_only || a.usage_count > 0)
            })
            .collect();
        let total_matching = filtered.len();

        let mut asset_scroll = div()
            .id("scene-assets-scroll")
            .flex()
            .flex_col()
            .gap(px(3.0))
            .flex_1()
            .min_h(px(140.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(4.0))
            .bg(rgb(0x0c1118));

        if filtered.is_empty() {
            asset_scroll = asset_scroll.child(
                div()
                    .p(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(0x6c829e))
                    .child("No matching assets. Use '+ Link External' or '+ Import Local' above to add assets."),
            );
        } else {
            for (idx, item) in filtered.into_iter().take(MAX_RENDERED_ASSET_ROWS).enumerate() {
                let item_for_preview = item.clone();
                let item_for_click = item.clone();
                let aid = item.id;
                let manifest_id_place = item.manifest_asset_id.clone();
                let manifest_id_rm = item.manifest_asset_id.clone();
                let reveal_path = item.source_path.clone();

                let mut row_actions = div().flex().items_center().gap(px(3.0));
                row_actions = row_actions.child(
                    div()
                        .id(("asset-pv", idx))
                        .cursor_pointer()
                        .px(px(5.0))
                        .py(px(1.5))
                        .rounded(px(3.0))
                        .text_size(px(9.5))
                        .bg(rgb(0x255078))
                        .hover(|s| s.bg(rgb(0x326a9e)))
                        .text_color(rgb(0xf1f5f9))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_asset_preview(item_for_preview.clone(), cx);
                        }))
                        .child("Preview"),
                );
                if item.category == AssetCategory::Mesh || manifest_id_place.is_some() {
                    row_actions = row_actions.child(
                        div()
                            .id(("asset-place", idx))
                            .cursor_pointer()
                            .px(px(5.0))
                            .py(px(1.5))
                            .rounded(px(3.0))
                            .text_size(px(9.5))
                            .bg(rgb(0x1f4d36))
                            .hover(|s| s.bg(rgb(0x2a694a)))
                            .text_color(rgb(0xdcfce7))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.command(
                                    UiCommand::spawn_asset_instance(aid, manifest_id_place.clone()),
                                    cx,
                                );
                            }))
                            .child("Place"),
                    );
                }
                if let Some(p) = reveal_path {
                    row_actions = row_actions.child(
                        div()
                            .id(("asset-dir", idx))
                            .cursor_pointer()
                            .px(px(4.0))
                            .py(px(1.5))
                            .rounded(px(3.0))
                            .text_size(px(9.5))
                            .bg(rgb(0x222c3d))
                            .hover(|s| s.bg(rgb(0x334157)))
                            .text_color(rgb(0xcbd5e1))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.reveal_path(&p);
                            }))
                            .child("Dir"),
                    );
                }
                if let Some(mid) = manifest_id_rm {
                    row_actions = row_actions.child(
                        div()
                            .id(("asset-rm", idx))
                            .cursor_pointer()
                            .px(px(4.0))
                            .py(px(1.5))
                            .rounded(px(3.0))
                            .text_size(px(9.5))
                            .bg(rgb(0x542026))
                            .hover(|s| s.bg(rgb(0x752c35)))
                            .text_color(rgb(0xfecaca))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.command(UiCommand::remove_asset_reference(mid.clone()), cx);
                            }))
                            .child("×"),
                    );
                }

                let mut card = div()
                    .id(("asset-row", item.id.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(5.0))
                    .rounded(px(3.0))
                    .bg(rgb(0x141c28))
                    .hover(|s| s.bg(rgb(0x1a2536)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id(("asset-title", idx))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_asset_preview(item_for_click.clone(), cx);
                                    }))
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .py(px(1.0))
                                            .rounded(px(2.0))
                                            .text_size(px(9.0))
                                            .bg(rgb(category_color(item.category)))
                                            .text_color(rgb(0xf1f5f9))
                                            .child(item.category.badge()),
                                    )
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .py(px(1.0))
                                            .rounded(px(2.0))
                                            .text_size(px(9.0))
                                            .bg(rgb(origin_color(item.origin)))
                                            .text_color(rgb(0xf1f5f9))
                                            .child(item.origin.badge()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(rgb(0xe2e8f0))
                                            .child(truncate_label(&item.display_name, 22)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgb(0x7cc4fa))
                                    .child(format!("{}x", item.usage_count)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgb(0x8ea3bd))
                                    .child(truncate_label(&item.detail_line, 30)),
                            )
                            .child(row_actions),
                    );

                if let Some(ref p) = item.display_path {
                    card = card.child(
                        div()
                            .text_size(px(9.0))
                            .text_color(rgb(if item.file_exists {
                                0x6d84a1
                            } else {
                                0xf87171
                            }))
                            .child(truncate_tail(p, 46)),
                    );
                }
                asset_scroll = asset_scroll.child(card);
            }
            if total_matching > MAX_RENDERED_ASSET_ROWS {
                asset_scroll = asset_scroll.child(
                    div()
                        .p(px(4.0))
                        .text_size(px(10.0))
                        .text_color(rgb(0x7c93b0))
                        .child(format!(
                            "Showing {MAX_RENDERED_ASSET_ROWS} of {total_matching} assets (use category/origin filters to narrow)"
                        )),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .flex_1()
            .min_h_0()
            .child(project_card)
            .child(scenes_section)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(0x7cc4fa))
                                    .child(format!("SCENE ASSETS ({total_matching})")),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgb(0x7c93b0))
                                    .child("Click Preview for 3D/2D sub-window"),
                            ),
                    )
                    .child(asset_actions)
                    .child(cat_row)
                    .child(origin_row)
                    .child(asset_scroll),
            )
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn truncate_tail(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_owned()
    } else {
        let tail: String = s
            .chars()
            .skip(count - max_chars.saturating_sub(1))
            .collect();
        format!("…{tail}")
    }
}
