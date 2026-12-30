//! Interactive Look-Dev Environment Panel (Time of Day, Exposure EV, Clouds, Wind,
//! Debug View Mode switcher, and live Shader Reload trigger).

use super::{StudioView, UiCommand, widgets};
use engine_telemetry::{EnvironmentControls, debug_view_registry};
use gpui::{Context, Div, IntoElement, Stateful, div, prelude::*, px, rgb};

fn env_btn(id: &'static str, label: &'static str, bg: u32) -> Stateful<Div> {
    widgets::hover_chip(id, label, bg, 0x344c6b)
        .rounded(px(4.0))
        .px(px(7.0))
        .py(px(3.0))
}

#[derive(Clone, Copy)]
struct ClampedStepper {
    minus_id: &'static str,
    plus_id: &'static str,
    step: f32,
    min: f32,
    max: f32,
    field: fn(&mut EnvironmentControls) -> &mut f32,
}

fn stepper_row(
    label: String,
    minus_id: &'static str,
    plus_id: &'static str,
    on_minus: impl Fn(&mut StudioView, &mut Context<StudioView>) + 'static,
    on_plus: impl Fn(&mut StudioView, &mut Context<StudioView>) + 'static,
    cx: &Context<StudioView>,
) -> Div {
    widgets::card(0x0f151f, 5.0)
        .flex()
        .items_center()
        .justify_between()
        .child(div().text_color(rgb(0xdbe6f5)).child(label))
        .child(
            div()
                .flex()
                .gap(px(4.0))
                .child(
                    env_btn(minus_id, " − ", 0x1e2a3a)
                        .on_click(cx.listener(move |this, _, _, cx| on_minus(this, cx))),
                )
                .child(
                    env_btn(plus_id, " + ", 0x1e2a3a)
                        .on_click(cx.listener(move |this, _, _, cx| on_plus(this, cx))),
                ),
        )
}

fn clamped_stepper(label: String, spec: ClampedStepper, cx: &Context<StudioView>) -> Div {
    stepper_row(
        label,
        spec.minus_id,
        spec.plus_id,
        move |this, cx| this.adjust_clamped(cx, spec.field, -spec.step, (spec.min, spec.max)),
        move |this, cx| this.adjust_clamped(cx, spec.field, spec.step, (spec.min, spec.max)),
        cx,
    )
}

impl StudioView {
    fn emit_environment(&mut self, next: EnvironmentControls, cx: &mut Context<Self>) {
        self.env_controls = next;
        self.command(UiCommand::set_environment(next), cx);
    }

    fn adjust_environment(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut EnvironmentControls),
    ) {
        let mut next = self.env_controls;
        update(&mut next);
        self.emit_environment(next, cx);
    }

    fn adjust_clamped(
        &mut self,
        cx: &mut Context<Self>,
        field: fn(&mut EnvironmentControls) -> &mut f32,
        delta: f32,
        (min, max): (f32, f32),
    ) {
        self.adjust_environment(cx, |n| {
            let value = field(n);
            *value = (*value + delta).clamp(min, max);
        });
    }

    fn set_hour(&mut self, hour: f32, cx: &mut Context<Self>) {
        self.day_cycle_on = false;
        self.adjust_environment(cx, |n| n.hour_of_day = hour.rem_euclid(24.0));
    }

    fn render_tod_presets(hour_of_day: f32, cx: &Context<Self>) -> Div {
        let mut presets = div().flex().gap(px(4.0));
        for (id, label, hour) in [
            ("tod-dawn", "Dawn", 6.5f32),
            ("tod-noon", "Noon", 12.5),
            ("tod-golden", "Golden", 17.2),
            ("tod-night", "Night", 22.5),
        ] {
            let active = (hour_of_day - hour).abs() < 0.75;
            presets = presets.child(
                env_btn(id, label, if active { 0x26527c } else { 0x1a2330 })
                    .flex_1()
                    .on_click(cx.listener(move |this, _, _, cx| this.set_hour(hour, cx))),
            );
        }
        presets
    }

    fn render_debug_view_grid(env: EnvironmentControls, cx: &Context<Self>) -> Div {
        let mut debug_rows = div().flex().flex_col().gap(px(4.0));
        for chunk in debug_view_registry().all().chunks(4) {
            let mut row = div().flex().gap(px(4.0));
            for desc in chunk {
                let mode = desc.id;
                let active = env.debug_view == mode;
                row = row.child(
                    div()
                        .id(("debug-view", mode.as_u32() as usize))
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
                        .child(desc.label.clone()),
                );
            }
            debug_rows = debug_rows.child(row);
        }
        debug_rows
    }

    pub(super) fn render_environment_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let env = self.env_controls;
        let exposure_label = if env.exposure_ev.abs() < 1e-3 {
            "Exposure: Auto (0.0 EV)".to_owned()
        } else {
            format!("Exposure: {:+.1} EV", env.exposure_ev)
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(11.0))
            .child(widgets::section_heading("ATMOSPHERE & LOOK-DEV"))
            .child(stepper_row(
                format!("Time of Day: {:05.2} h", env.hour_of_day),
                "env-tod-minus",
                "env-tod-plus",
                |this, cx| this.set_hour(this.env_controls.hour_of_day - 0.5, cx),
                |this, cx| this.set_hour(this.env_controls.hour_of_day + 0.5, cx),
                cx,
            ))
            .child(Self::render_tod_presets(env.hour_of_day, cx))
            .child(clamped_stepper(
                exposure_label,
                ClampedStepper {
                    minus_id: "env-ev-minus",
                    plus_id: "env-ev-plus",
                    step: 0.5,
                    min: -4.0,
                    max: 4.0,
                    field: |n| &mut n.exposure_ev,
                },
                cx,
            ))
            .child(clamped_stepper(
                format!("Cloud Coverage: {:.0}%", env.cloud_coverage * 100.0),
                ClampedStepper {
                    minus_id: "env-cloud-minus",
                    plus_id: "env-cloud-plus",
                    step: 0.15,
                    min: 0.0,
                    max: 1.0,
                    field: |n| &mut n.cloud_coverage,
                },
                cx,
            ))
            .child(clamped_stepper(
                format!("Wind Strength: {:.2}x", env.wind_strength),
                ClampedStepper {
                    minus_id: "env-wind-minus",
                    plus_id: "env-wind-plus",
                    step: 0.25,
                    min: 0.0,
                    max: 3.0,
                    field: |n| &mut n.wind_strength,
                },
                cx,
            ))
            .child(widgets::section_heading("DEBUG VISUALIZATION (Keys 1-8, V)").mt(px(4.0)))
            .child(Self::render_debug_view_grid(env, cx))
            .child(
                widgets::card(0x0d131b, 5.0)
                    .text_color(rgb(0x9fb8d4))
                    .child(env.debug_view.legend()),
            )
            .child(widgets::section_heading("LIVE SHADER TOOLS").mt(px(4.0)))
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
                widgets::card(0x0d131b, 5.0)
                    .text_color(rgb(0x8fa6c2))
                    .child(format!(
                        "Viewport Host: {}",
                        self.viewport.diagnostic_label()
                    )),
            )
    }
}
