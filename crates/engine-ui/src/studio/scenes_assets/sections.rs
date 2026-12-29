//! UI section builders for the Scenes & Assets Manager sidebar tab.

use super::{category_color, origin_color};
use crate::studio::StudioView;
use engine_telemetry::{
    AssetCategory, AssetOriginKind, SceneAssetSummary, SceneProjectSnapshot,
    commands::{ResolveSceneSwitch, SwitchChoice},
};
use gpui::{Context, Div, Stateful, div, prelude::*, px, rgb};
use std::path::Path;

const MAX_RENDERED_ASSET_ROWS: usize = 160;

fn action_btn(id: &'static str, label: &'static str, bg: u32) -> Stateful<Div> {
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
}

fn filter_btn(id: &'static str, active: bool, color: u32) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(5.0))
        .py(px(2.0))
        .rounded(px(3.0))
        .text_size(px(10.0))
        .bg(rgb(if active { color } else { 0x192230 }))
}

#[derive(Default)]
struct CatalogCounts {
    categories: [usize; AssetCategory::ALL.len()],
    local: usize,
    external: usize,
    procedural: usize,
    matched: usize,
}

impl CatalogCounts {
    fn record(&mut self, item: &SceneAssetSummary) {
        self.categories[item.category as usize] += 1;
        match item.origin {
            AssetOriginKind::Local => self.local += 1,
            AssetOriginKind::External => self.external += 1,
            AssetOriginKind::Procedural => self.procedural += 1,
        }
    }
}

impl StudioView {
    pub(super) fn render_switch_prompt(
        proj: &SceneProjectSnapshot,
        target: &Path,
        cx: &mut Context<Self>,
    ) -> Div {
        let session = proj.session;
        let revision = proj.revision;
        let mut actions = div().flex().flex_wrap().gap(px(6.));
        for (id, label, choice, color) in [
            ("save-switch", "Save & switch", SwitchChoice::Save, 0x235b45),
            (
                "discard-switch",
                "Discard & switch",
                SwitchChoice::Discard,
                0x733038,
            ),
            ("cancel-switch", "Cancel", SwitchChoice::Cancel, 0x314258),
        ] {
            actions = actions.child(action_btn(id, label, color).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.command(session.command(ResolveSceneSwitch { revision, choice }), cx);
                },
            )));
        }
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(4.))
            .bg(rgb(0x20202a))
            .child(div().text_color(rgb(0xf9c77b)).child(format!(
                "Save changes to “{}” before switching?", proj.active_title
            )))
            .child(format!("Destination: {}", target.display()))
            .child("Discarding leaves the current manifest unchanged on disk. Imported files are kept.")
            .child(actions);
        if let Some(error) = &proj.last_error {
            card = card.child(div().text_color(rgb(0xfecaca)).child(error.clone()));
        }
        card
    }

    pub(super) fn render_project_card(
        &self,
        proj: &SceneProjectSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_dir = proj.active_directory.clone();
        let scenes_root = proj.scenes_root.clone();
        let session = proj.session;

        let project_actions = div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                action_btn("proj-open-dir", "Open Folder", 0x234466).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_open_scene_folder(session, true, cx);
                    },
                )),
            )
            .child(
                action_btn("proj-open-json", "Open JSON", 0x1d354f).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_open_scene_folder(session, false, cx);
                    },
                )),
            )
            .child(
                action_btn("proj-new", "New Project", 0x1f4d3a).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_new_scene_project(session, scenes_root.clone(), cx);
                    },
                )),
            )
            .child(
                action_btn(
                    "proj-save",
                    if proj.manifest_dirty {
                        "Save *"
                    } else {
                        "Save"
                    },
                    if proj.manifest_dirty {
                        0x7c4a12
                    } else {
                        0x1d2736
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.command(session.save_scene_manifest(), cx);
                })),
            )
            .child(
                action_btn("proj-reveal", "Reveal", 0x1d2736).on_click(cx.listener(
                    move |_, _, _, cx| {
                        cx.reveal_path(&active_dir);
                    },
                )),
            )
            .child(
                action_btn("proj-refresh", "Refresh", 0x1d2736).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.command(session.refresh_scene_catalog(), cx);
                    },
                )),
            );

        let dir_label = proj.active_directory.to_string_lossy().replace('\\', "/");

        let mut card = div()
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
            card = card.child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(0x7c95b0))
                    .child(format!("Asset Roots: {roots_str}")),
            );
        }

        if let Some(ref err) = proj.last_error {
            card = card.child(
                div()
                    .p(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(0x451a1a))
                    .text_size(px(10.0))
                    .text_color(rgb(0xfecaca))
                    .child(err.clone()),
            );
        } else if let Some(ref ok) = proj.status_message {
            card = card.child(
                div()
                    .p(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(0x133525))
                    .text_size(px(10.0))
                    .text_color(rgb(0xbbf7d0))
                    .child(ok.clone()),
            );
        }
        card
    }

    pub(super) fn render_discovered_scenes_section(
        &self,
        proj: &SceneProjectSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div()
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
                    .child(format!("SCENE PROJECTS ({})", proj.discovered_scenes.len()))
                    .child(if self.assets_panel.scenes_expanded {
                        "Hide −"
                    } else {
                        "Show +"
                    }),
            );

        if self.assets_panel.scenes_expanded {
            let session = proj.session;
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
                                this.command(session.load_scene_folder(manifest.clone()), cx);
                            }
                        }))
                        .child(div().text_color(rgb(0xe2e8f0)).child(format!(
                            "{}{}",
                            if is_active { "● " } else { "" },
                            entry.title
                        )))
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(rgb(0x8fa8c7))
                                .child(format!("{dir_name} · {}", entry.builder)),
                        ),
                );
            }
            section = section.child(list);
        }
        section
    }

    fn render_asset_filters(&self, counts: &CatalogCounts, cx: &mut Context<Self>) -> (Div, Div) {
        let mut cat_row = div().flex().flex_wrap().gap(px(3.0));
        cat_row = cat_row.child(
            filter_btn("cat-all", self.assets_panel.category.is_none(), 0x2a5a85)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.assets_panel.category = None;
                    cx.notify();
                }))
                .child(format!("All {}", counts.categories.iter().sum::<usize>())),
        );
        for c in AssetCategory::ALL {
            let id = match c {
                AssetCategory::Mesh => "cat-mesh",
                AssetCategory::Material => "cat-mat",
                AssetCategory::Texture => "cat-tex",
                AssetCategory::Skeleton => "cat-skel",
            };
            cat_row = cat_row.child(
                filter_btn(id, self.assets_panel.category == Some(c), category_color(c))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.assets_panel.category = Some(c);
                        cx.notify();
                    }))
                    .child(format!("{} {}", c.badge(), counts.categories[c as usize])),
            );
        }

        let mut origin_row = div().flex().flex_wrap().gap(px(3.0));
        for (id, label, target) in [
            ("orig-all", "All Origins".to_owned(), None),
            (
                "orig-local",
                format!("Local {}", counts.local),
                Some(AssetOriginKind::Local),
            ),
            (
                "orig-ext",
                format!("Ext {}", counts.external),
                Some(AssetOriginKind::External),
            ),
            (
                "orig-proc",
                format!("Proc {}", counts.procedural),
                Some(AssetOriginKind::Procedural),
            ),
        ] {
            origin_row = origin_row.child(
                filter_btn(
                    id,
                    self.assets_panel.origin == target,
                    target.map_or(0x2a5a85, origin_color),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.assets_panel.origin = target;
                    cx.notify();
                }))
                .child(label),
            );
        }
        origin_row = origin_row.child(
            filter_btn("orig-used-only", self.assets_panel.used_only, 0x26547c)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.assets_panel.used_only = !this.assets_panel.used_only;
                    cx.notify();
                }))
                .child("Used Only"),
        );

        (cat_row, origin_row)
    }

    fn asset_row_actions(proj: &SceneProjectSnapshot, idx: usize, cx: &mut Context<Self>) -> Div {
        let item = &proj.assets[idx];
        let mut row_actions = div().flex().items_center().gap(px(3.0)).child(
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
                .on_click(Self::preview_click(proj, idx, cx))
                .child("Preview"),
        );
        if let Some(p) = item.source_path.clone() {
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
        if let Some(mid) = item.manifest_asset_id.clone() {
            let session = proj.session;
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
                        this.command(session.remove_asset_reference(mid.clone()), cx);
                    }))
                    .child("×"),
            );
        }

        row_actions
    }

    fn render_asset_row(
        proj: &SceneProjectSnapshot,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let item = &proj.assets[idx];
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
                            .on_click(Self::preview_click(proj, idx, cx))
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
                    .child(Self::asset_row_actions(proj, idx, cx)),
            );

        if let Some(ref p) = item.display_path {
            card = card.child(
                div()
                    .text_size(px(9.0))
                    .text_color(rgb(if item.file_exists { 0x6d84a1 } else { 0xf87171 }))
                    .child(truncate_tail(p, 46)),
            );
        }
        card
    }

    pub(super) fn render_scene_assets_section(
        &self,
        proj: &SceneProjectSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let session = proj.session;
        let asset_actions = div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                action_btn("asset-link-ext", "+ Link External", 0x6b4314).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_add_asset(session, false, cx);
                    },
                )),
            )
            .child(
                action_btn("asset-import-local", "+ Import Local", 0x1c5736).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_add_asset(session, true, cx);
                    },
                )),
            )
            .child(
                action_btn("asset-mount-root", "+ Mount Root", 0x233349).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_add_asset_root(session, cx);
                    },
                )),
            );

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

        let mut counts = CatalogCounts::default();
        for (index, item) in proj.assets.iter().enumerate() {
            counts.record(item);
            if self
                .assets_panel
                .category
                .is_some_and(|c| item.category != c)
                || self.assets_panel.origin.is_some_and(|o| item.origin != o)
                || (self.assets_panel.used_only && item.usage_count == 0)
            {
                continue;
            }
            if counts.matched < MAX_RENDERED_ASSET_ROWS {
                asset_scroll = asset_scroll.child(Self::render_asset_row(proj, index, cx));
            }
            counts.matched += 1;
        }
        let total_matching = counts.matched;
        let (cat_row, origin_row) = self.render_asset_filters(&counts, cx);
        if total_matching == 0 {
            asset_scroll = asset_scroll.child(
                div()
                    .p(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(0x6c829e))
                    .child("No matching assets. Use '+ Link External' or '+ Import Local' above to add assets."),
            );
        } else if total_matching > MAX_RENDERED_ASSET_ROWS {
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
            .child(asset_scroll)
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
