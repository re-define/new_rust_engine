//! UI section builders for the floating 3D/2D asset preview window.

use super::{AssetPreviewView, DragMode};
use crate::studio::widgets::{self, category_color, origin_color};
use engine_telemetry::{
    AssetCategory, AssetOriginKind, AssetPreviewMode, MaterialShapeMode, PreviewLightPreset,
    TextureChannelMode,
};
use gpui::{
    Context, Div, ElementId, MouseButton, ObjectFit, Stateful, div, img, prelude::*, px, rgb,
};
use std::sync::Arc;

fn pill(id: impl Into<ElementId>, label: &'static str, active: bool) -> Stateful<Div> {
    widgets::hover_chip(
        id,
        label,
        if active { 0x2a5a85 } else { 0x1b2433 },
        0x344e70,
    )
    .px(px(7.0))
    .py(px(3.0))
    .text_size(px(11.0))
    .text_color(rgb(0xe2e8f0))
}

fn option_pills<T: Copy + PartialEq + 'static>(
    prefix: &'static str,
    options: &[T],
    selected: T,
    label: fn(T) -> &'static str,
    set: fn(&mut AssetPreviewView, T),
    cx: &Context<AssetPreviewView>,
) -> impl Iterator<Item = Stateful<Div>> {
    options.iter().enumerate().map(move |(idx, &opt)| {
        pill((prefix, idx), label(opt), selected == opt).on_click(cx.listener(
            move |this, _, _, cx| {
                set(this, opt);
                this.dispatch_request(cx);
            },
        ))
    })
}

impl AssetPreviewView {
    pub(super) fn header(&self, cx: &Context<Self>) -> Div {
        let cat = self.asset.category;
        let mut header_actions = div().flex().items_center().gap(px(4.0));
        if let Some(ref src) = self.asset.source_path {
            let src_clone = src.clone();
            header_actions =
                header_actions.child(pill("pv-reveal", "Reveal File", false).on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.reveal_path(&src_clone);
                    }),
                ));
        }

        div()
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
                    .child(widgets::badge(cat.badge(), category_color(cat), 0xf1f5f9))
                    .child(widgets::badge(
                        self.asset.origin.badge(),
                        origin_color(self.asset.origin),
                        0xf1f5f9,
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(rgb(0xe8f1fc))
                            .child(self.asset.display_name.clone()),
                    ),
            )
            .child(header_actions)
    }

    pub(super) fn toolbar(&self, cx: &Context<Self>) -> Div {
        let cat = self.asset.category;
        let mut toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(6.0))
            .bg(rgb(0x131a26));

        if cat == AssetCategory::Texture {
            return toolbar.children(option_pills(
                "pv-ch",
                &TextureChannelMode::ALL,
                self.tex_channel,
                TextureChannelMode::label,
                |this, ch| this.tex_channel = ch,
                cx,
            ));
        }

        if matches!(cat, AssetCategory::Mesh | AssetCategory::Material) {
            toolbar = toolbar.children(option_pills(
                "pv-m",
                &AssetPreviewMode::ALL,
                self.mode,
                AssetPreviewMode::label,
                |this, m| this.mode = m,
                cx,
            ));
        }
        if cat == AssetCategory::Material {
            toolbar = toolbar.children(option_pills(
                "pv-sh",
                &MaterialShapeMode::ALL,
                self.mat_shape,
                MaterialShapeMode::label,
                |this, sh| this.mat_shape = sh,
                cx,
            ));
        }
        toolbar = toolbar
            .children(option_pills(
                "pv-l",
                &PreviewLightPreset::ALL,
                self.light,
                PreviewLightPreset::label,
                |this, lp| this.light = lp,
                cx,
            ))
            .child(
                pill("pv-grid", "Grid", self.show_grid).on_click(cx.listener(|this, _, _, cx| {
                    this.show_grid = !this.show_grid;
                    this.dispatch_request(cx);
                })),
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
        toolbar
    }

    pub(super) fn canvas(&self, cx: &Context<Self>) -> Stateful<Div> {
        let mut canvas_box = div()
            .id("preview-canvas")
            .flex()
            .items_center()
            .justify_center()
            .flex_1()
            .min_h(px(320.0))
            .bg(rgb(0x0b0f16))
            .overflow_hidden();

        if self.asset.category != AssetCategory::Texture {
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
                .on_scroll(cx.listener(Self::on_scroll));
        }

        if let Some(ref render_img) = self.rendered_image {
            canvas_box = canvas_box.child(
                img(Arc::clone(render_img))
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Contain),
            );
        } else {
            canvas_box =
                canvas_box.child(div().text_size(px(12.0)).text_color(rgb(0x7c93b0)).child(
                    if self.loading {
                        "Rendering asset preview..."
                    } else {
                        "Preview unavailable for this asset."
                    },
                ));
        }

        canvas_box
    }

    pub(super) fn footer(&self) -> Div {
        let mut footer = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(8.0))
            .bg(rgb(0x111722))
            .border_t_1()
            .border_color(rgb(0x1f2b3d))
            .text_size(px(11.0))
            .text_color(rgb(0xb8c8dc))
            .child(format!(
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
        if self.asset.category != AssetCategory::Texture {
            footer = footer.child(
                div()
                    .mt(px(2.0))
                    .text_size(px(10.0))
                    .text_color(rgb(0x6e85a3))
                    .child(
                        "LMB Drag: Orbit · RMB/MMB Drag: Pan · Scroll: Zoom · Double-Click: Reset",
                    ),
            );
        }

        footer
    }
}
