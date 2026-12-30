//! Controls tab: GPU/simulation summary, camera mode toggle & hints, and modular render toggles.

use super::{StudioView, UiCommand, widgets};
use engine_telemetry::{TelemetrySnapshot, commands as cmd};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};

impl StudioView {
    fn toggle_render_flag(
        &mut self,
        field: fn(&mut Self) -> &mut bool,
        build: fn(bool) -> UiCommand,
        cx: &mut Context<Self>,
    ) {
        let flag = field(self);
        *flag = !*flag;
        let enabled = *flag;
        self.command(build(enabled), cx);
    }

    pub(super) fn render_controls_panel(
        &self,
        t: &TelemetrySnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hints = t.scene_hints.filter(|_| self.tour_on).unwrap_or([
            "LMB/RMB: Look · MMB: Pan",
            "WASD: Fly · E/Space: Up · Q/Ctrl: Down",
            "Shift: 3x Boost · Wheel: Fly Speed",
        ]);
        let toggle_btn = |id: &'static str,
                          label: &'static str,
                          active: bool,
                          field: fn(&mut Self) -> &mut bool,
                          build: fn(bool) -> UiCommand| {
            div()
                .id(id)
                .px(px(8.0))
                .py(px(4.0))
                .bg(if active { rgb(0x234466) } else { rgb(0x222834) })
                .on_click(
                    cx.listener(move |this, _, _, cx| this.toggle_render_flag(field, build, cx)),
                )
                .child(format!("{label}: {}", if active { "ON" } else { "OFF" }))
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(widgets::section_heading("GPU & SIMULATION"))
            .child(format!("{}   ·   {:.1} FPS", t.gpu_name, t.fps))
            .child(format!(
                "GT {:.1}   RT {:.1}   RHI {:.1}   Phys {:.1} ms",
                t.gt_ms, t.rt_ms, t.rhi_ms, t.phys_ms
            ))
            .child(format!(
                "Entities {}   ·   Agents {}/{}",
                t.total_entities, t.active_agents, t.total_agents
            ))
            .child(format!(
                "SVT BC7/BC5 Tiles: {} Res · {} Up/f",
                t.svt_tiles_resident, t.svt_tiles_uploaded
            ))
            .child(format!(
                "Lights: {} · UAF NPCs: {} · Phys Bodies: {}",
                t.active_lights, t.active_npcs, t.active_physics_bodies
            ))
            .child(format!(
                "RDG: {} Exec / {} Culled · SecCmdBufs: {}",
                t.rdg_executed_passes, t.rdg_culled_passes, t.secondary_cmdbufs
            ))
            .child(widgets::section_heading("CAMERA & CONTROLS").mt(px(6.0)))
            .child(
                div()
                    .id("btn-tour")
                    .px(px(8.0))
                    .py(px(4.0))
                    .bg(if self.tour_on {
                        rgb(0x234466)
                    } else {
                        rgb(0x285a3a)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.command(UiCommand::new(cmd::ToggleTour), cx);
                    }))
                    .child(format!(
                        "Camera [F]: {}",
                        if self.tour_on {
                            t.scene_status.unwrap_or("Auto-Tour")
                        } else {
                            "Free-Fly"
                        }
                    )),
            )
            .children(
                hints
                    .into_iter()
                    .chain([
                        "F  Tour     P  Pause     N  Step     V  Debug view",
                        "Gamepad   Left stick to move, right stick to look",
                        "Triggers   Lift     Y  Tour     Start  Pause",
                    ])
                    .map(|line| {
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(0x9fb2c8))
                            .child(line)
                    }),
            )
            .child(widgets::section_heading("MODULAR RENDERING").mt(px(6.0)))
            .child(toggle_btn(
                "btn-shadows",
                "Shadows",
                self.shadows_on,
                |s| &mut s.shadows_on,
                UiCommand::set_shadows_enabled,
            ))
            .child(toggle_btn(
                "btn-denoise",
                "Denoiser (ReLAX)",
                self.denoise_on,
                |s| &mut s.denoise_on,
                UiCommand::set_denoise_enabled,
            ))
            .child(toggle_btn(
                "btn-taa",
                "Post TAA + ACES",
                self.taa_on,
                |s| &mut s.taa_on,
                UiCommand::set_taa_enabled,
            ))
            .child(toggle_btn(
                "btn-day",
                "24h Day-Night Cycle",
                self.day_cycle_on,
                |s| &mut s.day_cycle_on,
                UiCommand::set_day_cycle_enabled,
            ))
    }
}
