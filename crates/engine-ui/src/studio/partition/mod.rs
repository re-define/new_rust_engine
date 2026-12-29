//! World partition panel. The inspector follows the published selection.
//! Only existing cells create elements, even for widely separated regions.

mod inspector;
mod map;

use super::{StudioView, UiCommand};
use engine_telemetry::TelemetrySnapshot;
use gpui::{Context, Div, IntoElement, div, prelude::*, px, rgb};

#[derive(Default)]
pub(super) struct Panel {
    mode: ChunkViewMode,
    filter: Option<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ChunkViewMode {
    #[default]
    Map,
    List,
}

fn residency_label(r: u8) -> &'static str {
    match r {
        2 => "Activated",
        1 => "Loaded",
        _ => "Unloaded",
    }
}

fn residency_color(r: u8) -> u32 {
    match r {
        2 => 0x22c55e,
        1 => 0x38bdf8,
        _ => 0x1e293b,
    }
}

fn residency_bg_dim(r: u8) -> u32 {
    match r {
        2 => 0x143322,
        1 => 0x132b3a,
        _ => 0x181f2a,
    }
}

impl StudioView {
    fn partition_filter_row(&self, t: &TelemetrySnapshot, cx: &Context<Self>) -> Div {
        let filter_btn =
            |id_str: &'static str, label: String, active: bool, accent: u32, target: Option<u8>| {
                div()
                    .id(id_str)
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .text_size(px(11.0))
                    .bg(if active { rgb(accent) } else { rgb(0x1b2330) })
                    .text_color(if active { rgb(0x0b0f15) } else { rgb(0xc6d4e6) })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.partition.filter = target;
                        cx.notify();
                    }))
                    .child(label)
            };

        div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(filter_btn(
                "flt-all",
                format!("All {}", t.chunks.len()),
                self.partition.filter.is_none(),
                0x7cc4fa,
                None,
            ))
            .child(filter_btn(
                "flt-act",
                format!("Act {}", t.activated_chunks),
                self.partition.filter == Some(2),
                residency_color(2),
                Some(2),
            ))
            .child(filter_btn(
                "flt-load",
                format!("Load {}", t.loaded_chunks),
                self.partition.filter == Some(1),
                residency_color(1),
                Some(1),
            ))
            .child(filter_btn(
                "flt-unl",
                format!("Unl {}", t.unloaded_chunks),
                self.partition.filter == Some(0),
                0x64748b,
                Some(0),
            ))
            .child(
                div()
                    .id("btn-inspect-persist")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .text_size(px(11.0))
                    .bg(
                        if t.inspected_chunk.as_ref().is_some_and(|i| i.is_persistent) {
                            rgb(0xa855f7)
                        } else {
                            rgb(0x281c3a)
                        },
                    )
                    .text_color(rgb(0xf3e8ff))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.command(UiCommand::inspect_persistent_layer(), cx)
                    }))
                    .child(format!("Persist {}", t.persistent_entities)),
            )
    }

    fn partition_view_toggle(&self, t: &TelemetrySnapshot, cx: &Context<Self>) -> Div {
        let mode_btn = |id: &'static str, label: &'static str, target: ChunkViewMode| {
            div()
                .id(id)
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(3.0))
                .text_size(px(11.0))
                .bg(if self.partition.mode == target {
                    rgb(0x234466)
                } else {
                    rgb(0x1a222e)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.partition.mode = target;
                    cx.notify();
                }))
                .child(label)
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(0x9fb2c8))
                    .child(format!(
                        "Cam Chunk ({},{}) · {:.0}m/cell",
                        t.camera_chunk[0], t.camera_chunk[1], t.chunk_size_m
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(mode_btn("mode-map", "2D Map", ChunkViewMode::Map))
                    .child(mode_btn("mode-list", "List", ChunkViewMode::List)),
            )
    }

    pub(super) fn render_chunk_visualizer(
        &self,
        t: &TelemetrySnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = t
            .inspected_chunk
            .as_ref()
            .filter(|i| !i.is_persistent)
            .map(|i| i.coord);
        let grid_or_list = match self.partition.mode {
            ChunkViewMode::Map => self.chunk_map(t, selected, cx).into_any_element(),
            ChunkViewMode::List => self.chunk_list(t, selected, cx).into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .flex_1()
            .min_h_0()
            .child(self.partition_filter_row(t, cx))
            .child(self.partition_view_toggle(t, cx))
            .child(grid_or_list)
            .child(Self::chunk_inspector(t, cx))
    }
}
