mod controls;
mod environment;
mod gpu;
mod partition;
mod preview_window;
mod scenes_assets;
mod timeline;

use crate::viewport::{ViewportSurface, create_viewport_surface};
use engine_telemetry::{
    CommandSender, DebugViewId, EnvironmentControls, InputEvent, SceneAssetSummary,
    SceneProjectSnapshot, StudioControlState, TelemetrySnapshot, UiBridge, UiCommand, input_keys,
};
use gpui::{
    AnyElement, App, Application, Bounds, Context, DispatchPhase, FocusHandle, IntoElement,
    KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, Render, ScrollDelta, ScrollWheelEvent,
    WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions, canvas, div, prelude::*, px,
    rgb, size,
};
use std::rc::Rc;

/// Open Studio sidebar tab / panel identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PanelId(pub &'static str);

impl PanelId {
    pub const ASSETS: Self = Self("assets");
    pub const CHUNKS: Self = Self("chunks");
    pub const CONTROLS: Self = Self("controls");
    pub const ENVIRONMENT: Self = Self("environment");
    pub const GPU: Self = Self("gpu");
    pub const TIMELINE: Self = Self("timeline");
}

/// Pluggable Studio sidebar panel trait allowing apps and engine plugins to register
/// custom inspector/debugger tabs dynamically without modifying `engine-ui`.
pub trait StudioPanel: 'static {
    fn id(&self) -> PanelId;
    fn title(&self) -> &'static str;
    fn render(&mut self, snapshot: &TelemetrySnapshot, cmd_tx: &CommandSender) -> AnyElement;
}

pub(super) use engine_telemetry::mib;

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
        _ => None,
    }
}

/// Launch options for interactive `gpui` Studio sessions (including automated verification runs).
#[derive(Clone, Copy, Debug)]
pub struct StudioLaunchOptions {
    pub initial_tab: PanelId,
    /// When `Some(n)`, cleanly shuts down and exits the GPUI event loop once the engine has
    /// published at least `n` live frames and GPUI has rendered the active panel.
    pub auto_close_after_frames: Option<u64>,
}

impl Default for StudioLaunchOptions {
    fn default() -> Self {
        Self {
            initial_tab: PanelId::CHUNKS,
            auto_close_after_frames: None,
        }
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
    active_tab: PanelId,
    custom_panels: Vec<Box<dyn StudioPanel>>,
    env_controls: EnvironmentControls,
    assets_panel: scenes_assets::Panel,
    preview_window: Option<WindowHandle<preview_window::AssetPreviewView>>,
    last_preview_seq: u64,
    last_scene_revision: u64,
    last_scene_key: (String, std::path::PathBuf),
    gpu_panel: gpu::Panel,
    partition: partition::Panel,
    last_extent: [u32; 2],
    last_notified_frame: u64,
    auto_close_after_frames: Option<u64>,
    ui_frames_rendered: u64,
    closed: bool,
}

impl StudioView {
    pub fn new_with_options(
        bridge: UiBridge,
        options: StudioLaunchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
        let view = Self {
            bridge,
            viewport,
            focus_handle,
            shadows_on: true,
            denoise_on: true,
            taa_on: true,
            day_cycle_on: true,
            tour_on: true,
            active_tab: options.initial_tab,
            custom_panels: Vec::new(),
            env_controls: EnvironmentControls::default(),
            assets_panel: scenes_assets::Panel::new(),
            preview_window: None,
            last_preview_seq: 0,
            last_scene_revision: 0,
            last_scene_key: (String::new(), std::path::PathBuf::new()),
            gpu_panel: gpu::Panel::default(),
            partition: partition::Panel::default(),
            last_extent: [0, 0],
            last_notified_frame: 0,
            auto_close_after_frames: options.auto_close_after_frames,
            ui_frames_rendered: 0,
            closed: false,
        };
        if view.active_tab == PanelId::GPU {
            view.update_gpu_sampling();
        }
        view
    }

    /// Dynamically register a custom sidebar tab/panel.
    pub fn register_panel(&mut self, panel: Box<dyn StudioPanel>) {
        if let Some(existing) = self.custom_panels.iter_mut().find(|p| p.id() == panel.id()) {
            *existing = panel;
        } else {
            self.custom_panels.push(panel);
        }
    }

    pub fn viewport_surface(&self) -> Rc<dyn ViewportSurface> {
        Rc::clone(&self.viewport)
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn command(&self, command: UiCommand, cx: &mut Context<Self>) {
        let _ = self.bridge.cmd_tx.send(command);
        cx.notify();
    }

    /// Open or focus the floating Asset Preview sub-window to inspect `summary`.
    pub(super) fn open_asset_preview(
        &mut self,
        summary: SceneAssetSummary,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.preview_window {
            let updated = handle.update(cx, |view, window, cx| {
                view.set_asset(summary.clone(), window, cx);
                window.activate_window();
            });
            if updated.is_ok() {
                return;
            }
            self.preview_window = None;
        }
        let cmd_tx = self.bridge.cmd_tx.clone();
        match preview_window::AssetPreviewView::open_window(summary, cmd_tx, cx) {
            Ok(handle) => {
                self.preview_window = Some(handle);
                self.last_preview_seq = 0;
            }
            Err(e) => eprintln!("[Studio UI] Failed to open Asset Preview sub-window: {e:#}"),
        }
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

    fn send_modifiers(&self, modifiers: gpui::Modifiers) {
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_SHIFT,
            pressed: modifiers.shift,
        });
        let _ = self.bridge.input_tx.try_send(InputEvent::KeyState {
            code: input_keys::KEY_CTRL,
            pressed: modifiers.control,
        });
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held {
            return;
        }
        let key = event.keystroke.key.to_ascii_lowercase();
        self.send_modifiers(event.keystroke.modifiers);
        let debug_choice = match key.as_str() {
            "1" => Some(DebugViewId::LIT),
            "2" => Some(DebugViewId::CLUSTERS),
            "3" => Some(DebugViewId::CLOD),
            "4" => Some(DebugViewId::VOXELS),
            "5" => Some(DebugViewId::VIS_BUFFER),
            "6" => Some(DebugViewId::NORMALS),
            "7" => Some(DebugViewId::ROUGHNESS),
            "8" => Some(DebugViewId::MOTION_VECTORS),
            "v" => Some(self.env_controls.debug_view.next()),
            _ => None,
        };
        if let Some(mode) = debug_choice {
            self.env_controls.debug_view = mode;
            self.command(UiCommand::set_debug_view(mode), cx);
            return;
        }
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
        self.send_modifiers(event.keystroke.modifiers);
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
        self.send_modifiers(event.modifiers);
    }

    fn schedule_frame(entity: WeakEntity<Self>, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            if let Some(view) = entity.upgrade() {
                let mut should_quit = false;
                view.update(cx, |this, cx| {
                    let snapshot = this.bridge.telemetry_rx.latest();
                    let mut dirty = snapshot.time.frame_id != this.last_notified_frame;
                    if let Some(proj) = snapshot.sections.get::<SceneProjectSnapshot>()
                        && proj.revision != this.last_scene_revision
                    {
                        this.last_scene_revision = proj.revision;
                        let key = (proj.active_title.clone(), proj.active_directory.clone());
                        if !this.last_scene_key.0.is_empty() && key != this.last_scene_key {
                            // Scene hot-switched: close stale preview window & clear frozen GPU capture.
                            if let Some(handle) = this.preview_window.take() {
                                let _ = handle.update(cx, |_, w, _| w.remove_window());
                            }
                            this.gpu_panel.frozen = None;
                        }
                        this.last_scene_key = key;
                        dirty = true;
                    }
                    if snapshot.time.frame_id > 0 && dirty {
                        this.last_notified_frame = snapshot.time.frame_id;
                        this.tour_on = snapshot.tour_enabled;
                        if let Some(ctrl) = snapshot.sections.get::<StudioControlState>() {
                            this.shadows_on = ctrl.shadows_enabled;
                            this.denoise_on = ctrl.denoise_enabled;
                            this.taa_on = ctrl.taa_enabled;
                            this.day_cycle_on = ctrl.day_cycle_enabled;
                        }
                        if let Some(env) = snapshot.sections.get::<EnvironmentControls>() {
                            this.env_controls = *env;
                        }
                    }
                    // Deliver freshly rendered Asset Preview frames to the floating sub-window.
                    let preview_opt = this.bridge.preview_rx.latest().clone();
                    if let Some(handle) = this.preview_window {
                        let seq = preview_opt.as_ref().map_or(0, |f| f.seq);
                        if seq != this.last_preview_seq {
                            this.last_preview_seq = seq;
                            if handle
                                .update(cx, |view, _w, cx| {
                                    view.apply_frame(preview_opt.clone(), cx);
                                })
                                .is_err()
                            {
                                this.preview_window = None;
                                let _ = this.bridge.cmd_tx.send(UiCommand::close_asset_preview());
                            }
                        }
                    }
                    if let Some(ext) = this.viewport.extent()
                        && ext != this.last_extent
                    {
                        this.last_extent = ext;
                        let _ = this.bridge.cmd_tx.send(UiCommand::set_viewport_extent(ext));
                        dirty = true;
                    }
                    if let Some(limit) = this.auto_close_after_frames
                        && !this.closed
                        && snapshot.time.frame_id >= limit
                        && this.ui_frames_rendered >= 4
                    {
                        let history = snapshot
                            .sections
                            .get::<engine_telemetry::FrameTimelineHistory>();
                        let gantt_bars = history.map_or(0, |h| h.rdg.gantt.len());
                        let saved_mib =
                            history.map_or(0.0, |h| mib(h.rdg.transient_saved_bytes));
                        let buf_saved_mib =
                            history.map_or(0.0, |h| mib(h.rdg.buffer_transient_saved_bytes));
                        println!(
                            "[Studio UI] Live GPUI+Vulkan verified | engine_frame={} | ui_frames={} | fps={:.1} | tab={} | extent={}x{} | rdg_passes={} | gantt_bars={} | transient_saved={:.2} MiB (buf {:.2} MiB)",
                            snapshot.time.frame_id,
                            this.ui_frames_rendered,
                            snapshot.fps,
                            this.active_tab.0,
                            this.last_extent[0],
                            this.last_extent[1],
                            snapshot.rdg_executed_passes,
                            gantt_bars,
                            saved_mib,
                            buf_saved_mib,
                        );
                        this.closed = true;
                        if let Some(handle) = this.preview_window.take() {
                            let _ = handle.update(cx, |_, w, _| w.remove_window());
                        }
                        let _ = this.bridge.cmd_tx.send(UiCommand::shutdown());
                        should_quit = true;
                    }
                    if dirty || this.ui_frames_rendered < 4 {
                        cx.notify();
                    }
                });
                if should_quit {
                    window.remove_window();
                    cx.quit();
                    return;
                }
                Self::schedule_frame(entity, window);
            }
        });
    }
}

impl Drop for StudioView {
    fn drop(&mut self) {
        let _ = self.bridge.cmd_tx.send(UiCommand::shutdown());
    }
}

impl Render for StudioView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ui_frames_rendered = self.ui_frames_rendered.saturating_add(1);
        let t = self.bridge.telemetry_rx.current();
        let fly_speed = if t.camera_fly_speed > 0.1 {
            t.camera_fly_speed
        } else {
            24.0
        };

        let scene_label = t
            .sections
            .get::<SceneProjectSnapshot>()
            .map(|p| p.active_title.as_str())
            .filter(|s| !s.is_empty());

        let mut header_left = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(format!(
                "NewRustEngine · Studio | {} | {:.1} FPS (GT {:.1} / RT {:.1} / RHI {:.1} / Phys {:.1} ms)",
                if t.gpu_name.is_empty() { "Vulkan 1.3" } else { &t.gpu_name },
                t.fps,
                t.gt_ms,
                t.rt_ms,
                t.rhi_ms,
                t.phys_ms
            ));
        if let Some(title) = scene_label {
            header_left = header_left.child(
                div()
                    .id("hdr-scene-pill")
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x1b334f))
                    .hover(|s| s.bg(rgb(0x284d75)))
                    .text_size(px(11.0))
                    .text_color(rgb(0xbae0ff))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.active_tab = PanelId::ASSETS;
                        cx.notify();
                    }))
                    .child(format!("Project: {title}")),
            );
        }

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(36.0))
            .px(px(12.0))
            .bg(rgb(0x11161f))
            .text_color(rgb(0xdbe6f5))
            .child(header_left)
            .child(format!(
                "{}Time {:05.2}h ({}) | {} ({:.2} m/s) | RDG {}p",
                if matches!(t.time.input.mode(),engine_telemetry::TimeMode::Paused | engine_telemetry::TimeMode::SingleStep) {
                    format!("Paused · Step {} | ", t.time.steps.last_step)
                } else {String::new()},
                t.hour_of_day,
                if t.celestial_phase.is_empty() { "Golden" } else { &t.celestial_phase },
                if self.tour_on { t.scene_status.unwrap_or("Auto-Tour") } else { "Free-Fly" },
                fly_speed,
                t.rdg_executed_passes,
            ));

        let mut tabs: Vec<(PanelId, &'static str)> = vec![
            (PanelId::ASSETS, "Assets"),
            (PanelId::CHUNKS, "Chunks"),
            (PanelId::CONTROLS, "Controls"),
            (PanelId::ENVIRONMENT, "Look-Dev"),
            (PanelId::GPU, "GPU"),
            (PanelId::TIMELINE, "Timeline"),
        ];
        for panel in &self.custom_panels {
            tabs.push((panel.id(), panel.title()));
        }
        let mut tab_bar = div().flex().flex_wrap().gap(px(3.0));
        for (tab, title) in tabs {
            tab_bar = tab_bar.child(
                div()
                    .id(title)
                    .flex_1()
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .text_size(px(11.0))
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
                "Cells: {} Act · {} Load · {} Unl · HLOD {:.0} m · FastGeo {}p/{}c/{}i",
                t.activated_chunks,
                t.loaded_chunks,
                t.unloaded_chunks,
                t.hlod_horizon_m,
                t.fast_geo_pages,
                t.fast_geo_clusters,
                t.fast_geo_instances,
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
        if !matches!(self.active_tab, PanelId::GPU | PanelId::ASSETS) {
            sidebar = sidebar.child(stats_strip);
        }

        if let Some(panel) = self
            .custom_panels
            .iter_mut()
            .find(|p| p.id() == self.active_tab)
        {
            sidebar = sidebar.child(panel.render(t, &self.bridge.cmd_tx));
        } else if self.active_tab == PanelId::ASSETS {
            sidebar = sidebar.child(self.render_scenes_assets_panel(t, cx));
        } else if self.active_tab == PanelId::GPU {
            sidebar = sidebar.child(self.render_gpu_panel(cx));
        } else if self.active_tab == PanelId::ENVIRONMENT {
            sidebar = sidebar.child(self.render_environment_panel(cx));
        } else if self.active_tab == PanelId::TIMELINE {
            sidebar = sidebar.child(self.render_timeline_panel());
        } else if self.active_tab == PanelId::CHUNKS {
            sidebar = sidebar.child(self.render_chunk_visualizer(t, cx));
        } else {
            sidebar = sidebar.child(self.render_controls_panel(t, cx));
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

/// Launch interactive `gpui` Studio window with custom initial panel & optional auto-close frame count.
pub fn launch_gpui_studio_with_options(
    bridge: UiBridge,
    options: StudioLaunchOptions,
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
                let entity = cx.new(|cx| StudioView::new_with_options(br, options, window, cx));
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
