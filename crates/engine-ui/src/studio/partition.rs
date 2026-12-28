//! World partition panel. The inspector follows the published selection.
//! Only existing cells create elements, even for widely separated regions.
use super::{StudioView, UiCommand};
use engine_telemetry::{
    AssetCategory, ChunkSummaryItem, SceneProjectSnapshot, SelectedEntityAssets, TelemetrySnapshot,
};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};

#[derive(Default)]
pub(super) struct Panel {
    mode: ChunkViewMode,
    filter: Option<u8>,
}

fn chunk_id([x, z]: [i32; 2]) -> u64 {
    (u64::from(x as u32) << 32) | u64::from(z as u32)
}

struct MapLayout {
    min: [i32; 2],
    pitch: f32,
    side: f32,
    extent: [f32; 2],
}

impl MapLayout {
    fn new(chunks: &[ChunkSummaryItem]) -> Option<Self> {
        let mut min = chunks.first()?.coord;
        let mut max = min;
        for chunk in chunks {
            for axis in 0..2 {
                min[axis] = min[axis].min(chunk.coord[axis]);
                max[axis] = max[axis].max(chunk.coord[axis]);
            }
        }
        // Avoid signed overflow even for two chunks on opposite world edges.
        let span = [
            max[0].abs_diff(min[0]) as f32,
            max[1].abs_diff(min[1]) as f32,
        ];
        let pitch = (324. / (1. + span[0].max(span[1]))).min(23.);
        let side = (pitch - 1.).max(pitch * 0.8).max(1.);
        let extent = span.map(|s| s * pitch + side);
        Some(Self {
            min,
            pitch,
            side,
            extent,
        })
    }

    fn position(&self, [x, z]: [i32; 2]) -> [f32; 2] {
        [x.abs_diff(self.min[0]), z.abs_diff(self.min[1])].map(|i| i as f32 * self.pitch)
    }
}

fn listed_chunks(chunks: &[ChunkSummaryItem], filter: Option<u8>) -> Vec<ChunkSummaryItem> {
    const LIMIT: usize = 120;
    let mut rows: Vec<_> = chunks
        .iter()
        .filter(|c| filter.map_or(c.residency > 0, |f| c.residency == f))
        .copied()
        .collect();
    let key = |c: &ChunkSummaryItem| (std::cmp::Reverse((c.residency, c.entity_count)), c.coord);
    if rows.len() > LIMIT {
        rows.select_nth_unstable_by_key(LIMIT, key);
        rows.truncate(LIMIT);
    }
    rows.sort_unstable_by_key(key);
    rows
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
    pub(super) fn render_chunk_visualizer(
        &self,
        t: &TelemetrySnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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

        let filter_row = div()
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
            );

        let view_toggle = div()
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
                    .child(
                        div()
                            .id("mode-map")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .text_size(px(11.0))
                            .bg(if self.partition.mode == ChunkViewMode::Map {
                                rgb(0x234466)
                            } else {
                                rgb(0x1a222e)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.partition.mode = ChunkViewMode::Map;
                                cx.notify();
                            }))
                            .child("2D Map"),
                    )
                    .child(
                        div()
                            .id("mode-list")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .text_size(px(11.0))
                            .bg(if self.partition.mode == ChunkViewMode::List {
                                rgb(0x234466)
                            } else {
                                rgb(0x1a222e)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.partition.mode = ChunkViewMode::List;
                                cx.notify();
                            }))
                            .child("List"),
                    ),
            );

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
            .child(filter_row)
            .child(view_toggle)
            .child(grid_or_list)
            .child(self.inspector(t, cx))
    }

    fn chunk_map(
        &self,
        t: &TelemetrySnapshot,
        selected: Option<[i32; 2]>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(layout) = MapLayout::new(&t.chunks) else {
            return div()
                .text_size(px(11.))
                .text_color(rgb(0x64748b))
                .child("Waiting for World Partition streaming snapshot...");
        };
        let mut grid = div()
            .relative()
            .w(px(layout.extent[0]))
            .h(px(layout.extent[1]));
        for cell in t.chunks.iter() {
            let coord = cell.coord;
            let [x, z] = layout.position(coord);
            let color = if self.partition.filter.is_none_or(|f| cell.residency == f) {
                residency_color(cell.residency)
            } else {
                0x111722
            };
            let mut tile = div()
                .id(("ck", chunk_id(coord)))
                .absolute()
                .left(px(x))
                .top(px(z))
                .w(px(layout.side))
                .h(px(layout.side))
                .bg(rgb(color))
                .rounded(px(1.5))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.command(UiCommand::inspect_chunk(Some(coord)), cx);
                }));
            if selected == Some(coord) {
                tile = tile.border_2().border_color(rgb(0xfef08a));
            } else if t.camera_chunk == coord {
                tile = tile.border_2().border_color(rgb(0xffffff));
            }
            grid = grid.child(tile);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .justify_center()
                    .p(px(4.))
                    .rounded(px(4.))
                    .bg(rgb(0x0c1118))
                    .child(grid),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(rgb(0x8899ae))
                    .child("Click a tile to inspect it. White is the camera, yellow is selected."),
            )
    }

    fn chunk_list(
        &self,
        t: &TelemetrySnapshot,
        selected: Option<[i32; 2]>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut list_box = div()
            .id("chunk-list-scroll")
            .flex()
            .flex_col()
            .gap(px(2.0))
            .h(px(210.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(4.0))
            .bg(rgb(0x0c1118));
        for c in listed_chunks(&t.chunks, self.partition.filter) {
            let is_sel = selected == Some(c.coord);
            let coord = c.coord;
            list_box = list_box.child(
                div()
                    .id(("ckrow", chunk_id(coord)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(3.0))
                    .text_size(px(11.0))
                    .bg(if is_sel {
                        rgb(0x234466)
                    } else {
                        rgb(residency_bg_dim(c.residency))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.command(UiCommand::inspect_chunk(Some(coord)), cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded(px(2.0))
                                    .bg(rgb(residency_color(c.residency))),
                            )
                            .child(format!(
                                "({:>3},{:>3}) {}",
                                coord[0],
                                coord[1],
                                residency_label(c.residency)
                            )),
                    )
                    .child(
                        div()
                            .text_color(rgb(0x9fb2c8))
                            .child(format!("{} ent · {} blk", c.entity_count, c.block_count)),
                    ),
            );
        }
        list_box
    }

    fn inspector(&self, t: &TelemetrySnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let mut inspector_panel = div().flex().flex_col().gap(px(4.0)).flex_1().min_h_0();
        if let Some(ref insp) = t.inspected_chunk {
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
            let header_row = div()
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
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .bg(rgb(badge_col))
                                .text_color(rgb(0x0b0f15))
                                .child(badge_txt),
                        ),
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
                );

            let meta_row = div()
                .text_size(px(11.0))
                .text_color(rgb(0x9fb2c8))
                .child(format!(
                    "Entities: {} (showing {}) · 64KiB Blocks: {}",
                    insp.total_entities,
                    insp.entities.len(),
                    insp.block_count
                ));

            let mut ent_scroll = div()
                .id("chunk-entities-scroll")
                .flex()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_h(px(120.0))
                .overflow_y_scroll()
                .p(px(4.0))
                .rounded(px(4.0))
                .bg(rgb(0x0c1118));

            if insp.entities.is_empty() {
                ent_scroll = ent_scroll.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(0x64748b))
                        .child("Chunk unloaded or empty (0 resident entities)."),
                );
            } else {
                for ent in &insp.entities {
                    let is_ent_sel = t.selected_entity == Some(ent.id);
                    let id = ent.id;
                    ent_scroll = ent_scroll.child(
                        div()
                            .id(("ent", ent.id.to_u64()))
                            .flex()
                            .flex_col()
                            .px(px(5.0))
                            .py(px(3.0))
                            .rounded(px(3.0))
                            .bg(if is_ent_sel {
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
                            .child(div().text_size(px(10.0)).text_color(rgb(0x8395ab)).child(
                                format!(
                                    "pos ({:.1}, {:.1}, {:.1})",
                                    ent.world_pos[0], ent.world_pos[1], ent.world_pos[2]
                                ),
                            )),
                    );
                }
            }

            inspector_panel = inspector_panel
                .child(header_row)
                .child(meta_row)
                .child(ent_scroll);
        } else {
            inspector_panel = inspector_panel.child(
                div()
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x0c1118))
                    .text_size(px(11.0))
                    .text_color(rgb(0x8899ae))
                    .child("Click any chunk tile above (or Persistent) to inspect all entities & 64KiB blocks inside it."),
            );
        }

        // Selected Entity Detail Box (always compact at bottom when an entity is picked!)
        if t.selected_entity.is_some() && !t.selected_details.is_empty() {
            let mut detail_box = div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .p(px(6.0))
                .rounded(px(4.0))
                .bg(rgb(0x101926))
                .border_1()
                .border_color(rgb(0x27476e))
                .text_size(px(10.5))
                .text_color(rgb(0xd6e4f5));
            for line in &t.selected_details {
                detail_box = detail_box.child(line.clone());
            }
            if let (Some(sel_assets), Some(proj)) = (
                t.sections.get::<SelectedEntityAssets>(),
                t.sections.get::<SceneProjectSnapshot>(),
            ) {
                let mesh_summary = sel_assets.mesh.and_then(|mid| {
                    proj.assets
                        .iter()
                        .find(|a| a.id == mid && a.category == AssetCategory::Mesh)
                        .cloned()
                });
                let mat_summary = sel_assets.material.and_then(|mid| {
                    proj.assets
                        .iter()
                        .find(|a| a.id == mid && a.category == AssetCategory::Material)
                        .cloned()
                });
                if mesh_summary.is_some() || mat_summary.is_some() {
                    let mut preview_btns = div().flex().gap(px(4.0)).mt(px(3.0));
                    if let Some(ms) = mesh_summary {
                        preview_btns = preview_btns.child(
                            div()
                                .id("ent-preview-mesh")
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .bg(rgb(0x255078))
                                .hover(|s| s.bg(rgb(0x326a9e)))
                                .text_size(px(10.0))
                                .text_color(rgb(0xf1f5f9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_asset_preview(ms.clone(), cx);
                                }))
                                .child("Preview Mesh"),
                        );
                    }
                    if let Some(mt) = mat_summary {
                        preview_btns = preview_btns.child(
                            div()
                                .id("ent-preview-mat")
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .bg(rgb(0x5c3478))
                                .hover(|s| s.bg(rgb(0x744496)))
                                .text_size(px(10.0))
                                .text_color(rgb(0xf1f5f9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_asset_preview(mt.clone(), cx);
                                }))
                                .child("Preview Material"),
                        );
                    }
                    detail_box = detail_box.child(preview_btns);
                }
            }
            inspector_panel = inspector_panel.child(detail_box);
        }

        inspector_panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(coord: [i32; 2]) -> ChunkSummaryItem {
        ChunkSummaryItem {
            coord,
            ..Default::default()
        }
    }

    #[test]
    fn map_positions_survive_sparse_negative_and_extreme_coordinates() {
        assert!(MapLayout::new(&[]).is_none());
        let cells = [at([-2, -4]), at([0, -3]), at([-1, 0])];
        let layout = MapLayout::new(&cells).unwrap();
        assert_eq!(layout.position([-2, -4]), [0., 0.]);
        assert_eq!(layout.position([0, -3]), [2. * layout.pitch, layout.pitch]);
        assert_ne!(chunk_id([-1, -1]), chunk_id([-1, (1 << 20) - 1]));
        let world = [at([i32::MIN; 2]), at([i32::MAX; 2])];
        let layout = MapLayout::new(&world).unwrap();
        assert_eq!(layout.position(world[0].coord), [0., 0.]);
        for (offset, bound) in layout
            .position(world[1].coord)
            .into_iter()
            .zip(layout.extent)
        {
            assert!(offset > 0. && offset + layout.side <= bound && bound <= 325.);
        }
    }

    #[test]
    fn short_list_ranks_active_chunks_first_and_respects_filters() {
        let mut chunks: Vec<_> = (0..350)
            .map(|x| ChunkSummaryItem {
                residency: 1,
                entity_count: (x / 2) as u32,
                ..at([x, 0])
            })
            .collect();
        chunks.push(at([900, 1]));
        chunks.push(ChunkSummaryItem {
            residency: 2,
            ..at([3, 1])
        });
        let rows = listed_chunks(&chunks, None);
        assert_eq!(rows.len(), 120);
        assert_eq!(rows[0].coord, [3, 1]);
        assert_eq!(rows[1].coord, [348, 0]);
        assert_eq!(rows[2].coord, [349, 0]);
        assert_eq!(rows.last().unwrap().coord, [230, 0]);
        assert_eq!(listed_chunks(&chunks, Some(0)), [at([900, 1])]);
        assert_eq!(listed_chunks(&chunks, Some(2)).len(), 1);
    }
}
