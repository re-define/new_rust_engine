//! Interactive Look-Dev Environment Panel (Time of Day, Exposure EV, Fog, Clouds, Wind,
//! Debug View Mode switcher, and live Shader Reload trigger).

use super::{StudioView, UiCommand};
use engine_telemetry::{DebugViewMode, EnvironmentControls};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};

impl StudioView {
    fn emit_environment(&mut self, next: EnvironmentControls, cx: &mut Context<Self>) {
        self.env_controls = next;
        self.command(UiCommand::set_environment(next), cx);
    }

    pub(super) fn render_environment_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let env = self.env_controls;
        let btn = |id: &'static str, label: &'static str, bg: u32| {
            div()
                .id(id)
                .cursor_pointer()
                .rounded(px(4.0))
                .bg(rgb(bg))
                .px(px(7.0))
                .py(px(3.0))
                .hover(|s| s.bg(rgb(0x344c6b)))
                .child(label)
        };

        let stepper_row = |label: String,
                           minus_id: &'static str,
                           plus_id: &'static str,
                           on_minus: fn(&mut Self, &mut Context<Self>),
                           on_plus: fn(&mut Self, &mut Context<Self>)| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .p(px(5.0))
                .rounded(px(4.0))
                .bg(rgb(0x0f151f))
                .child(div().text_color(rgb(0xdbe6f5)).child(label))
                .child(
                    div()
                        .flex()
                        .gap(px(4.0))
                        .child(
                            btn(minus_id, " − ", 0x1e2a3a)
                                .on_click(cx.listener(move |this, _, _, cx| on_minus(this, cx))),
                        )
                        .child(
                            btn(plus_id, " + ", 0x1e2a3a)
                                .on_click(cx.listener(move |this, _, _, cx| on_plus(this, cx))),
                        ),
                )
        };

        let mut presets = div().flex().gap(px(4.0));
        for (id, label, hour) in [
            ("tod-dawn", "Dawn", 6.5f32),
            ("tod-noon", "Noon", 12.5),
            ("tod-golden", "Golden", 17.2),
            ("tod-night", "Night", 22.5),
        ] {
            let active = (env.hour_of_day - hour).abs() < 0.75;
            presets = presets.child(
                btn(id, label, if active { 0x26527c } else { 0x1a2330 })
                    .flex_1()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut next = this.env_controls;
                        next.hour_of_day = hour;
                        this.day_cycle_on = false;
                        this.emit_environment(next, cx);
                    })),
            );
        }

        let mut debug_row_a = div().flex().gap(px(4.0));
        let mut debug_row_b = div().flex().gap(px(4.0));
        for (idx, mode) in DebugViewMode::ALL.into_iter().enumerate() {
            let active = env.debug_view == mode;
            let item = div()
                .id(mode.label())
                .flex_1()
                .cursor_pointer()
                .rounded(px(4.0))
                .px(px(5.0))
                .py(px(4.0))
                .bg(rgb(if active { 0x2a5a85 } else { 0x1a2230 }))
                .hover(|s| s.bg(rgb(0x334d6e)))
                .text_color(rgb(0xe2e8f0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.env_controls.debug_view = mode;
                    this.command(UiCommand::set_debug_view(mode), cx);
                }))
                .child(mode.label());
            if idx < 4 {
                debug_row_a = debug_row_a.child(item);
            } else {
                debug_row_b = debug_row_b.child(item);
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(11.0))
            .child(
                div()
                    .text_color(rgb(0x7cc4fa))
                    .child("ATMOSPHERE & LOOK-DEV"),
            )
            .child(stepper_row(
                format!("Time of Day: {:05.2} h", env.hour_of_day),
                "env-tod-minus",
                "env-tod-plus",
                |this, cx| {
                    let mut n = this.env_controls;
                    n.hour_of_day = (n.hour_of_day - 0.5).rem_euclid(24.0);
                    this.day_cycle_on = false;
                    this.emit_environment(n, cx);
                },
                |this, cx| {
                    let mut n = this.env_controls;
                    n.hour_of_day = (n.hour_of_day + 0.5).rem_euclid(24.0);
                    this.day_cycle_on = false;
                    this.emit_environment(n, cx);
                },
            ))
            .child(presets)
            .child(stepper_row(
                if env.exposure_ev.abs() < 1e-3 {
                    "Exposure: Auto (0.0 EV)".to_owned()
                } else {
                    format!("Exposure: {:+.1} EV", env.exposure_ev)
                },
                "env-ev-minus",
                "env-ev-plus",
                |this, cx| {
                    let mut n = this.env_controls;
                    n.exposure_ev = (n.exposure_ev - 0.5).clamp(-4.0, 4.0);
                    this.emit_environment(n, cx);
                },
                |this, cx| {
                    let mut n = this.env_controls;
                    n.exposure_ev = (n.exposure_ev + 0.5).clamp(-4.0, 4.0);
                    this.emit_environment(n, cx);
                },
            ))
            .child(stepper_row(
                format!("Fog Density: {:.2}x", env.fog_density),
                "env-fog-minus",
                "env-fog-plus",
                |this, cx| {
                    let mut n = this.env_controls;
                    n.fog_density = (n.fog_density - 0.25).clamp(0.0, 3.0);
                    this.emit_environment(n, cx);
                },
                |this, cx| {
                    let mut n = this.env_controls;
                    n.fog_density = (n.fog_density + 0.25).clamp(0.0, 3.0);
                    this.emit_environment(n, cx);
                },
            ))
            .child(stepper_row(
                format!("Cloud Coverage: {:.0}%", env.cloud_coverage * 100.0),
                "env-cloud-minus",
                "env-cloud-plus",
                |this, cx| {
                    let mut n = this.env_controls;
                    n.cloud_coverage = (n.cloud_coverage - 0.15).clamp(0.0, 1.0);
                    this.emit_environment(n, cx);
                },
                |this, cx| {
                    let mut n = this.env_controls;
                    n.cloud_coverage = (n.cloud_coverage + 0.15).clamp(0.0, 1.0);
                    this.emit_environment(n, cx);
                },
            ))
            .child(stepper_row(
                format!("Wind Strength: {:.2}x", env.wind_strength),
                "env-wind-minus",
                "env-wind-plus",
                |this, cx| {
                    let mut n = this.env_controls;
                    n.wind_strength = (n.wind_strength - 0.25).clamp(0.0, 3.0);
                    this.emit_environment(n, cx);
                },
                |this, cx| {
                    let mut n = this.env_controls;
                    n.wind_strength = (n.wind_strength + 0.25).clamp(0.0, 3.0);
                    this.emit_environment(n, cx);
                },
            ))
            .child(
                div()
                    .mt(px(4.0))
                    .text_color(rgb(0x7cc4fa))
                    .child("DEBUG VISUALIZATION"),
            )
            .child(debug_row_a)
            .child(debug_row_b)
            .child(
                div()
                    .mt(px(4.0))
                    .text_color(rgb(0x7cc4fa))
                    .child("LIVE SHADER TOOLS"),
            )
            .child(
                div()
                    .id("env-reload-shaders")
                    .cursor_pointer()
                    .rounded(px(4.0))
                    .p(px(6.0))
                    .bg(rgb(0x28435e))
                    .hover(|s| s.bg(rgb(0x355c82)))
                    .text_color(rgb(0xe8f2ff))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.command(UiCommand::reload_shaders(), cx);
                    }))
                    .child(format!(
                        "Reload Shaders & Refresh RDG (reloads: {})",
                        env.shader_reload_count
                    )),
            )
            .child(
                div()
                    .p(px(5.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x0d131b))
                    .text_color(rgb(0x8fa6c2))
                    .child(format!(
                        "Viewport Host: {}",
                        self.viewport.diagnostic_label()
                    )),
            )
    }
}
