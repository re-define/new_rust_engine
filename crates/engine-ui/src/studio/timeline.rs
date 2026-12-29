//! 120-frame live performance timeline (GT / RT / RHI / GPU waveform), hitch detector
//! (`frame_ms > 2x avg`), RDG transient memory aliasing bar, and Sync2 barrier folding readout.

use super::{StudioView, mib, widgets};
use engine_telemetry::FrameTimelineHistory;
use gpui::{Div, IntoElement, div, prelude::*, px, rgb};

fn render_hitch_banner(history: &FrameTimelineHistory) -> Div {
    let (bg, fg, text) = if history.latest_hitch {
        (
            0x4f1e24,
            0xffb4b4,
            format!(
                "HITCH DETECTED (> {:.1} ms = 2x avg) · total hitches: {}",
                history.hitch_threshold_ms, history.hitch_count
            ),
        )
    } else {
        (
            0x112520,
            0x7be8c4,
            format!(
                "Frame Pacing Stable (< {:.1} ms) · total hitches: {}",
                history.hitch_threshold_ms, history.hitch_count
            ),
        )
    };
    widgets::card(bg, 5.0).text_color(rgb(fg)).child(text)
}

fn render_waveform(history: &FrameTimelineHistory) -> Div {
    let max_ms = history
        .samples
        .iter()
        .map(|s| s.frame_ms)
        .fold(20.0f32, f32::max);
    let mut waveform = widgets::card(0x0c1119, 4.0)
        .flex()
        .items_end()
        .gap(px(1.0))
        .h(px(92.0))
        .w_full();

    // Display the most recent 60 bars cleanly inside the 344px sidebar width.
    let skip = history.samples.len().saturating_sub(60);
    for sample in history.samples.iter().skip(skip) {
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
    waveform
}

fn render_rdg_aliasing_card(history: &FrameTimelineHistory) -> Div {
    let phys_mib = mib(history.rdg.transient_physical_bytes);
    let saved_mib = mib(history.rdg.transient_saved_bytes);
    let buf_saved_mib = mib(history.rdg.buffer_transient_saved_bytes);
    let saved_pct = history.transient_saved_percent();
    let phys_frac = (100.0 - saved_pct).clamp(5.0, 100.0);
    let saved_frac = saved_pct.clamp(0.0, 95.0);

    widgets::card(0x0f151f, 6.0)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(format!(
            "Physical {:.1} MiB · Saved {:.1} MiB ({:.1}% · Buf {:.1} MiB)",
            phys_mib, saved_mib, saved_pct, buf_saved_mib
        ))
        .child(format!(
            "Placed Cache: {} hits / {} misses · Gantt {} items",
            history.rdg.placed_cache_hits,
            history.rdg.placed_cache_misses,
            history.rdg.gantt.len()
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
        )
}

fn render_gantt_chart(history: &FrameTimelineHistory) -> Div {
    // 2D Transient Memory Aliasing Gantt Chart (top 12 largest/aliased resources).
    // Images use system-graph positions while buffers use group*256 logical ordinals;
    // normalize each class independently so both fill the timeline track cleanly.
    let max_pass_for = |is_buffer: bool| {
        history
            .rdg
            .gantt
            .iter()
            .filter(|g| g.is_buffer == is_buffer && g.last_use < u32::MAX)
            .map(|g| g.last_use)
            .max()
            .unwrap_or(1)
            .max(1) as f32
    };
    let max_img_pass = max_pass_for(false);
    let max_buf_pass = max_pass_for(true);

    let mut gantt_rows: Vec<&_> = history.rdg.gantt.iter().collect();
    gantt_rows.sort_by(|a, b| {
        let a_sz = a.byte_end.saturating_sub(a.byte_start);
        let b_sz = b.byte_end.saturating_sub(b.byte_start);
        b_sz.cmp(&a_sz).then_with(|| a.name.cmp(&b.name))
    });

    let mut gantt_box = widgets::card(0x0c1119, 5.0).flex().flex_col().gap(px(2.0));
    for bar in gantt_rows.iter().take(12) {
        let max_pass = if bar.is_buffer {
            max_buf_pass
        } else {
            max_img_pass
        };
        let size_mib = mib(bar.byte_end.saturating_sub(bar.byte_start));
        let start_f = (bar.first_use as f32 / max_pass).clamp(0.0, 0.95);
        let end_f = if bar.last_use == u32::MAX {
            1.0
        } else {
            ((bar.last_use + 1) as f32 / (max_pass + 1.0)).clamp(start_f + 0.04, 1.0)
        };
        let track_w = 188.0f32;
        let left_px = start_f * track_w;
        let width_px = ((end_f - start_f) * track_w).max(4.0);
        let bar_color = if bar.touches_async {
            0xf5be69
        } else if bar.is_buffer {
            0x3fd4a0
        } else {
            0x4c9be8
        };
        gantt_box = gantt_box.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.0))
                .text_size(px(9.5))
                .child(
                    div()
                        .w(px(128.0))
                        .overflow_hidden()
                        .text_color(rgb(0xb8c8dc))
                        .child(format!(
                            "{} {} {:.1}M",
                            if bar.is_buffer { "B" } else { "I" },
                            bar.name,
                            size_mib
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w(px(track_w))
                        .h(px(7.0))
                        .rounded(px(2.0))
                        .bg(rgb(0x161f2c))
                        .child(div().w(px(left_px)).h_full())
                        .child(
                            div()
                                .w(px(width_px))
                                .h_full()
                                .rounded(px(2.0))
                                .bg(rgb(bar_color)),
                        ),
                ),
        );
    }
    gantt_box
}

fn render_rdg_compiler_card(history: &FrameTimelineHistory) -> Div {
    let folded = history.barriers_folded();
    let fold_pct = if history.rdg.barriers_input > 0 {
        folded as f32 / history.rdg.barriers_input as f32 * 100.0
    } else {
        0.0
    };
    widgets::card(0x0f151f, 6.0)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(format!(
            "Barriers: {} -> {} ({} folded / {:.0}%)",
            history.rdg.barriers_input, history.rdg.barriers_submitted, folded, fold_pct
        ))
        .child(format!(
            "Passes {} · MergedRP {} (Hoisted {}) · BindSaved {}",
            history.rdg.executed_passes,
            history.rdg.merged_render_passes,
            history.rdg.merged_render_passes_hoisted,
            history.rdg.bind_calls_saved
        ))
        .child(format!(
            "Async {} + Xfer {} ({} waves) · ParRec {} ({} sec)",
            history.rdg.async_compute_passes,
            history.rdg.transfer_passes,
            history.rdg.cross_queue_forks,
            history.rdg.parallel_recorded_passes,
            history.rdg.parallel_secondary_cmds
        ))
}

impl StudioView {
    pub(super) fn render_timeline_panel(&self) -> impl IntoElement {
        let telemetry = self.bridge.telemetry_rx.current();
        let default_history = FrameTimelineHistory::default();
        let history = telemetry
            .sections
            .get::<FrameTimelineHistory>()
            .unwrap_or(&default_history);

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(11.0))
            .child(widgets::section_heading(
                "120-FRAME TIMELINE & HITCH DETECTOR",
            ))
            .child(render_hitch_banner(history))
            .child(
                widgets::card(0x0f151f, 5.0)
                    .flex()
                    .justify_between()
                    .child(format!("Avg {:.2} ms", history.avg_frame_ms))
                    .child(format!("P99 {:.2} ms", history.p99_frame_ms))
                    .child(format!(
                        "Samples {}/{}",
                        history.samples.len(),
                        FrameTimelineHistory::CAPACITY
                    )),
            )
            .child(render_waveform(history))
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
            .child(widgets::section_heading("RDG TRANSIENT MEMORY ALIASING & 2D GANTT").mt(px(4.0)))
            .child(render_rdg_aliasing_card(history))
            .child(render_gantt_chart(history))
            .child(
                widgets::section_heading("RDG COMPILER · MULTI-QUEUE · PARALLEL RECORD")
                    .mt(px(4.0)),
            )
            .child(render_rdg_compiler_card(history))
    }
}
