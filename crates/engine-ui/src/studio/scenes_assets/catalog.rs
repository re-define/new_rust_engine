//! Scene asset catalog toolbar, category/origin filters, and individual asset row builders.

use super::action_btn;
use crate::studio::{
    StudioView,
    widgets::{self, category_color, origin_color},
};
use engine_telemetry::{AssetCategory, AssetOriginKind, SceneAssetSummary, SceneProjectSnapshot};
use gpui::{Context, Div, Stateful, div, prelude::*, px, rgb};

const MAX_RENDERED_ASSET_ROWS: usize = 160;

fn filter_btn(id: &'static str, active: bool, color: u32) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(5.0))
        .py(px(2.0))
        .rounded(px(3.0))
        .text_size(px(10.0))
        .bg(rgb(if active { color } else { 0x192230 }))
}

fn compact_badge(label: &'static str, bg: u32) -> Div {
    div()
        .px(px(4.0))
        .py(px(1.0))
        .rounded(px(2.0))
        .text_size(px(9.0))
        .bg(rgb(bg))
        .text_color(rgb(0xf1f5f9))
        .child(label)
}

fn row_btn(
    id: (&'static str, usize),
    label: &'static str,
    pad_x: f32,
    bg: u32,
    hover: u32,
    fg: u32,
) -> Stateful<Div> {
    widgets::hover_chip(id, label, bg, hover)
        .px(px(pad_x))
        .py(px(1.5))
        .text_size(px(9.5))
        .text_color(rgb(fg))
}

#[derive(Default)]
struct CatalogCounts {
    categories: [usize; AssetCategory::ALL.len()],
    local: usize,
    external: usize,
    procedural: usize,
    matched: usize,
}

impl CatalogCounts {
    fn record(&mut self, item: &SceneAssetSummary) {
        self.categories[item.category as usize] += 1;
        match item.origin {
            AssetOriginKind::Local => self.local += 1,
            AssetOriginKind::External => self.external += 1,
            AssetOriginKind::Procedural => self.procedural += 1,
        }
    }
}

impl StudioView {
    fn render_asset_filters(&self, counts: &CatalogCounts, cx: &Context<Self>) -> (Div, Div) {
        let mut cat_row = div().flex().flex_wrap().gap(px(3.0));
        cat_row = cat_row.child(
            filter_btn("cat-all", self.assets_panel.category.is_none(), 0x2a5a85)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.assets_panel.category = None;
                    cx.notify();
                }))
                .child(format!("All {}", counts.categories.iter().sum::<usize>())),
        );
        for c in AssetCategory::ALL {
            let id = match c {
                AssetCategory::Mesh => "cat-mesh",
                AssetCategory::Material => "cat-mat",
                AssetCategory::Texture => "cat-tex",
                AssetCategory::Skeleton => "cat-skel",
            };
            cat_row = cat_row.child(
                filter_btn(id, self.assets_panel.category == Some(c), category_color(c))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.assets_panel.category = Some(c);
                        cx.notify();
                    }))
                    .child(format!("{} {}", c.badge(), counts.categories[c as usize])),
            );
        }

        let mut origin_row = div().flex().flex_wrap().gap(px(3.0));
        for (id, label, target) in [
            ("orig-all", "All Origins".to_owned(), None),
            (
                "orig-local",
                format!("Local {}", counts.local),
                Some(AssetOriginKind::Local),
            ),
            (
                "orig-ext",
                format!("Ext {}", counts.external),
                Some(AssetOriginKind::External),
            ),
            (
                "orig-proc",
                format!("Proc {}", counts.procedural),
                Some(AssetOriginKind::Procedural),
            ),
        ] {
            origin_row = origin_row.child(
                filter_btn(
                    id,
                    self.assets_panel.origin == target,
                    target.map_or(0x2a5a85, origin_color),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.assets_panel.origin = target;
                    cx.notify();
                }))
                .child(label),
            );
        }
        origin_row = origin_row.child(
            filter_btn("orig-used-only", self.assets_panel.used_only, 0x26547c)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.assets_panel.used_only = !this.assets_panel.used_only;
                    cx.notify();
                }))
                .child("Used Only"),
        );

        (cat_row, origin_row)
    }

    fn asset_row_actions(proj: &SceneProjectSnapshot, idx: usize, cx: &Context<Self>) -> Div {
        let item = &proj.assets[idx];
        let mut row_actions = div().flex().items_center().gap(px(3.0)).child(
            row_btn(
                ("asset-pv", idx),
                "Preview",
                5.0,
                0x255078,
                0x326a9e,
                0xf1f5f9,
            )
            .on_click(Self::preview_click(proj, idx, cx)),
        );
        if let Some(p) = item.source_path.clone() {
            row_actions = row_actions.child(
                row_btn(("asset-dir", idx), "Dir", 4.0, 0x222c3d, 0x334157, 0xcbd5e1)
                    .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&p))),
            );
        }
        if let Some(mid) = item.manifest_asset_id.clone() {
            let session = proj.session;
            row_actions = row_actions.child(
                row_btn(("asset-rm", idx), "×", 4.0, 0x542026, 0x752c35, 0xfecaca).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.command(session.remove_asset_reference(mid.clone()), cx);
                    }),
                ),
            );
        }

        row_actions
    }

    fn render_asset_row(
        proj: &SceneProjectSnapshot,
        idx: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let item = &proj.assets[idx];
        let mut card = div()
            .id(("asset-row", item.id.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(5.0))
            .rounded(px(3.0))
            .bg(rgb(0x141c28))
            .hover(|s| s.bg(rgb(0x1a2536)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(
                        div()
                            .id(("asset-title", idx))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .on_click(Self::preview_click(proj, idx, cx))
                            .child(compact_badge(
                                item.category.badge(),
                                category_color(item.category),
                            ))
                            .child(compact_badge(
                                item.origin.badge(),
                                origin_color(item.origin),
                            ))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(0xe2e8f0))
                                    .child(truncate_label(&item.display_name, 22)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgb(0x7cc4fa))
                            .child(format!("{}x", item.usage_count)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgb(0x8ea3bd))
                            .child(truncate_label(&item.detail_line, 30)),
                    )
                    .child(Self::asset_row_actions(proj, idx, cx)),
            );

        if let Some(ref p) = item.display_path {
            card = card.child(
                div()
                    .text_size(px(9.0))
                    .text_color(rgb(if item.file_exists { 0x6d84a1 } else { 0xf87171 }))
                    .child(truncate_tail(p, 46)),
            );
        }
        card
    }

    pub(super) fn render_scene_assets_section(
        &self,
        proj: &SceneProjectSnapshot,
        cx: &Context<Self>,
    ) -> Div {
        let session = proj.session;
        let asset_actions = div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                action_btn("asset-link-ext", "+ Link External", 0x6b4314).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_add_asset(session, false, cx);
                    },
                )),
            )
            .child(
                action_btn("asset-import-local", "+ Import Local", 0x1c5736).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_add_asset(session, true, cx);
                    },
                )),
            )
            .child(
                action_btn("asset-mount-root", "+ Mount Root", 0x233349).on_click(cx.listener(
                    move |_, _, _, cx| {
                        Self::prompt_add_asset_root(session, cx);
                    },
                )),
            );

        let mut asset_scroll = widgets::scroll_well("scene-assets-scroll", 3.0)
            .flex_1()
            .min_h(px(140.0));

        let mut counts = CatalogCounts::default();
        for (index, item) in proj.assets.iter().enumerate() {
            counts.record(item);
            if self
                .assets_panel
                .category
                .is_some_and(|c| item.category != c)
                || self.assets_panel.origin.is_some_and(|o| item.origin != o)
                || (self.assets_panel.used_only && item.usage_count == 0)
            {
                continue;
            }
            if counts.matched < MAX_RENDERED_ASSET_ROWS {
                asset_scroll = asset_scroll.child(Self::render_asset_row(proj, index, cx));
            }
            counts.matched += 1;
        }
        let total_matching = counts.matched;
        let (cat_row, origin_row) = self.render_asset_filters(&counts, cx);
        if total_matching == 0 {
            asset_scroll = asset_scroll.child(
                div()
                    .p(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(0x6c829e))
                    .child("No matching assets. Use '+ Link External' or '+ Import Local' above to add assets."),
            );
        } else if total_matching > MAX_RENDERED_ASSET_ROWS {
            asset_scroll = asset_scroll.child(
                div()
                    .p(px(4.0))
                    .text_size(px(10.0))
                    .text_color(rgb(0x7c93b0))
                    .child(format!(
                        "Showing {MAX_RENDERED_ASSET_ROWS} of {total_matching} assets (use category/origin filters to narrow)"
                    )),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        widgets::section_heading(format!("SCENE ASSETS ({total_matching})"))
                            .text_size(px(11.0)),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(rgb(0x7c93b0))
                            .child("Click Preview for 3D/2D sub-window"),
                    ),
            )
            .child(asset_actions)
            .child(cat_row)
            .child(origin_row)
            .child(asset_scroll)
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut iter = s.char_indices();
    let keep = max_chars.saturating_sub(1);
    if let Some((cut, _)) = iter.nth(keep)
        && (max_chars == 0 || iter.next().is_some())
    {
        let mut out = String::with_capacity(cut + '…'.len_utf8());
        out.push_str(&s[..cut]);
        out.push('…');
        return out;
    }
    s.to_owned()
}

fn truncate_tail(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return if s.is_empty() {
            String::new()
        } else {
            "…".to_owned()
        };
    }
    let keep = max_chars - 1;
    if keep == 0 {
        return if s.chars().nth(1).is_some() {
            "…".to_owned()
        } else {
            s.to_owned()
        };
    }
    let mut rev = s.char_indices().rev();
    if let Some((tail_start, _)) = rev.nth(keep - 1)
        && rev.next().is_some()
        && rev.next().is_some()
    {
        let tail = &s[tail_start..];
        let mut out = String::with_capacity('…'.len_utf8() + tail.len());
        out.push('…');
        out.push_str(tail);
        return out;
    }
    s.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_and_tail_truncation_preserve_utf8_boundaries() {
        assert_eq!(truncate_label("", 0), "");
        assert_eq!(truncate_label("a", 0), "…");
        assert_eq!(truncate_label("a", 1), "a");
        assert_eq!(truncate_label("ab", 1), "…");
        assert_eq!(truncate_label("abc", 3), "abc");
        assert_eq!(truncate_label("abcd", 3), "ab…");
        assert_eq!(truncate_label("你好世界", 3), "你好…");

        assert_eq!(truncate_tail("", 0), "");
        assert_eq!(truncate_tail("a", 0), "…");
        assert_eq!(truncate_tail("a", 1), "a");
        assert_eq!(truncate_tail("ab", 1), "…");
        assert_eq!(truncate_tail("abc", 3), "abc");
        assert_eq!(truncate_tail("abcd", 3), "…cd");
        assert_eq!(truncate_tail("你好世界", 3), "…世界");
    }
}
