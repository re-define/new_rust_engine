//! Shared Studio UI building blocks and asset badge palette.

use engine_telemetry::{AssetCategory, AssetOriginKind};
use gpui::{Div, ElementId, IntoElement, Stateful, div, prelude::*, px, rgb};
use std::path::Path;

pub(super) fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(super) fn origin_color(origin: AssetOriginKind) -> u32 {
    match origin {
        AssetOriginKind::Local => 0x1e5a38,
        AssetOriginKind::External => 0x7a4c14,
        AssetOriginKind::Procedural => 0x2c3648,
    }
}

pub(super) fn category_color(cat: AssetCategory) -> u32 {
    match cat {
        AssetCategory::Mesh => 0x234f7a,
        AssetCategory::Material => 0x5c3478,
        AssetCategory::Texture => 0x1e606b,
        AssetCategory::Skeleton => 0x6b3a3a,
    }
}

/// Blue uppercase inspector section title (`#7cc4fa`).
pub(super) fn section_heading(title: impl IntoElement) -> Div {
    div().text_color(rgb(0x7cc4fa)).child(title)
}

/// Rounded dark surface card (`rounded(4)`, `p(padding)`, `bg(bg)`).
pub(super) fn card(bg: u32, padding: f32) -> Div {
    div().p(px(padding)).rounded(px(4.0)).bg(rgb(bg))
}

/// Dark scrollable list container (`bg(0x0c1118)`, `p(4)`, `rounded(4)`).
pub(super) fn scroll_well(id: impl Into<ElementId>, gap: f32) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(gap))
        .overflow_y_scroll()
        .p(px(4.0))
        .rounded(px(4.0))
        .bg(rgb(0x0c1118))
}

/// Standard 10 px pill badge (`px(5)`, `py(1)`, `rounded(3)`).
pub(super) fn badge(label: impl IntoElement, bg: u32, fg: u32) -> Div {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .text_size(px(10.0))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .child(label)
}

/// Clickable rounded chip with hover color transition.
pub(super) fn hover_chip(
    id: impl Into<ElementId>,
    label: impl IntoElement,
    bg: u32,
    hover: u32,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .rounded(px(3.0))
        .bg(rgb(bg))
        .hover(move |s| s.bg(rgb(hover)))
        .child(label)
}
