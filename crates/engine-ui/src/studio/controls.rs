//! Controls tab: GPU/simulation summary, camera mode toggle & hints, and modular render toggles.

use super::{StudioView, UiCommand};
use engine_telemetry::TelemetrySnapshot;
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};

impl StudioView {
    fn toggle_shadows(&mut self, cx: &mut Context<Self>) {
        self.shadows_on = !self.shadows_on;
        self.command(UiCommand::set_shadows_enabled(self.shadows_on), cx);
    }

    fn toggle_denoise(&mut self, cx: &mut Context<Self>) {
        self.denoise_on = !self.denoise_on;
        self.command(UiCommand::set_denoise_enabled(self.denoise_on), cx);
    }

    fn toggle_taa(&mut self, cx: &mut Context<Self>) {
        self.taa_on = !self.taa_on;
        self.command(UiCommand::set_taa_enabled(self.taa_on), cx);
    }

    fn toggle_day_cycle(&mut self, cx: &mut Context<Self>) {
        self.day_cycle_on = !self.day_cycle_on;
        self.command(UiCommand::set_day_cycle_enabled(self.day_cycle_on), cx);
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
                          on_click: fn(&mut Self, &mut Context<Self>)| {
            div()
                .id(id)
                .px(px(8.0))
                .py(px(4.0))
                .bg(if active { rgb(0x234466) } else { rgb(0x222834) })
                .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
                .child(format!("{label}: {}", if active { "ON" } else { "OFF" }))
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(div().text_color(rgb(0x7cc4fa)).child("GPU & SIMULATION"))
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
            .child(
                div()
                    .mt(px(6.0))
                    .text_color(rgb(0x7cc4fa))
                    .child("CAMERA & CONTROLS"),
            )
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
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_tour(cx)))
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
            .child(
                div()
                    .mt(px(6.0))
                    .text_color(rgb(0x7cc4fa))
                    .child("MODULAR RENDERING"),
            )
            .child(toggle_btn(
                "btn-shadows",
                "Shadows",
                self.shadows_on,
                Self::toggle_shadows,
            ))
            .child(toggle_btn(
                "btn-denoise",
                "Denoiser (ReLAX)",
                self.denoise_on,
                Self::toggle_denoise,
            ))
            .child(toggle_btn(
                "btn-taa",
                "Post TAA + ACES",
                self.taa_on,
                Self::toggle_taa,
            ))
            .child(toggle_btn(
                "btn-day",
                "24h Day-Night Cycle",
                self.day_cycle_on,
                Self::toggle_day_cycle,
            ))
    }
}
