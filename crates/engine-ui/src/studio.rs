mod gpu;

use crate::viewport::{ViewportSurface, create_viewport_surface};
use engine_render_core::DenoiseMode;
use engine_runtime::{
    ChunkSummaryItem, InputEvent, TelemetrySnapshot, UiBridge, UiCommand, telemetry::input_keys,
};
use gpui::{
    App, Application, Bounds, Context, DispatchPhase, FocusHandle, IntoElement, KeyDownEvent,
    KeyUpEvent, ModifiersChangedEvent, Render, ScrollDelta, ScrollWheelEvent, WeakEntity, Window,
    WindowBounds, WindowOptions, canvas, div, prelude::*, px, rgb, size,
};
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Chunks,
    Controls,
    Gpu,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkViewMode {
    Map,
    List,
}

fn residency_label(r: u8) -> &'static str {
    match r {
        3 => "ActiveSim",
        2 => "Dormant",
        1 => "ProxyOnly",
        _ => "Unloaded",
    }
}

fn residency_color(r: u8) -> u32 {
    match r {
        3 => 0x22c55e, // Bright Emerald (ActiveSim: Physics + UAF + Full Mesh)
        2 => 0x38bdf8, // Sky Blue (LoadedDormant: Full Mesh, Sim Dormant)
        1 => 0xf59e0b, // Warm Amber (ProxyOnly: Horizon SGGX Voxel Proxy)
        _ => 0x1e293b, // Dark Slate (Unloaded Blueprint)
    }
}

fn residency_bg_dim(r: u8) -> u32 {
    match r {
        3 => 0x143322,
        2 => 0x132b3a,
        1 => 0x362611,
        _ => 0x181f2a,
    }
}

fn map_key_name(key: &str) -> Option<u32> {
    match key {
        "w" | "up" => Some(input_keys::KEY_W),
        "s" | "down" => Some(input_keys::KEY_S),
        "a" | "left" => Some(input_keys::KEY_A),
        "d" | "right" => Some(input_keys::KEY_D),
        "e" => Some(input_keys::KEY_E),
        "q" => Some(input_keys::KEY_Q),
        "space" => Some(input_keys::KEY_SPACE),
        "shift" => Some(input_keys::KEY_SHIFT),
        "control" | "ctrl" => Some(input_keys::KEY_CTRL),
        "f" | "tab" => Some(input_keys::KEY_TOGGLE_TOUR),
        "p" => Some(input_keys::KEY_PAUSE),
        "n" => Some(input_keys::KEY_STEP),
        "c" => Some(input_keys::KEY_C),
        "x" => Some(input_keys::KEY_X),
        "r" => Some(input_keys::KEY_R),
        "t" => Some(input_keys::KEY_T),
        _ => None,
    }
}

/// Main `gpui` Studio view hosting the embedded Vulkan `ViewportSurface`,
/// Free-Fly Camera controls, Telemetry HUD, and Modular Rendering Controls.
pub struct StudioView {
    bridge: UiBridge,
    viewport: Rc<dyn ViewportSurface>,
    focus_handle: FocusHandle,
    shadows_on: bool,
    denoise_on: bool,
    taa_on: bool,
    day_cycle_on: bool,
    tour_on: bool,
    active_tab: SidebarTab,
    gpu_panel: gpu::Panel,
    chunk_view_mode: ChunkViewMode,
    /// Optional residency filter (`None` = all, `Some(1..=3)` = specific level).
    residency_filter: Option<u8>,
    selected_chunk: Option<Option<[i32; 2]>>,
    last_extent: [u32; 2],
    last_telemetry: TelemetrySnapshot,
}

impl StudioView {
    pub fn new(bridge: UiBridge, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let viewport = create_viewport_surface(window).expect("create Vulkan ViewportSurface");
        let tx = bridge.input_tx.clone();
        viewport.bind_pointer(Box::new(move |input| {
            let _ = tx.send(input);
        }));
        let focus_handle = cx.focus_handle();
        cx.observe_window_activation(window, |this, window, _| {
            if !window.is_window_active() {
                this.reset_input();
            }
        })
        .detach();
        cx.on_blur(&focus_handle, window, |this, _, _| this.reset_input())
            .detach();
        Self {
            bridge,
            viewport,
            focus_handle,
            shadows_on: true,
            denoise_on: true,
            taa_on: true,
            day_cycle_on: true,
            tour_on: true,
            active_tab: SidebarTab::Chunks,
            gpu_panel: gpu::Panel::default(),
            chunk_view_mode: ChunkViewMode::Map,
            residency_filter: None,
            selected_chunk: None,
            last_extent: [0, 0],
            last_telemetry: TelemetrySnapshot::default(),
        }
    }

    pub fn viewport_surface(&self) -> Rc<dyn ViewportSurface> {
        Rc::clone(&self.viewport)
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn toggle_shadows(&mut self, cx: &mut Context<Self>) {
        self.shadows_on = !self.shadows_on;
        let _ = self
            .bridge
            .cmd_tx
            .send(UiCommand::SetShadowsEnabled(self.shadows_on));
        cx.notify();
    }

    fn toggle_denoise(&mut self, cx: &mut Context<Self>) {
        self.denoise_on = !self.denoise_on;
        let mode = if self.denoise_on {
            DenoiseMode::RelaxAtrous
        } else {
            DenoiseMode::Off
        };
        let _ = self.bridge.cmd_tx.send(UiCommand::SetDenoiseMode(mode));
        cx.notify();
    }

    fn toggle_taa(&mut self, cx: &mut Context<Self>) {
        self.taa_on = !self.taa_on;
        let _ = self
            .bridge
            .cmd_tx
            .send(UiCommand::SetTaaEnabled(self.taa_on));
        cx.notify();
    }

    fn toggle_day_cycle(&mut self, cx: &mut Context<Self>) {
        self.day_cycle_on = !self.day_cycle_on;
        let _ = self
            .bridge
            .cmd_tx
            .send(UiCommand::SetDayCycleEnabled(self.day_cycle_on));
        cx.notify();
    }

    fn reset_input(&self) {
        self.viewport.cancel_drag();
        let _ = self.bridge.input_tx.send(InputEvent::Reset);
    }

    fn toggle_tour(&mut self, cx: &mut Context<Self>) {
        self.tour_on = !self.tour_on;
        let _ = self.bridge.input_tx.send(InputEvent::ToggleTour);
        cx.notify();
    }

    fn inspect_chunk(&mut self, coord: [i32; 2], cx: &mut Context<Self>) {
        self.selected_chunk = Some(Some(coord));
        let _ = self
            .bridge
            .cmd_tx
            .send(UiCommand::InspectChunk(Some(coord)));
        cx.notify();
    }

    fn inspect_persistent(&mut self, cx: &mut Context<Self>) {
        self.selected_chunk = Some(None);
        let _ = self.bridge.cmd_tx.send(UiCommand::InspectPersistentLayer);
        cx.notify();
    }

    fn close_chunk_inspector(&mut self, cx: &mut Context<Self>) {
        self.selected_chunk = None;
        let _ = self.bridge.cmd_tx.send(UiCommand::InspectChunk(None));
        cx.notify();
    }

    fn select_entity(&mut self, id: engine_runtime::ChunkEntityEntry, cx: &mut Context<Self>) {
        let _ = self
            .bridge
            .cmd_tx
            .send(UiCommand::SelectEntity(Some(id.id)));
        cx.notify();
    }

    fn render_chunk_visualizer(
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
                        this.residency_filter = target;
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
                self.residency_filter.is_none(),
                0x7cc4fa,
                None,
            ))
            .child(filter_btn(
                "flt-act",
                format!("Act {}", t.active_chunks),
                self.residency_filter == Some(3),
                residency_color(3),
                Some(3),
            ))
            .child(filter_btn(
                "flt-drm",
                format!("Dorm {}", t.dormant_chunks),
                self.residency_filter == Some(2),
                residency_color(2),
                Some(2),
            ))
            .child(filter_btn(
                "flt-prx",
                format!("Prx {}", t.proxy_chunks),
                self.residency_filter == Some(1),
                residency_color(1),
                Some(1),
            ))
            .child(
                div()
                    .id("btn-inspect-persist")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .text_size(px(11.0))
                    .bg(if self.selected_chunk == Some(None) {
                        rgb(0xa855f7)
                    } else {
                        rgb(0x281c3a)
                    })
                    .text_color(rgb(0xf3e8ff))
                    .on_click(cx.listener(|this, _, _, cx| this.inspect_persistent(cx)))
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
                            .bg(if self.chunk_view_mode == ChunkViewMode::Map {
                                rgb(0x234466)
                            } else {
                                rgb(0x1a222e)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.chunk_view_mode = ChunkViewMode::Map;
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
                            .bg(if self.chunk_view_mode == ChunkViewMode::List {
                                rgb(0x234466)
                            } else {
                                rgb(0x1a222e)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.chunk_view_mode = ChunkViewMode::List;
                                cx.notify();
                            }))
                            .child("List"),
                    ),
            );

        // Build either interactive 2D World Partition Grid Map OR scrollable Chunk List!
        let mut grid_or_list = div().flex().flex_col().gap(px(2.0));
        if self.chunk_view_mode == ChunkViewMode::Map {
            if t.chunks.is_empty() {
                grid_or_list = grid_or_list.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(0x64748b))
                        .child("Waiting for World Partition streaming snapshot..."),
                );
            } else {
                let mut min_x = i32::MAX;
                let mut max_x = i32::MIN;
                let mut min_z = i32::MAX;
                let mut max_z = i32::MIN;
                let mut lookup: HashMap<[i32; 2], ChunkSummaryItem> =
                    HashMap::with_capacity(t.chunks.len());
                for &c in &t.chunks {
                    min_x = min_x.min(c.coord[0]);
                    max_x = max_x.max(c.coord[0]);
                    min_z = min_z.min(c.coord[1]);
                    max_z = max_z.max(c.coord[1]);
                    lookup.insert(c.coord, c);
                }
                let cols = (max_x - min_x + 1).max(1) as f32;
                let rows_cnt = (max_z - min_z + 1).max(1) as f32;
                let tile_sz = (324.0 / cols.max(rows_cnt)).clamp(8.0, 22.0);
                let mut map_box = div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .p(px(4.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x0c1118))
                    .gap(px(1.0));
                for gz in min_z..=max_z {
                    let mut row_el = div().flex().gap(px(1.0));
                    for gx in min_x..=max_x {
                        let coord = [gx, gz];
                        let item = lookup.get(&coord).copied();
                        let res = item.map(|i| i.residency).unwrap_or(0);
                        let visible = self.residency_filter.map(|f| res == f).unwrap_or(true);
                        let is_cam = t.camera_chunk == coord;
                        let is_sel = self.selected_chunk == Some(Some(coord));
                        let bg_hex = if !visible || item.is_none() {
                            0x111722
                        } else {
                            residency_color(res)
                        };
                        let tile_key = (((gx as i64 + 32768) as u64) << 20)
                            | ((gz as i64 + 32768) as u64 & 0xF_FFFF);
                        let mut tile = div()
                            .id(("ck", tile_key))
                            .w(px(tile_sz))
                            .h(px(tile_sz))
                            .bg(rgb(bg_hex))
                            .rounded(px(1.5));
                        if is_sel {
                            tile = tile.border_2().border_color(rgb(0xfef08a));
                        } else if is_cam {
                            tile = tile.border_2().border_color(rgb(0xffffff));
                        }
                        if item.is_some() {
                            tile = tile.on_click(cx.listener(move |this, _, _, cx| {
                                this.inspect_chunk(coord, cx);
                            }));
                        }
                        row_el = row_el.child(tile);
                    }
                    map_box = map_box.child(row_el);
                }
                grid_or_list = grid_or_list.child(map_box).child(
                    div().text_size(px(10.0)).text_color(rgb(0x8899ae)).child(
                        "Click any tile -> inspect entities | White=Camera · Yellow=Selected",
                    ),
                );
            }
        } else {
            let mut filtered: Vec<ChunkSummaryItem> = t
                .chunks
                .iter()
                .copied()
                .filter(|c| {
                    self.residency_filter
                        .map(|f| c.residency == f)
                        .unwrap_or(c.residency > 0)
                })
                .collect();
            filtered.sort_unstable_by(|a, b| {
                b.residency
                    .cmp(&a.residency)
                    .then_with(|| b.entity_count.cmp(&a.entity_count))
                    .then_with(|| a.coord.cmp(&b.coord))
            });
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
            for c in filtered.into_iter().take(120) {
                let is_sel = self.selected_chunk == Some(Some(c.coord));
                let coord = c.coord;
                let row_key = (((coord[0] as i64 + 32768) as u64) << 20)
                    | ((coord[1] as i64 + 32768) as u64 & 0xF_FFFF);
                list_box = list_box.child(
                    div()
                        .id(("ckrow", row_key))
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
                            this.inspect_chunk(coord, cx);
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
            grid_or_list = grid_or_list.child(list_box);
        }

        // Chunk Entity List Drill-Down Inspector!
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
                        .on_click(cx.listener(|this, _, _, cx| this.close_chunk_inspector(cx)))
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
                    let ent_clone = ent.clone();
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
                                this.select_entity(ent_clone.clone(), cx);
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
                                            } else if ent.is_proxy {
                                                rgb(0xf59e0b)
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
            inspector_panel = inspector_panel.child(detail_box);
        }

        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .flex_1()
            .min_h_0()
            .child(filter_row)
            .child(view_toggle)
            .child(grid_or_list)
            .child(inspector_panel)
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held {
            return;
        }
        let key = event.keystroke.key.to_ascii_lowercase();
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_SHIFT,
            pressed: event.keystroke.modifiers.shift,
        });
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_CTRL,
            pressed: event.keystroke.modifiers.control,
        });
        if let Some(code) = map_key_name(&key) {
            if code == input_keys::KEY_TOGGLE_TOUR {
                self.toggle_tour(cx);
                return;
            }
            let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
                code,
                pressed: true,
            });
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_SHIFT,
            pressed: event.keystroke.modifiers.shift,
        });
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_CTRL,
            pressed: event.keystroke.modifiers.control,
        });
        if let Some(code) = map_key_name(&key)
            && code != input_keys::KEY_TOGGLE_TOUR
        {
            let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
                code,
                pressed: false,
            });
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_SHIFT,
            pressed: event.modifiers.shift,
        });
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_CTRL,
            pressed: event.modifiers.control,
        });
    }

    fn schedule_frame(entity: WeakEntity<Self>, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            if let Some(view) = entity.upgrade() {
                view.update(cx, |this, cx| {
                    this.last_telemetry = this.bridge.telemetry_rx.latest().clone();
                    if this.last_telemetry.time.frame_id > 0 {
                        this.tour_on = this.last_telemetry.tour_enabled;
                    }
                    if let Some(ext) = this.viewport.extent()
                        && ext != this.last_extent
                    {
                        this.last_extent = ext;
                        let _ = this.bridge.cmd_tx.send(UiCommand::SetViewportExtent(ext));
                    }
                    cx.notify();
                });
                Self::schedule_frame(entity, window);
            }
        });
    }
}

impl Drop for StudioView {
    fn drop(&mut self) {
        let _ = self.bridge.cmd_tx.send(UiCommand::Shutdown);
    }
}

impl Render for StudioView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.last_telemetry;
        let fly_speed = if t.camera_fly_speed > 0.1 {
            t.camera_fly_speed
        } else {
            24.0
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(36.0))
            .px(px(12.0))
            .bg(rgb(0x11161f))
            .text_color(rgb(0xdbe6f5))
            .child(format!(
                "NewRustEngine · Studio | {} | {:.1} FPS (GT {:.1} / RT {:.1} / RHI {:.1} / Phys {:.1} ms)",
                if t.gpu_name.is_empty() { "Vulkan 1.3" } else { &t.gpu_name },
                t.fps,
                t.gt_ms,
                t.rt_ms,
                t.rhi_ms,
                t.phys_ms
            ))
            .child(format!(
                "{}Time {:05.2}h ({}) | {} ({:.2} m/s) | RDG {}p",
                if matches!(t.time.input.mode(),engine_runtime::TimeMode::Paused | engine_runtime::TimeMode::SingleStep) {
                    format!("Paused · Step {} | ", t.time.steps.last_step)
                } else {String::new()},
                t.hour_of_day,
                if t.celestial_phase.is_empty() { "Golden" } else { &t.celestial_phase },
                if self.tour_on { t.scene_status.unwrap_or("Auto-Tour") } else { "Free-Fly" },
                fly_speed,
                t.rdg_executed_passes,
            ));

        let mut tab_bar = div().flex().gap(px(4.0));
        for (tab, title) in [
            (SidebarTab::Chunks, "World Chunks"),
            (SidebarTab::Controls, "Controls"),
            (SidebarTab::Gpu, "GPU Passes"),
        ] {
            tab_bar = tab_bar.child(
                div()
                    .id(title)
                    .flex_1()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .text_size(px(12.0))
                    .cursor_pointer()
                    .bg(rgb(if self.active_tab == tab {
                        0x234466
                    } else {
                        0x1b2330
                    }))
                    .text_color(rgb(0xe2e8f0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.active_tab != tab {
                            this.active_tab = tab;
                            this.gpu_panel.frozen = None;
                            this.update_gpu_sampling();
                            cx.notify();
                        }
                    }))
                    .child(title),
            );
        }

        let stats_strip = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(0x0f151f))
            .text_size(px(11.0))
            .child(format!(
                "Chunks: {} Act · {} Dorm · {} Prx ({:.0} m) · {} Unl",
                t.active_chunks,
                t.dormant_chunks,
                t.proxy_chunks,
                t.proxy_horizon_m,
                t.unloaded_chunks
            ))
            .child(format!(
                "Entities: {} (Persist {}) · Blocks: {}/{} · Mig/f: {}",
                t.total_entities,
                t.persistent_entities,
                t.cpu_blocks_used,
                t.cpu_blocks_total,
                t.migrations_this_frame
            ));

        let mut sidebar = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .w(px(364.0))
            .h_full()
            .p(px(10.0))
            .bg(rgb(0x141a24))
            .text_color(rgb(0xc6d4e6))
            .child(tab_bar);
        if self.active_tab != SidebarTab::Gpu {
            sidebar = sidebar.child(stats_strip);
        }

        if self.active_tab == SidebarTab::Gpu {
            sidebar = sidebar.child(self.render_gpu_panel(cx));
        } else if self.active_tab == SidebarTab::Chunks {
            sidebar = sidebar.child(self.render_chunk_visualizer(t, cx));
        } else {
            sidebar = sidebar
                .child(div().text_color(rgb(0x7cc4fa)).child("GPU & SIMULATION"))
                .child(format!(
                    "SVT BC7/BC5 Tiles: {} Res · {} Up/f",
                    t.svt_tiles_resident, t.svt_tiles_uploaded
                ))
                .child(format!(
                    "Lights: {} · UAF NPCs: {} · Phys Bodies: {}",
                    t.active_lights, t.active_npcs, t.active_physics_bodies
                ))
                .child(format!(
                    "RDG: {} Exec / {} Culled · SecCmdBufs: {}",
                    t.rdg_executed_passes, t.rdg_culled_passes, t.secondary_cmdbufs
                ))
                .child(
                    div()
                        .mt(px(6.0))
                        .text_color(rgb(0x7cc4fa))
                        .child("CAMERA & CONTROLS"),
                )
                .child(
                    div()
                        .id("btn-tour")
                        .px(px(8.0))
                        .py(px(4.0))
                        .bg(if self.tour_on {
                            rgb(0x234466)
                        } else {
                            rgb(0x285a3a)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_tour(cx)))
                        .child(format!(
                            "Camera [F]: {}",
                            if self.tour_on {
                                t.scene_status.unwrap_or("Auto-Tour")
                            } else {
                                "Free-Fly"
                            }
                        )),
                )
                .child(
                    div().text_size(px(11.0)).text_color(rgb(0x9fb2c8)).child(
                        t.scene_hints
                            .filter(|_| self.tour_on)
                            .map_or("LMB/RMB: Look · MMB: Pan", |lines| lines[0]),
                    ),
                )
                .child(
                    div().text_size(px(11.0)).text_color(rgb(0x9fb2c8)).child(
                        t.scene_hints
                            .filter(|_| self.tour_on)
                            .map_or("WASD: Fly · E/Space: Up · Q/Ctrl: Down", |lines| lines[1]),
                    ),
                )
                .child(
                    div().text_size(px(11.0)).text_color(rgb(0x9fb2c8)).child(
                        t.scene_hints
                            .filter(|_| self.tour_on)
                            .map_or("Shift: 3x Boost · Wheel: Fly Speed", |lines| lines[2]),
                    ),
                )
                .child(
                    div()
                        .mt(px(6.0))
                        .text_color(rgb(0x7cc4fa))
                        .child("MODULAR RENDERING"),
                )
                .child(
                    div()
                        .id("btn-shadows")
                        .px(px(8.0))
                        .py(px(4.0))
                        .bg(if self.shadows_on {
                            rgb(0x234466)
                        } else {
                            rgb(0x222834)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_shadows(cx)))
                        .child(format!(
                            "Shadows: {}",
                            if self.shadows_on { "ON" } else { "OFF" }
                        )),
                )
                .child(
                    div()
                        .id("btn-denoise")
                        .px(px(8.0))
                        .py(px(4.0))
                        .bg(if self.denoise_on {
                            rgb(0x234466)
                        } else {
                            rgb(0x222834)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_denoise(cx)))
                        .child(format!(
                            "Denoiser (ReLAX): {}",
                            if self.denoise_on { "ON" } else { "OFF" }
                        )),
                )
                .child(
                    div()
                        .id("btn-taa")
                        .px(px(8.0))
                        .py(px(4.0))
                        .bg(if self.taa_on {
                            rgb(0x234466)
                        } else {
                            rgb(0x222834)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_taa(cx)))
                        .child(format!(
                            "Post TAA + ACES: {}",
                            if self.taa_on { "ON" } else { "OFF" }
                        )),
                )
                .child(
                    div()
                        .id("btn-day")
                        .px(px(8.0))
                        .py(px(4.0))
                        .bg(if self.day_cycle_on {
                            rgb(0x234466)
                        } else {
                            rgb(0x222834)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_day_cycle(cx)))
                        .child(format!(
                            "24h Day-Night Cycle: {}",
                            if self.day_cycle_on { "ON" } else { "OFF" }
                        )),
                );
        }

        // Windows can route wheel input to the focused owner instead of the hovered popup.
        let input_tx = self.bridge.input_tx.clone();
        let input_overlay = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let tx_wheel = input_tx.clone();
                window.on_mouse_event(move |ev: &ScrollWheelEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture && bounds.contains(&ev.position) {
                        let steps = match ev.delta {
                            ScrollDelta::Lines(d) => d.y,
                            ScrollDelta::Pixels(d) => f32::from(d.y) / 40.0,
                        };
                        if steps.abs() > 1e-3 {
                            let _ = tx_wheel.try_send(InputEvent::Scroll { delta: steps });
                        }
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let viewport_wrap = div()
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .child(self.viewport.clone().element())
            .child(input_overlay);

        let body = div()
            .flex()
            .flex_1()
            .w_full()
            .min_h_0()
            .child(viewport_wrap)
            .child(sidebar);

        div()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x0b0f15))
            .child(header)
            .child(body)
    }
}

/// Launch interactive `gpui` Studio window hosting the Vulkan ViewportSurface, Free-Fly Camera & HUD.
pub fn launch_gpui_studio(
    bridge: UiBridge,
    on_viewport_ready: impl FnOnce(Rc<dyn ViewportSurface>) + 'static,
) {
    let mut on_ready = Some(on_viewport_ready);
    let mut bridge_opt = Some(bridge);
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1560.0), px(756.0)), cx);
        let br = bridge_opt.take().expect("bridge once");
        let cb = on_ready.take();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let entity = cx.new(|cx| StudioView::new(br, window, cx));
                let (vp, fh) =
                    entity.read_with(cx, |v, _| (v.viewport_surface(), v.focus_handle()));
                window.focus(&fh);
                if let Some(f) = cb {
                    f(vp);
                }
                StudioView::schedule_frame(entity.downgrade(), window);
                entity
            },
        )
        .expect("open gpui studio window");
        cx.activate(true);
    });
}
