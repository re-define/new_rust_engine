//! Project metadata card, unsaved-changes switch prompt, and discovered scene projects list.

use super::action_btn;
use crate::studio::{StudioView, widgets};
use engine_telemetry::{
    SceneProjectSnapshot,
    commands::{ResolveSceneSwitch, SwitchChoice},
};
use gpui::{Context, Div, div, prelude::*, px, rgb};
use std::path::Path;

impl StudioView {
    pub(super) fn render_switch_prompt(
        proj: &SceneProjectSnapshot,
        target: &Path,
        cx: &Context<Self>,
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
        let mut card = widgets::card(0x20202a, 10.0)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_color(rgb(0xf9c77b)).child(format!(
                "Save changes to “{}” before switching?",
                proj.active_title
            )))
            .child(format!("Destination: {}", target.display()))
            .child(
                "Discarding leaves the current manifest unchanged on disk. Imported files are kept.",
            )
            .child(actions);
        if let Some(error) = &proj.last_error {
            card = card.child(div().text_color(rgb(0xfecaca)).child(error.clone()));
        }
        card
    }

    fn project_action_bar(proj: &SceneProjectSnapshot, cx: &Context<Self>) -> Div {
        let active_dir = proj.active_directory.clone();
        let scenes_root = proj.scenes_root.clone();
        let session = proj.session;

        div()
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
            )
    }

    pub(super) fn render_project_card(proj: &SceneProjectSnapshot, cx: &Context<Self>) -> Div {
        let dir_label = proj.active_directory.to_string_lossy().replace('\\', "/");

        let mut card = widgets::card(0x0f151f, 6.0)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(widgets::section_heading("SCENE PROJECT FOLDER").text_size(px(11.0)))
                    .child(widgets::badge(
                        proj.active_builder.clone(),
                        0x1f3045,
                        0x9ec8f2,
                    )),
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
            .child(Self::project_action_bar(proj, cx));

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

        if let Some((msg, bg, fg)) = proj
            .last_error
            .as_deref()
            .map(|m| (m, 0x451a1a, 0xfecaca))
            .or_else(|| {
                proj.status_message
                    .as_deref()
                    .map(|m| (m, 0x133525, 0xbbf7d0))
            })
        {
            card = card.child(
                div()
                    .p(px(4.0))
                    .rounded(px(3.0))
                    .bg(rgb(bg))
                    .text_size(px(10.0))
                    .text_color(rgb(fg))
                    .child(msg.to_owned()),
            );
        }
        card
    }

    pub(super) fn render_discovered_scenes_section(
        &self,
        proj: &SceneProjectSnapshot,
        cx: &Context<Self>,
    ) -> Div {
        let mut section = widgets::card(0x0d131d, 6.0)
            .flex()
            .flex_col()
            .gap(px(3.0))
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
}
