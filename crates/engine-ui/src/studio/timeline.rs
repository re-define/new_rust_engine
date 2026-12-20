//! 120-frame live performance timeline (GT / RT / RHI / GPU waveform), hitch detector
//! (`frame_ms > 2x avg`), RDG transient memory aliasing bar, and Sync2 barrier folding readout.

use super::StudioView;
use engine_telemetry::FrameTimelineHistory;
use gpui::{IntoElement, div, prelude::*, px, rgb};

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

impl StudioView {
    pub(super) fn render_timeline_panel(&self) -> impl IntoElement {
        let telemetry = self.bridge.telemetry_rx.current();
        let history = telemetry
            .sections
            .get::<FrameTimelineHistory>()
            .cloned()
            .unwrap_or_default();

        let max_ms = history
            .samples
            .iter()
            .map(|s| s.frame_ms)
            .fold(20.0f32, f32::max);

        let mut waveform = div()
            .flex()
            .items_end()
            .gap(px(1.0))
            .h(px(92.0))
            .w_full()
            .p(px(4.0))
            .rounded(px(4.0))
            .bg(rgb(0x0c1119));

        // Display the most recent 60 bars cleanly inside the 344px sidebar width.
        let visible = if history.samples.len() > 60 {
            &history.samples[history.samples.len() - 60..]
        } else {
            &history.samples[..]
        };
        for sample in visible {
            let h_frac = (sample.frame_ms / max_ms).clamp(0.04, 1.0);
            let bar_h = (h_frac * 82.0).max(2.0);
            let color = if sample.hitch {
                0xff6b6b
            } else if sample.frame_ms > 16.67 {
                0xf5be69
            } else {
                0x5ee3b9
            };
            waveform = waveform.child(
                div()
                    .flex_1()
                    .h(px(bar_h))
                    .rounded_t(px(1.0))
                    .bg(rgb(color)),
            );
        }

        let phys_mib = mib(history.rdg_transient_physical_bytes);
        let saved_mib = mib(history.rdg_transient_saved_bytes);
        let saved_pct = history.transient_saved_percent();
        let phys_frac = (100.0 - saved_pct).clamp(5.0, 100.0);
        let saved_frac = saved_pct.clamp(0.0, 95.0);

        let folded = history.barriers_folded();
        let fold_pct = if history.rdg_barriers_input > 0 {
            folded as f32 / history.rdg_barriers_input as f32 * 100.0
        } else {
            0.0
        };

        let hitch_banner = if history.latest_hitch {
            div()
                .p(px(5.0))
                .rounded(px(4.0))
                .bg(rgb(0x4f1e24))
                .text_color(rgb(0xffb4b4))
                .child(format!(
                    "HITCH DETECTED (> {:.1} ms = 2x avg) · total hitches: {}",
                    history.hitch_threshold_ms, history.hitch_count
                ))
        } else {
            div()
                .p(px(5.0))
                .rounded(px(4.0))
                .bg(rgb(0x112520))
                .text_color(rgb(0x7be8c4))
                .child(format!(
                    "Frame Pacing Stable (< {:.1} ms) · total hitches: {}",
                    history.hitch_threshold_ms, history.hitch_count
                ))
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(11.0))
            .child(
                div()
                    .text_color(rgb(0x7cc4fa))
                    .child("120-FRAME TIMELINE & HITCH DETECTOR"),
            )
            .child(hitch_banner)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .p(px(5.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x0f151f))
                    .child(format!("Avg {:.2} ms", history.avg_frame_ms))
                    .child(format!("P99 {:.2} ms", history.p99_frame_ms))
                    .child(format!("Samples {}/120", history.samples.len())),
            )
            .child(waveform)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(10.0))
                    .text_color(rgb(0x8fa6c2))
                    .child(format!("GT {:.2} ms", telemetry.gt_ms))
                    .child(format!("RT {:.2} ms", telemetry.rt_ms))
                    .child(format!("RHI {:.2} ms", telemetry.rhi_ms))
                    .child(format!("Phys {:.2} ms", telemetry.phys_ms)),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .text_color(rgb(0x7cc4fa))
                    .child("RDG TRANSIENT MEMORY ALIASING"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x0f151f))
                    .child(format!(
                        "Physical {:.1} MiB · Saved {:.1} MiB ({:.1}%)",
                        phys_mib, saved_mib, saved_pct
                    ))
                    .child(
                        div()
                            .flex()
                            .h(px(10.0))
                            .w_full()
                            .rounded(px(3.0))
                            .bg(rgb(0x1b2330))
                            .child(div().h_full().w(px(phys_frac * 3.2)).bg(rgb(0x4c9be8)))
                            .child(div().h_full().w(px(saved_frac * 3.2)).bg(rgb(0x3fd4a0))),
                    ),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .text_color(rgb(0x7cc4fa))
                    .child("SYNC2 BARRIER FOLDING & ASYNC QUEUES"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(6.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x0f151f))
                    .child(format!(
                        "Barriers: {} logical -> {} submitted ({} folded / {:.0}%)",
                        history.rdg_barriers_input,
                        history.rdg_barriers_submitted,
                        folded,
                        fold_pct
                    ))
                    .child(format!(
                        "RDG Passes: {} · Async Fork/Join Waves: {}",
                        history.rdg_executed_passes, history.rdg_cross_queue_forks
                    )),
            )
    }
}
