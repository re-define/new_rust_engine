mod console;
mod controls;
mod environment;
mod gpu;
mod partition;
mod preview_window;
mod scenes_assets;
mod timeline;

use crate::viewport::{ViewportSurface, create_viewport_surface};
use engine_telemetry::{
    CommandSender, EnvironmentControls, ProjectSessionId, SceneAssetSummary, SceneProjectSnapshot,
    StudioControlState, TelemetrySnapshot, UiBridge, UiCommand, commands as cmd,
};
use gpui::{
    AnyElement, App, Application, Bounds, Context, FocusHandle, IntoElement, Render, WeakEntity,
    Window, WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::{
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
};

/// Stable name used by `ui <name>` and `--ui-tab`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PanelId(pub &'static str);

impl PanelId {
    pub const ASSETS: Self = Self("assets");
    pub const CHUNKS: Self = Self("chunks");
    pub const CONTROLS: Self = Self("controls");
    pub const ENVIRONMENT: Self = Self("environment");
    pub const GPU: Self = Self("gpu");
    pub const TIMELINE: Self = Self("timeline");

    const BUILTINS: [(Self, &'static str); 6] = [
        (Self::ASSETS, "Scenes & assets"),
        (Self::CHUNKS, "World partition"),
        (Self::CONTROLS, "Controls"),
        (Self::ENVIRONMENT, "Environment"),
        (Self::GPU, "GPU profiler"),
        (Self::TIMELINE, "Frame timeline"),
    ];

    /// Resolve a built-in name. Runtime plugins are additionally searched by the console.
    pub fn parse(name: &str) -> Option<Self> {
        Self::BUILTINS
            .iter()
            .find(|(id, _)| id.0.eq_ignore_ascii_case(name))
            .map(|&(id, _)| id)
    }
}

/// Pluggable Studio sidebar panel trait allowing apps and engine plugins to register
/// custom inspector/debugger tabs dynamically without modifying `engine-ui`.
pub trait StudioPanel: 'static {
    fn id(&self) -> PanelId;
    fn title(&self) -> &'static str;
    fn render(&mut self, snapshot: &TelemetrySnapshot, cmd_tx: &CommandSender) -> AnyElement;
}

pub(super) use engine_telemetry::mib;

/// A panel is shown only on explicit request. Share `console_focus` with the
/// host's input backend so the same keystroke cannot drive the game and edit a command.
#[derive(Clone, Debug, Default)]
pub struct StudioLaunchOptions {
    pub initial_tab: Option<PanelId>,
    pub console_focus: Arc<AtomicBool>,
    /// Cleanly exit after the engine and GPUI have both rendered live frames.
    pub auto_close_after_frames: Option<u64>,
}

/// Main Studio window. The Vulkan popup occupies only its layout slot above the console.
pub struct StudioView {
    bridge: UiBridge,
    viewport: Rc<dyn ViewportSurface>,
    focus_handle: FocusHandle,
    shadows_on: bool,
    denoise_on: bool,
    taa_on: bool,
    day_cycle_on: bool,
    tour_on: bool,
    active_tab: Option<PanelId>,
    console: console::Console,
    custom_panels: Vec<Box<dyn StudioPanel>>,
    env_controls: EnvironmentControls,
    assets_panel: scenes_assets::Panel,
    preview_window: Option<WindowHandle<preview_window::AssetPreviewView>>,
    last_preview_seq: u64,
    last_scene_revision: u64,
    project_session: Option<ProjectSessionId>,
    gpu_panel: gpu::Panel,
    partition: partition::Panel,
    last_extent: [u32; 2],
    last_notified_frame: u64,
    auto_close_after_frames: Option<u64>,
    ui_frames_rendered: u64,
}

impl StudioView {
    pub fn new_with_options(
        bridge: UiBridge,
        options: StudioLaunchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let viewport = create_viewport_surface(window).expect("create Vulkan ViewportSurface");
        let focus_handle = cx.focus_handle();
        cx.observe_window_bounds(window, |_, _, cx| cx.notify())
            .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            if let Some(view) = weak.upgrade() {
                view.update(cx, |this, cx| this.close_preview(cx));
            }
            true
        });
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
            console: console::Console::new(options.console_focus),
            custom_panels: Vec::new(),
            env_controls: EnvironmentControls::default(),
            assets_panel: scenes_assets::Panel::new(),
            preview_window: None,
            last_preview_seq: 0,
            last_scene_revision: 0,
            project_session: None,
            gpu_panel: gpu::Panel::default(),
            partition: partition::Panel::default(),
            last_extent: [0, 0],
            last_notified_frame: 0,
            auto_close_after_frames: options.auto_close_after_frames,
            ui_frames_rendered: 0,
        };
        view.publish_panel(cx);
        if view.active_tab == Some(PanelId::GPU) {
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
        if self.bridge.cmd_tx.send(command).is_err() {
            eprintln!("[Studio UI] Engine command receiver disconnected");
            return;
        }
        cx.notify();
    }

    fn publish_panel(&self, cx: &mut Context<Self>) {
        self.command(
            UiCommand::new(cmd::SetPanel(self.active_tab.map(|id| id.0))),
            cx,
        );
    }

    fn activate_tab(&mut self, tab: Option<PanelId>, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        let gpu = Some(PanelId::GPU);
        let gpu_changed = self.active_tab == gpu || tab == gpu;
        self.active_tab = tab;
        self.publish_panel(cx);
        if gpu_changed {
            self.gpu_panel.frozen = None;
            self.update_gpu_sampling();
        }
    }

    fn close_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.preview_window.take() {
            // A floating window can already have been closed by its own title bar.
            let _ = handle.update(cx, |_, w, _| w.remove_window());
        }
    }

    /// Open or focus the floating Asset Preview sub-window to inspect `summary`.
    pub(super) fn open_asset_preview(
        &mut self,
        session: ProjectSessionId,
        summary: SceneAssetSummary,
        cx: &mut Context<Self>,
    ) {
        if self.project_session != Some(session) {
            return;
        }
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
        match preview_window::AssetPreviewView::open_window(session, summary, cmd_tx, cx) {
            Ok(handle) => {
                self.preview_window = Some(handle);
                self.last_preview_seq = 0;
            }
            Err(e) => eprintln!("[Studio UI] Failed to open Asset Preview sub-window: {e:#}"),
        }
    }

    fn toggle_tour(&mut self, cx: &mut Context<Self>) {
        self.command(UiCommand::new(cmd::ToggleTour), cx);
    }

    fn schedule_frame(entity: WeakEntity<Self>, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            let Some(view) = entity.upgrade() else { return };
            let should_quit = view.update(cx, |this, cx| {
                if !this.bridge.is_connected() || this.poll_engine(window, cx) {
                    this.close_preview(cx);
                    return true;
                }
                false
            });
            if should_quit {
                window.remove_window();
                cx.quit();
            } else {
                Self::schedule_frame(entity, window);
            }
        });
    }

    fn poll_engine(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let snapshot = self.bridge.telemetry_rx.latest();
        let mut dirty = snapshot.time.frame_id != self.last_notified_frame;
        let mut console_dirty = self.console.controller_reply(snapshot.controller_reply);
        let mut scene_changed = false;
        if let Some(project) = snapshot.sections.get::<SceneProjectSnapshot>()
            && project.revision != self.last_scene_revision
        {
            self.last_scene_revision = project.revision;
            console_dirty |= self.console.project_event(project);
            if self.project_session != Some(project.session) {
                scene_changed = self.project_session.replace(project.session).is_some();
                window.set_window_title(&format!("Citadel Studio · {}", project.active_title));
            }
            dirty = true;
        }
        if snapshot.time.frame_id > 0 && dirty {
            self.last_notified_frame = snapshot.time.frame_id;
            self.tour_on = snapshot.tour_enabled;
            if let Some(ctrl) = snapshot.sections.get::<StudioControlState>() {
                self.shadows_on = ctrl.shadows_enabled;
                self.denoise_on = ctrl.denoise_enabled;
                self.taa_on = ctrl.taa_enabled;
                self.day_cycle_on = ctrl.day_cycle_enabled;
            }
            if let Some(env) = snapshot.sections.get::<EnvironmentControls>() {
                self.env_controls = *env;
            }
        }
        if scene_changed {
            self.close_preview(cx);
            self.gpu_panel.frozen = None;
            if self.active_tab == Some(PanelId::GPU) {
                self.update_gpu_sampling();
            }
        }
        if let Some(handle) = self.preview_window {
            let frame = self.bridge.preview_rx.latest().as_deref();
            let seq = frame.map_or(0, |f| f.seq);
            if seq != self.last_preview_seq {
                self.last_preview_seq = seq;
                if handle
                    .update(cx, |view, _, cx| view.apply_frame(frame, cx))
                    .is_err()
                {
                    self.preview_window = None;
                }
            }
        }
        if let Some(ext) = self.viewport.extent()
            && ext != self.last_extent
        {
            self.last_extent = ext;
            self.command(UiCommand::set_viewport_extent(ext), cx);
        }
        if self
            .auto_close_after_frames
            .is_some_and(|limit| self.last_notified_frame >= limit)
            && self.ui_frames_rendered >= 4
        {
            self.report_verification();
            return true;
        }
        // The native swapchain presents independently. Avoid rebuilding a static
        // console for each telemetry sample when no inspector is visible.
        if console_dirty
            || self.console.focus_changed()
            || (dirty && self.active_tab.is_some())
            || self.ui_frames_rendered < 4
        {
            cx.notify();
        }
        false
    }

    fn report_verification(&self) {
        let snapshot = self.bridge.telemetry_rx.current();
        let history = snapshot
            .sections
            .get::<engine_telemetry::FrameTimelineHistory>();
        println!(
            "[Studio UI] Live GPUI+Vulkan verified | engine_frame={} | ui_frames={} | fps={:.1} | tab={} | extent={}x{} | rdg_passes={} | gantt_bars={} | transient_saved={:.2} MiB (buf {:.2} MiB)",
            snapshot.time.frame_id,
            self.ui_frames_rendered,
            snapshot.fps,
            self.active_tab.map_or("none", |tab| tab.0),
            self.last_extent[0],
            self.last_extent[1],
            snapshot.rdg_executed_passes,
            history.map_or(0, |h| h.rdg.gantt.len()),
            history.map_or(0.0, |h| mib(h.rdg.transient_saved_bytes)),
            history.map_or(0.0, |h| mib(h.rdg.buffer_transient_saved_bytes)),
        );
    }
}

impl Drop for StudioView {
    fn drop(&mut self) {
        let _ = self.bridge.cmd_tx.send(UiCommand::shutdown());
    }
}

impl StudioView {
    fn render_panel(&mut self, id: PanelId, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = self.bridge.telemetry_rx.current();
        let (title, content) =
            if let Some(panel) = self.custom_panels.iter_mut().find(|p| p.id() == id) {
                (panel.title(), panel.render(t, &self.bridge.cmd_tx))
            } else {
                let title = PanelId::BUILTINS
                    .iter()
                    .find(|(panel, _)| *panel == id)
                    .map_or(id.0, |(_, title)| *title);
                let body = match id {
                    PanelId::ASSETS => self.render_scenes_assets_panel(t, cx).into_any_element(),
                    PanelId::CHUNKS => self.render_chunk_visualizer(t, cx).into_any_element(),
                    PanelId::CONTROLS => self.render_controls_panel(t, cx).into_any_element(),
                    PanelId::ENVIRONMENT => self.render_environment_panel(cx).into_any_element(),
                    PanelId::GPU => self.render_gpu_panel(cx).into_any_element(),
                    PanelId::TIMELINE => self.render_timeline_panel().into_any_element(),
                    _ => div()
                        .child(format!("Panel '{}' is unavailable.", id.0))
                        .into_any_element(),
                };
                (title, body)
            };

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .overflow_hidden()
            .gap(px(8.))
            .w(px((width * 0.32).clamp(364., 460.).min(width * 0.65)))
            .h_full()
            .p(px(12.))
            .bg(rgb(0x141a24))
            .text_size(px(12.))
            .text_color(rgb(0xc6d4e6))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .text_size(px(14.))
                    .text_color(rgb(0xf0f5ff))
                    .child(title)
                    .child(
                        div()
                            .id("hide-panel")
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(rgb(0x96acbe))
                            .hover(|s| s.text_color(rgb(0xffffff)))
                            .on_click(cx.listener(|this, _, _, cx| this.activate_tab(None, cx)))
                            .child("Hide"),
                    ),
            )
            .child(
                div()
                    .id(id.0)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_grow()
                            .flex_shrink_0()
                            // Give nested asset/entity lists and GPU timelines a useful
                            // viewport even when the inspector itself has to scroll.
                            .min_h(px(match id {
                                PanelId::ASSETS | PanelId::CHUNKS => 580.,
                                PanelId::GPU => 460.,
                                _ => 0.,
                            }))
                            .child(content),
                    ),
            )
            .into_any_element()
    }
}

impl Render for StudioView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ui_frames_rendered = self.ui_frames_rendered.saturating_add(1);
        let size = window.viewport_size();
        let width = f32::from(size.width);
        let mut body = div()
            .flex()
            .flex_1()
            .w_full()
            .min_h_0()
            .child(self.viewport.clone().element());
        if let Some(id) = self.active_tab {
            body = body.child(self.render_panel(id, width, cx));
        }
        div()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_console_key))
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x0b0f15))
            .child(body)
            .child(self.render_console(width, f32::from(size.height), cx))
    }
}

/// Launch interactive `gpui` Studio window with custom initial panel & optional auto-close frame count.
pub fn launch_gpui_studio_with_options(
    bridge: UiBridge,
    options: StudioLaunchOptions,
    on_viewport_ready: impl FnOnce(Rc<dyn ViewportSurface>) + 'static,
) {
    Application::new().run(move |cx: &mut App| {
        let mut initial = size(px(1440.), px(900.));
        if let Some(display) = cx.primary_display() {
            let screen = display.bounds().size;
            initial.width = initial.width.min(screen.width * 0.94);
            initial.height = initial.height.min(screen.height * 0.86);
        }
        let bounds = Bounds::centered(None, initial, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(600.), px(400.))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Citadel Studio");
                let entity = cx.new(|cx| StudioView::new_with_options(bridge, options, window, cx));
                let (vp, fh) =
                    entity.read_with(cx, |v, _| (v.viewport_surface(), v.focus_handle()));
                window.focus(&fh);
                on_viewport_ready(vp);
                StudioView::schedule_frame(entity.downgrade(), window);
                entity
            },
        )
        .expect("open gpui studio window");
        cx.activate(true);
    });
}
