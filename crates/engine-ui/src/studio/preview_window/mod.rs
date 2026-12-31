//! Floating GPUI sub-window for interactive 3D/2D asset inspection (Mesh turntable,
//! Material shaderball, Texture channel inspector, and 3D Skeleton hierarchy).

mod render;

use engine_telemetry::{
    AssetCategory, AssetPreviewFrame, AssetPreviewMode, AssetPreviewRequest, CommandSender,
    MaterialShapeMode, PreviewLightPreset, ProjectSessionId, SceneAssetSummary, TextureChannelMode,
};
use gpui::{
    App, Bounds, Context, IntoElement, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Render, RenderImage, ScrollDelta, ScrollEvent, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const PREVIEW_WIDTH: u32 = 480;
const PREVIEW_HEIGHT: u32 = 360;

fn preview_image(frame: &AssetPreviewFrame) -> anyhow::Result<Option<Arc<RenderImage>>> {
    if frame.width == 0 && frame.height == 0 && frame.bgra8.is_empty() {
        return Ok(None);
    }
    // This window only requests one fixed extent. Reject truncated, padded or
    // oversized replies before cloning their pixel storage for GPUI.
    anyhow::ensure!(
        (frame.width, frame.height) == (PREVIEW_WIDTH, PREVIEW_HEIGHT)
            && frame.bgra8.len() == (PREVIEW_WIDTH * PREVIEW_HEIGHT * 4) as usize,
        "Invalid preview frame {} ({}x{}, {} BGRA8 bytes)",
        frame.seq,
        frame.width,
        frame.height,
        frame.bgra8.len(),
    );
    let buf = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra8.clone())
        .ok_or_else(|| anyhow::anyhow!("Cannot decode preview frame {}", frame.seq))?;
    Ok(Some(Arc::new(RenderImage::new(vec![image::Frame::new(
        buf,
    )]))))
}

/// Process-wide monotonic sequence counter so reopening the sub-window never reuses `seq == 1`.
static NEXT_PREVIEW_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
enum DragMode {
    Orbit,
    Pan,
}

#[derive(Clone, Copy)]
struct PreviewCamera {
    yaw: f32,
    pitch: f32,
    zoom: f32,
    pan: [f32; 2],
}

impl Default for PreviewCamera {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            pitch: 0.35,
            zoom: 1.0,
            pan: [0.0, 0.0],
        }
    }
}

fn window_title(asset: &SceneAssetSummary) -> String {
    format!(
        "Asset Preview · {} [{}]",
        asset.display_name,
        asset.category.badge()
    )
}

pub(super) struct AssetPreviewView {
    cmd_tx: CommandSender,
    session: ProjectSessionId,
    asset: SceneAssetSummary,
    // Reject in-flight frames from a previous window, even when its asset ID is reused.
    first_request: u64,
    use_scene_material: bool,
    camera: PreviewCamera,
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
        session: ProjectSessionId,
        asset: SceneAssetSummary,
        cmd_tx: CommandSender,
        cx: &mut App,
    ) -> gpui::Task<anyhow::Result<WindowHandle<Self>>> {
        let title = window_title(&asset);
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
                cx.new(|_| Self {
                    cmd_tx,
                    session,
                    asset,
                    first_request: NEXT_PREVIEW_SEQ.load(Ordering::Relaxed),
                    use_scene_material: true,
                    camera: PreviewCamera::default(),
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
            self.first_request = NEXT_PREVIEW_SEQ.load(Ordering::Relaxed);
            self.reset_camera_state();
            self.drag = None;
            if self.asset.category == AssetCategory::Texture {
                self.auto_spin = false;
            }
            self.rendered_image = None;
            self.stats_lines.clear();
            self.loading = true;
        }
        window.set_window_title(&window_title(&self.asset));
        self.dispatch_request(cx);
    }

    pub(super) fn apply_frame(
        &mut self,
        frame: Option<&AssetPreviewFrame>,
        cx: &mut Context<Self>,
    ) {
        let Some(frame) = frame else {
            self.rendered_image = None;
            self.stats_lines.clear();
            self.loading = true;
            cx.notify();
            return;
        };
        if frame.seq < self.first_request
            || frame.asset_id != self.asset.id
            || frame.category != self.asset.category
        {
            return;
        }
        match preview_image(frame) {
            Ok(image) => {
                self.stats_lines.clone_from(&frame.stats_lines);
                self.rendered_image = image;
            }
            Err(error) => {
                self.rendered_image = None;
                self.stats_lines = vec![error.to_string()];
                self.auto_spin = false;
            }
        }
        self.loading = false;
        cx.notify();
    }

    fn reset_camera_state(&mut self) {
        self.camera = PreviewCamera::default();
    }

    pub(super) fn dispatch_request(&mut self, cx: &mut Context<Self>) {
        let seq = NEXT_PREVIEW_SEQ.fetch_add(1, Ordering::Relaxed);
        let material_override =
            if self.asset.category == AssetCategory::Mesh && self.use_scene_material {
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
            yaw: self.camera.yaw,
            pitch: self.camera.pitch,
            zoom: self.camera.zoom,
            pan: self.camera.pan,
            mode: self.mode,
            light: self.light,
            tex_channel: self.tex_channel,
            mat_shape: self.mat_shape,
            show_grid: self.show_grid,
        };
        if self
            .cmd_tx
            .send(self.session.request_asset_preview(req))
            .is_err()
        {
            self.loading = false;
            self.auto_spin = false;
            self.rendered_image = None;
            self.stats_lines = vec!["Preview worker disconnected".into()];
        }
        cx.notify();
    }

    fn schedule_spin(entity: WeakEntity<Self>, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            if let Some(view) = entity.upgrade() {
                let keep_spinning = view.update(cx, |this, cx| {
                    if this.auto_spin && this.asset.category != AssetCategory::Texture {
                        this.camera.yaw =
                            (this.camera.yaw + 0.022).rem_euclid(std::f32::consts::TAU);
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

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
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
                self.camera.yaw = (self.camera.yaw - dx * 0.012).rem_euclid(std::f32::consts::TAU);
                self.camera.pitch = (self.camera.pitch + dy * 0.010).clamp(-1.40, 1.40);
            }
            DragMode::Pan => {
                let scale = 0.005 / self.camera.zoom.max(0.25);
                self.camera.pan[0] = (self.camera.pan[0] - dx * scale).clamp(-2.5, 2.5);
                self.camera.pan[1] = (self.camera.pan[1] + dy * scale).clamp(-2.5, 2.5);
            }
        }
        self.dispatch_request(cx);
    }

    fn on_mouse_up(&mut self, _ev: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.drag = None;
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let steps = match ev.delta {
            ScrollDelta::Lines(d) => d.y,
            ScrollDelta::Pixels(d) => f32::from(d.y) / 40.0,
        };
        if steps.abs() > 1e-3 {
            let factor = (1.0 + steps * 0.12).clamp(0.7, 1.4);
            self.camera.zoom = (self.camera.zoom * factor).clamp(0.30, 6.0);
            self.dispatch_request(cx);
        }
    }
}

impl Drop for AssetPreviewView {
    fn drop(&mut self) {
        // The engine may already have shut down when GPUI drops the last window.
        let _ = self.cmd_tx.send(self.session.close_asset_preview());
    }
}

impl Render for AssetPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x0b0f16))
            .text_color(rgb(0xdbe6f5))
            .child(self.header(cx))
            .child(self.toolbar(cx))
            .child(self.canvas(cx))
            .child(self.footer())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_accepts_exact_bgra_and_unavailable_sentinel_only() -> anyhow::Result<()> {
        let mut frame = AssetPreviewFrame {
            seq: 42,
            asset_id: Default::default(),
            category: AssetCategory::Texture,
            width: 0,
            height: 0,
            bgra8: Vec::new(),
            stats_lines: vec!["unavailable".into()],
        };
        assert!(preview_image(&frame)?.is_none());
        frame.width = PREVIEW_WIDTH;
        assert!(preview_image(&frame).is_err());
        frame.height = PREVIEW_HEIGHT;
        let len = (PREVIEW_WIDTH * PREVIEW_HEIGHT * 4) as usize;
        frame.bgra8.resize(len - 1, 16);
        assert!(preview_image(&frame).is_err());
        frame.bgra8.push(255);
        frame.bgra8[..4].copy_from_slice(&[11, 57, 245, 255]);
        let image = preview_image(&frame)?.unwrap();
        assert_eq!(image.as_bytes(0), Some(frame.bgra8.as_slice()));
        frame.bgra8.push(0);
        assert!(preview_image(&frame).is_err());
        frame.width = u32::MAX;
        frame.height = u32::MAX;
        frame.bgra8.clear();
        assert!(preview_image(&frame).is_err());
        Ok(())
    }
}
