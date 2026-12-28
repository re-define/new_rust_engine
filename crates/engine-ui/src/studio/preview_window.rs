//! Floating GPUI sub-window for interactive 3D/2D asset inspection (Mesh turntable,
//! Material shaderball, Texture channel inspector, and 3D Skeleton hierarchy).

use super::scenes_assets::{category_color, origin_color};
use engine_telemetry::{
    AssetCategory, AssetOriginKind, AssetPreviewFrame, AssetPreviewMode, AssetPreviewRequest,
    CommandSender, MaterialShapeMode, PreviewLightPreset, SceneAssetSummary, TextureChannelMode,
    UiCommand,
};
use gpui::{
    App, Bounds, Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, Pixels, Point, Render, RenderImage, ScrollDelta, ScrollWheelEvent, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions, div, img, prelude::*, px, rgb,
    size,
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const PREVIEW_WIDTH: u32 = 480;
const PREVIEW_HEIGHT: u32 = 360;

/// Process-wide monotonic sequence counter so reopening the sub-window never reuses `seq == 1`.
static NEXT_PREVIEW_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
enum DragMode {
    Orbit,
    Pan,
}

pub(super) struct AssetPreviewView {
    cmd_tx: CommandSender,
    asset: SceneAssetSummary,
    use_scene_material: bool,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    pan: [f32; 2],
    mode: AssetPreviewMode,
    light: PreviewLightPreset,
    tex_channel: TextureChannelMode,
    mat_shape: MaterialShapeMode,
    show_grid: bool,
    auto_spin: bool,
    drag: Option<(DragMode, Point<Pixels>)>,
    rendered_image: Option<Arc<RenderImage>>,
    stats_lines: Vec<String>,
    loading: bool,
}

impl AssetPreviewView {
    pub(super) fn open_window(
        asset: SceneAssetSummary,
        cmd_tx: CommandSender,
        cx: &mut App,
    ) -> anyhow::Result<WindowHandle<Self>> {
        let title = format!(
            "Asset Preview · {} [{}]",
            asset.display_name,
            asset.category.badge()
        );
        let bounds = Bounds::centered(None, size(px(540.0), px(570.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                focus: true,
                ..Default::default()
            },
            move |_window, cx| {
                cx.new(|cx| {
                    let mut view = Self {
                        cmd_tx,
                        asset,
                        use_scene_material: true,
                        yaw: 0.65,
                        pitch: 0.35,
                        zoom: 1.0,
                        pan: [0.0, 0.0],
                        mode: AssetPreviewMode::Shaded,
                        light: PreviewLightPreset::Studio,
                        tex_channel: TextureChannelMode::Rgba,
                        mat_shape: MaterialShapeMode::Sphere,
                        show_grid: true,
                        auto_spin: false,
                        drag: None,
                        rendered_image: None,
                        stats_lines: Vec::new(),
                        loading: true,
                    };
                    view.dispatch_request(cx);
                    view
                })
            },
        )
    }

    pub(super) fn set_asset(
        &mut self,
        asset: SceneAssetSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same_asset = self.asset.id == asset.id && self.asset.category == asset.category;
        self.asset = asset;
        if !same_asset {
            self.reset_camera_state();
            self.rendered_image = None;
            self.stats_lines.clear();
            self.loading = true;
        }
        window.set_window_title(&format!(
            "Asset Preview · {} [{}]",
            self.asset.display_name,
            self.asset.category.badge()
        ));
        self.dispatch_request(cx);
    }

    pub(super) fn apply_frame(
        &mut self,
        frame: Option<Arc<AssetPreviewFrame>>,
        cx: &mut Context<Self>,
    ) {
        let Some(frame) = frame else {
            self.rendered_image = None;
            self.loading = true;
            cx.notify();
            return;
        };
        if frame.asset_id != self.asset.id || frame.category != self.asset.category {
            return;
        }
        if frame.width == 0 || frame.height == 0 || frame.bgra8.is_empty() {
            self.rendered_image = None;
            self.stats_lines = frame.stats_lines.clone();
            self.loading = false;
            cx.notify();
            return;
        }
        if let Some(buf) =
            image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra8.clone())
        {
            let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
            self.rendered_image = Some(render_img);
            self.stats_lines = frame.stats_lines.clone();
            self.loading = false;
            cx.notify();
        }
    }

    fn reset_camera_state(&mut self) {
        self.yaw = 0.65;
        self.pitch = 0.35;
        self.zoom = 1.0;
        self.pan = [0.0, 0.0];
    }

    fn dispatch_request(&mut self, cx: &mut Context<Self>) {
        let seq = NEXT_PREVIEW_SEQ.fetch_add(1, Ordering::Relaxed);
        let material_override = if self.asset.category == AssetCategory::Mesh
            && self.use_scene_material
        {
            self.asset.preview_material_id
        } else {
            None
        };
        let req = AssetPreviewRequest {
            seq,
            asset_id: self.asset.id,
            category: self.asset.category,
            material_override,
            width: PREVIEW_WIDTH,
            height: PREVIEW_HEIGHT,
            yaw: self.yaw,
            pitch: self.pitch,
            zoom: self.zoom,
            pan: self.pan,
            mode: self.mode,
            light: self.light,
            tex_channel: self.tex_channel,
            mat_shape: self.mat_shape,
            show_grid: self.show_grid,
        };
        let _ = self.cmd_tx.send(UiCommand::request_asset_preview(req));
        cx.notify();
    }

    fn schedule_spin(entity: WeakEntity<Self>, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            if let Some(view) = entity.upgrade() {
                let keep_spinning = view.update(cx, |this, cx| {
                    if this.auto_spin && this.asset.category != AssetCategory::Texture {
                        this.yaw = (this.yaw + 0.022).rem_euclid(std::f32::consts::TAU);
                        this.dispatch_request(cx);
                        true
                    } else {
                        false
                    }
                });
                if keep_spinning {
                    Self::schedule_spin(entity, window);
                }
            }
        });
    }

    fn on_mouse_down(
        &mut self,
        mode: DragMode,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.click_count >= 2 && matches!(mode, DragMode::Orbit) {
            self.reset_camera_state();
            self.dispatch_request(cx);
            return;
        }
        self.auto_spin = false;
        self.drag = Some((mode, ev.position));
    }

    fn on_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((mode, last)) = self.drag else {
            return;
        };
        if ev.pressed_button.is_none() {
            self.drag = None;
            return;
        }
        let dx = f32::from(ev.position.x - last.x);
        let dy = f32::from(ev.position.y - last.y);
        if dx.abs() < 0.2 && dy.abs() < 0.2 {
            return;
        }
        self.drag = Some((mode, ev.position));
        match mode {
            DragMode::Orbit => {
                self.yaw = (self.yaw - dx * 0.012).rem_euclid(std::f32::consts::TAU);
                self.pitch = (self.pitch + dy * 0.010).clamp(-1.40, 1.40);
            }
            DragMode::Pan => {
                let scale = 0.005 / self.zoom.max(0.25);
                self.pan[0] = (self.pan[0] - dx * scale).clamp(-2.5, 2.5);
                self.pan[1] = (self.pan[1] + dy * scale).clamp(-2.5, 2.5);
            }
        }
        self.dispatch_request(cx);
    }

    fn on_mouse_up(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.drag = None;
    }

    fn on_scroll(
        &mut self,
        ev: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let steps = match ev.delta {
            ScrollDelta::Lines(d) => d.y,
            ScrollDelta::Pixels(d) => f32::from(d.y) / 40.0,
        };
        if steps.abs() > 1e-3 {
            let factor = (1.0 + steps * 0.12).clamp(0.7, 1.4);
            self.zoom = (self.zoom * factor).clamp(0.30, 6.0);
            self.dispatch_request(cx);
        }
    }
}

impl Drop for AssetPreviewView {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(UiCommand::close_asset_preview());
    }
}

impl Render for AssetPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cat = self.asset.category;
        let is_3d = cat != AssetCategory::Texture;

        let pill = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(3.0))
                .text_size(px(11.0))
                .bg(rgb(if active { 0x2a5a85 } else { 0x1b2433 }))
                .hover(|s| s.bg(rgb(0x344e70)))
                .text_color(rgb(0xe2e8f0))
                .child(label)
        };

        // Top header bar
        let mut header_actions = div().flex().items_center().gap(px(4.0));
        if cat == AssetCategory::Mesh || self.asset.manifest_asset_id.is_some() {
            let aid = self.asset.id;
            let mid = self.asset.manifest_asset_id.clone();
            header_actions = header_actions.child(
                pill("pv-place", "Place in Scene", false).on_click(cx.listener(
                    move |this, _, _, _| {
                        let _ = this
                            .cmd_tx
                            .send(UiCommand::spawn_asset_instance(aid, mid.clone()));
                    },
                )),
            );
        }
        if let Some(ref src) = self.asset.source_path {
            let src_clone = src.clone();
            header_actions = header_actions.child(
                pill("pv-reveal", "Reveal File", false).on_click(cx.listener(
                    move |_, _, _, cx| {
                        cx.reveal_path(&src_clone);
                    },
                )),
            );
        }

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .p(px(8.0))
            .bg(rgb(0x111722))
            .border_b_1()
            .border_color(rgb(0x1f2b3d))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .text_size(px(10.0))
                            .bg(rgb(category_color(cat)))
                            .text_color(rgb(0xf1f5f9))
                            .child(cat.badge()),
                    )
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .text_size(px(10.0))
                            .bg(rgb(origin_color(self.asset.origin)))
                            .text_color(rgb(0xf1f5f9))
                            .child(self.asset.origin.badge()),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(rgb(0xe8f1fc))
                            .child(self.asset.display_name.clone()),
                    ),
            )
            .child(header_actions);

        // Mode & lighting toolbar
        let mut toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(6.0))
            .bg(rgb(0x131a26));

        if cat == AssetCategory::Texture {
            for ch in TextureChannelMode::ALL {
                let id = match ch {
                    TextureChannelMode::Rgba => "pv-ch-rgba",
                    TextureChannelMode::Rgb => "pv-ch-rgb",
                    TextureChannelMode::Alpha => "pv-ch-a",
                    TextureChannelMode::Red => "pv-ch-r",
                    TextureChannelMode::Green => "pv-ch-g",
                    TextureChannelMode::Blue => "pv-ch-b",
                };
                toolbar = toolbar.child(
                    pill(id, ch.label(), self.tex_channel == ch).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.tex_channel = ch;
                            this.dispatch_request(cx);
                        },
                    )),
                );
            }
        } else {
            if matches!(cat, AssetCategory::Mesh | AssetCategory::Material) {
                for m in AssetPreviewMode::ALL {
                    let id = match m {
                        AssetPreviewMode::Shaded => "pv-m-shaded",
                        AssetPreviewMode::Wireframe => "pv-m-wire",
                        AssetPreviewMode::Normals => "pv-m-norm",
                        AssetPreviewMode::Albedo => "pv-m-albedo",
                        AssetPreviewMode::UvChecker => "pv-m-uv",
                    };
                    toolbar = toolbar.child(
                        pill(id, m.label(), self.mode == m).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.mode = m;
                                this.dispatch_request(cx);
                            },
                        )),
                    );
                }
            }
            if cat == AssetCategory::Material {
                for sh in MaterialShapeMode::ALL {
                    let id = match sh {
                        MaterialShapeMode::Sphere => "pv-sh-sphere",
                        MaterialShapeMode::Cube => "pv-sh-cube",
                        MaterialShapeMode::Plane => "pv-sh-plane",
                    };
                    toolbar = toolbar.child(
                        pill(id, sh.label(), self.mat_shape == sh).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.mat_shape = sh;
                                this.dispatch_request(cx);
                            },
                        )),
                    );
                }
            }
            for lp in PreviewLightPreset::ALL {
                let id = match lp {
                    PreviewLightPreset::Studio => "pv-l-studio",
                    PreviewLightPreset::Outdoor => "pv-l-out",
                    PreviewLightPreset::WarmKey => "pv-l-warm",
                    PreviewLightPreset::Rim => "pv-l-rim",
                };
                toolbar = toolbar.child(
                    pill(id, lp.label(), self.light == lp).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.light = lp;
                            this.dispatch_request(cx);
                        },
                    )),
                );
            }
            toolbar = toolbar
                .child(
                    pill("pv-grid", "Grid", self.show_grid).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.show_grid = !this.show_grid;
                            this.dispatch_request(cx);
                        },
                    )),
                )
                .child(
                    pill("pv-spin", "Spin", self.auto_spin).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.auto_spin = !this.auto_spin;
                            if this.auto_spin {
                                Self::schedule_spin(cx.entity().downgrade(), window);
                            }
                            cx.notify();
                        },
                    )),
                )
                .child(
                    pill("pv-reset", "Reset", false).on_click(cx.listener(|this, _, _, cx| {
                        this.reset_camera_state();
                        this.dispatch_request(cx);
                    })),
                );
            if cat == AssetCategory::Mesh && self.asset.preview_material_id.is_some() {
                toolbar = toolbar.child(
                    pill(
                        "pv-mat-mode",
                        if self.use_scene_material {
                            "Mat: Scene"
                        } else {
                            "Mat: Clay"
                        },
                        self.use_scene_material,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.use_scene_material = !this.use_scene_material;
                        this.dispatch_request(cx);
                    })),
                );
            }
        }

        // Interactive viewport canvas
        let mut canvas_box = div()
            .id("preview-canvas")
            .flex()
            .items_center()
            .justify_center()
            .flex_1()
            .min_h(px(320.0))
            .bg(rgb(0x0b0f16))
            .overflow_hidden();

        if is_3d {
            canvas_box = canvas_box
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev, w, cx| this.on_mouse_down(DragMode::Orbit, ev, w, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev, w, cx| this.on_mouse_down(DragMode::Pan, ev, w, cx)),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|this, ev, w, cx| this.on_mouse_down(DragMode::Pan, ev, w, cx)),
                )
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
                .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_scroll_wheel(cx.listener(Self::on_scroll));
        }

        if let Some(ref render_img) = self.rendered_image {
            canvas_box = canvas_box.child(
                img(Arc::clone(render_img))
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            canvas_box = canvas_box.child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(0x7c93b0))
                    .child(if self.loading {
                        "Rendering asset preview..."
                    } else {
                        "Preview unavailable for this asset."
                    }),
            );
        }

        // Metadata & source provenance footer
        let mut footer = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(8.0))
            .bg(rgb(0x111722))
            .border_t_1()
            .border_color(rgb(0x1f2b3d))
            .text_size(px(11.0))
            .text_color(rgb(0xb8c8dc));

        footer = footer.child(format!(
            "Key: {} · Scene Usage: {}x",
            self.asset.key, self.asset.usage_count
        ));
        let path_line = match (&self.asset.origin, &self.asset.display_path) {
            (AssetOriginKind::Local, Some(p)) => format!("Location: Local ({p})"),
            (AssetOriginKind::External, Some(p)) => format!("Location: External ({p})"),
            _ => "Location: Procedural (generated in-memory by scene builder)".to_owned(),
        };
        footer = footer.child(div().text_color(rgb(0x8da6c4)).child(path_line));
        for line in &self.stats_lines {
            footer = footer.child(line.clone());
        }
        if is_3d {
            footer = footer.child(
                div()
                    .mt(px(2.0))
                    .text_size(px(10.0))
                    .text_color(rgb(0x6e85a3))
                    .child("LMB Drag: Orbit · RMB/MMB Drag: Pan · Scroll: Zoom · Double-Click: Reset"),
            );
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x0b0f16))
            .text_color(rgb(0xdbe6f5))
            .child(header)
            .child(toolbar)
            .child(canvas_box)
            .child(footer)
    }
}
