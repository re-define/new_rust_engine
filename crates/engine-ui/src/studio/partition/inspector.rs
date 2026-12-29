//! Inspected chunk entity listing and selected entity detail + asset preview triggers.

use super::{residency_color, residency_label};
use crate::studio::{StudioView, UiCommand, widgets};
use engine_telemetry::{
    AssetCategory, ChunkEntityEntry, ChunkInspectorSnapshot, SceneProjectSnapshot,
    SelectedEntityAssets, TelemetrySnapshot,
};
use gpui::{Context, Div, IntoElement, Stateful, div, prelude::*, px, rgb};

impl StudioView {
    fn inspected_chunk_header(insp: &ChunkInspectorSnapshot, cx: &Context<Self>) -> Div {
        let title = if insp.is_persistent {
            "Persistent Layer".to_owned()
        } else {
            format!("Chunk ({}, {})", insp.coord[0], insp.coord[1])
        };
        let badge_col = if insp.is_persistent {
            0xa855f7
        } else {
            residency_color(insp.residency)
        };
        let badge_txt = if insp.is_persistent {
            "Persistent"
        } else {
            residency_label(insp.residency)
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .pt(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(0xe2e8f0))
                            .child(title),
                    )
                    .child(widgets::badge(badge_txt, badge_col, 0x0b0f15)),
            )
            .child(
                div()
                    .id("btn-close-chunk")
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .text_size(px(11.0))
                    .bg(rgb(0x283140))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.command(UiCommand::inspect_chunk(None), cx)
                    }))
                    .child("×"),
            )
    }

    fn entity_row(ent: &ChunkEntityEntry, is_selected: bool, cx: &Context<Self>) -> Stateful<Div> {
        let id = ent.id;
        div()
            .id(("ent", ent.id.to_u64()))
            .flex()
            .flex_col()
            .px(px(5.0))
            .py(px(3.0))
            .rounded(px(3.0))
            .bg(if is_selected {
                rgb(0x1f3a5a)
            } else {
                rgb(0x141c27)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.command(UiCommand::select_entity(Some(id)), cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.0))
                    .child(
                        div()
                            .text_color(rgb(0xe2e8f0))
                            .child(format!("#{} {}", ent.id.index, ent.name)),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(if ent.is_light {
                                rgb(0xfbbf24)
                            } else if ent.has_physics {
                                rgb(0x4ade80)
                            } else {
                                rgb(0x7cc4fa)
                            })
                            .child(ent.tags_summary.clone()),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(0x8395ab))
                    .child(format!(
                        "pos ({:.1}, {:.1}, {:.1})",
                        ent.world_pos[0], ent.world_pos[1], ent.world_pos[2]
                    )),
            )
    }

    pub(super) fn chunk_inspector(t: &TelemetrySnapshot, cx: &Context<Self>) -> impl IntoElement {
        let mut inspector_panel = div().flex().flex_col().gap(px(4.0)).flex_1().min_h_0();
        if let Some(ref insp) = t.inspected_chunk {
            let meta_row = div()
                .text_size(px(11.0))
                .text_color(rgb(0x9fb2c8))
                .child(format!(
                    "Entities: {} (showing {}) · 64KiB Blocks: {}",
                    insp.total_entities,
                    insp.entities.len(),
                    insp.block_count
                ));
            let mut ent_scroll = widgets::scroll_well("chunk-entities-scroll", 2.0)
                .flex_1()
                .min_h(px(120.0));
            if insp.entities.is_empty() {
                ent_scroll = ent_scroll.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(0x64748b))
                        .child("Chunk unloaded or empty (0 resident entities)."),
                );
            } else {
                for ent in &insp.entities {
                    ent_scroll = ent_scroll.child(Self::entity_row(
                        ent,
                        t.selected_entity == Some(ent.id),
                        cx,
                    ));
                }
            }
            inspector_panel = inspector_panel
                .child(Self::inspected_chunk_header(insp, cx))
                .child(meta_row)
                .child(ent_scroll);
        } else {
            inspector_panel = inspector_panel.child(
                widgets::card(0x0c1118, 6.0)
                    .text_size(px(11.0))
                    .text_color(rgb(0x8899ae))
                    .child("Click any chunk tile above (or Persistent) to inspect all entities & 64KiB blocks inside it."),
            );
        }

        if t.selected_entity.is_some() && !t.selected_details.is_empty() {
            inspector_panel = inspector_panel.child(Self::selected_detail(t, cx));
        }
        inspector_panel
    }

    fn selected_detail(t: &TelemetrySnapshot, cx: &Context<Self>) -> Div {
        let mut detail_box = widgets::card(0x101926, 6.0)
            .flex()
            .flex_col()
            .gap(px(1.0))
            .border_1()
            .border_color(rgb(0x27476e))
            .text_size(px(10.5))
            .text_color(rgb(0xd6e4f5));
        for line in &t.selected_details {
            detail_box = detail_box.child(line.clone());
        }
        if let (Some(selected), Some(project)) = (
            t.sections.get::<SelectedEntityAssets>(),
            t.sections.get::<SceneProjectSnapshot>(),
        ) {
            let mut buttons = div().flex().gap(px(4.0)).mt(px(3.0));
            let mut visible = false;
            for (target, category, id, label, bg, hover) in [
                (
                    selected.mesh,
                    AssetCategory::Mesh,
                    "ent-preview-mesh",
                    "Preview Mesh",
                    0x255078,
                    0x326a9e,
                ),
                (
                    selected.material,
                    AssetCategory::Material,
                    "ent-preview-mat",
                    "Preview Material",
                    0x5c3478,
                    0x744496,
                ),
            ] {
                let Some(index) = target.and_then(|asset_id| {
                    project
                        .assets
                        .iter()
                        .position(|a| a.id == asset_id && a.category == category)
                }) else {
                    continue;
                };
                visible = true;
                buttons = buttons.child(
                    widgets::hover_chip(id, label, bg, hover)
                        .px(px(6.0))
                        .py(px(2.0))
                        .text_size(px(10.0))
                        .text_color(rgb(0xf1f5f9))
                        .on_click(Self::preview_click(project, index, cx)),
                );
            }
            if visible {
                detail_box = detail_box.child(buttons);
            }
        }
        detail_box
    }
}
