mod console;
mod controls;
mod environment;
mod gpu;
mod partition;
mod preview;
mod preview_window;
mod scenes_assets;
mod timeline;
mod widgets;

use crate::viewport::{ViewportSurface, create_viewport_surface};
use engine_telemetry::{
    CommandSender, EnvironmentControls, ProjectSessionId, SceneProjectSnapshot, StudioControlState,
    TelemetrySnapshot, UiBridge, UiCommand, commands as cmd,
};
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, IntoElement, Render, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use std::{
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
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

    fn needs_refresh(
        self,
        frame_changed: bool,
        project_changed: bool,
        mut plugins: impl Iterator<Item = Self>,
    ) -> bool {
        // The built-in asset catalog only reads SceneProjectSnapshot. A plugin
        // registered under the same id can still inspect every frame.
        project_changed || (frame_changed && (self != Self::ASSETS || plugins.any(|id| id == self)))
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

#[derive(Default)]
struct ProjectVersion {
    session: Option<ProjectSessionId>,
    revision: u64,
}

impl ProjectVersion {
    fn changed(&self, project: &SceneProjectSnapshot) -> bool {
        self.session != Some(project.session) || self.revision != project.revision
    }
}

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
    preview: preview::Preview,
    project: ProjectVersion,
    gpu_panel: gpu::Panel,
    partition: partition::Panel,
    last_extent: [u32; 2],
    last_notified_frame: u64,
    auto_close_after_frames: Option<u64>,
    ui_frames_rendered: u64,
    closing: bool,
}

impl StudioView {
    pub fn new_with_options(
        bridge: UiBridge,
        options: StudioLaunchOptions,
        viewport: Rc<dyn ViewportSurface>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.observe_window_bounds(window, |_, _, cx| cx.notify())
            .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let Some(view) = weak.upgrade() else {
                return true;
            };
            view.update(cx, |this, cx| this.request_shutdown(cx));
            // Keep pumping Win32 messages until the game thread has dropped the swapchain.
            false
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
            preview: preview::Preview::Closed,
            project: ProjectVersion::default(),
            gpu_panel: gpu::Panel::default(),
            partition: partition::Panel::default(),
            last_extent: [0, 0],
            last_notified_frame: 0,
            auto_close_after_frames: options.auto_close_after_frames,
            ui_frames_rendered: 0,
            closing: false,
        };
        Self::observe_engine(window, cx);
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

    fn request_shutdown(&mut self, cx: &mut Context<Self>) {
        if !self.closing {
            self.closing = true;
            self.close_preview(cx);
            if self.bridge.is_connected() {
                self.command(UiCommand::shutdown(), cx);
            }
        }
    }

    // A minimized GPUI window stops getting display callbacks. The native
    // swapchain is independent, so consume telemetry and shutdown on a timer
    // without requesting a repaint for each poll.
    fn observe_engine(window: &Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |owner, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let Some(view) = owner.upgrade() else { break };
                let result = cx.update(|window, app| {
                    view.update(app, |this, cx| {
                        if !this.bridge.is_connected() {
                            this.close_preview(cx);
                            window.remove_window();
                            cx.quit();
                            return false;
                        }
                        if !this.closing && this.poll_engine(window, cx) {
                            this.request_shutdown(cx);
                        }
                        true
                    })
                });
                if !matches!(result, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll_engine(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let snapshot = self.bridge.telemetry_rx.latest();
        let frame_changed = snapshot.time.frame_id != self.last_notified_frame;
        let mut console_dirty = self.console.console_reply(
            snapshot
                .console_reply
                .as_ref()
                .map(|(n, msg)| (*n, msg.as_ref())),
        );
        let mut scene_changed = false;
        let mut project_changed = false;
        if let Some(project) = snapshot.sections.get::<SceneProjectSnapshot>()
            && self.project.changed(project)
        {
            self.project.revision = project.revision;
            console_dirty |= self.console.project_event(project);
            if self.project.session != Some(project.session) {
                scene_changed = self.project.session.replace(project.session).is_some();
                window.set_window_title(&format!("Citadel Studio · {}", project.active_title));
            }
            project_changed = true;
        }
        if snapshot.time.frame_id > 0 && (frame_changed || project_changed) {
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
        self.poll_preview(cx);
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
            || self.active_tab.is_some_and(|tab| {
                tab.needs_refresh(
                    frame_changed,
                    project_changed,
                    self.custom_panels.iter().map(|panel| panel.id()),
                )
            })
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
                            .flex_grow(1.0)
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
    on_viewport_ready: impl FnOnce(anyhow::Result<Rc<dyn ViewportSurface>>) + 'static,
) {
    gpui_platform::application().run(move |cx: &mut App| {
        let mut initial = size(px(1440.), px(900.));
        if let Some(display) = cx.primary_display() {
            let screen = display.bounds().size;
            initial.width = initial.width.min(screen.width * 0.94);
            initial.height = initial.height.min(screen.height * 0.86);
        }
        let bounds = Bounds::centered(None, initial, cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(600.), px(400.))),
                // Keep the shell hidden until both native and GPUI windows exist.
                show: false,
                ..Default::default()
            },
            |_, cx| cx.new(|_| gpui::Empty),
        );
        cx.spawn(async move |cx| {
            let viewport = opening.await.and_then(|handle| {
                handle.update(cx, |_, window, app| {
                    let surface = create_viewport_surface(window)?;
                    window.set_window_title("Citadel Studio");
                    let entity = window.replace_root(app, |window, cx| {
                        StudioView::new_with_options(bridge, options, surface, window, cx)
                    });
                    let focus = entity.read(app).focus_handle();
                    window.focus(&focus, app);
                    window.activate_window();
                    Ok(entity.read(app).viewport_surface())
                })?
            });
            let opened = viewport.is_ok();
            on_viewport_ready(viewport);
            cx.update(|app| {
                if opened {
                    app.activate(true);
                } else {
                    app.quit();
                }
            });
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_builtin_catalog_skips_frame_only_refreshes_and_reloads_invalidate_it() {
        let (mut ui, mut engine) = engine_telemetry::create_ui_bridge();
        let mut seen = ProjectVersion::default();
        let mut updates = Vec::new();
        for (frame_id, session, revision) in [(1, 1, 0), (2, 1, 0), (3, 1, 1), (3, 2, 1)] {
            let slot = engine.telemetry_tx.write_slot_mut();
            slot.time.frame_id = frame_id;
            slot.sections.insert(SceneProjectSnapshot {
                session: ProjectSessionId(session),
                revision,
                ..Default::default()
            });
            engine.telemetry_tx.publish();
            let prior = ui.telemetry_rx.current().time.frame_id;
            let snapshot = ui.telemetry_rx.latest();
            let frame_changed = prior != snapshot.time.frame_id;
            let project = snapshot.sections.get::<SceneProjectSnapshot>().unwrap();
            let changed = seen.changed(project);
            let assets = PanelId::ASSETS;
            updates.push(assets.needs_refresh(frame_changed, changed, [PanelId::GPU].into_iter()));
            assert!(assets.needs_refresh(frame_changed, changed, [assets].into_iter()));
            assert!(PanelId::GPU.needs_refresh(frame_changed, changed, std::iter::empty()));
            seen.session = Some(project.session);
            seen.revision = project.revision;
        }
        assert_eq!(updates, [true, false, true, true]);
    }
}
