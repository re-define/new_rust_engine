use super::{PanelId, StudioView, UiCommand, mib};
use engine_telemetry::{
    GpuFrame, GpuProfileMode, GpuQueue, MemoryClass, MemoryPressure, RenderMemoryStats,
};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb, uniform_list};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Panel {
    pub(super) frozen: Option<(Arc<GpuFrame>, RenderMemoryStats)>,
    memory_details: bool,
    queue: Option<GpuQueue>,
    submission_order: bool,
    mode: GpuProfileMode,
}

fn style(q: GpuQueue) -> (&'static str, u32) {
    match q {
        GpuQueue::Graphics => ("Graphics", 0x78c3fc),
        GpuQueue::AsyncCompute => ("Async", 0x5ee3b9),
        GpuQueue::Transfer => ("Transfer", 0xf5be69),
    }
}

fn ms(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.4} ms"))
        .unwrap_or_else(|| "N/A".into())
}

impl StudioView {
    pub(super) fn update_gpu_sampling(&self) {
        let live = self.active_tab == Some(PanelId::GPU) && self.gpu_panel.frozen.is_none();
        if self
            .bridge
            .cmd_tx
            .send(UiCommand::set_gpu_profile(
                if live { 12 } else { 0 },
                self.gpu_panel.mode,
            ))
            .is_err()
        {
            eprintln!("[Studio UI] Engine disconnected while changing GPU sampling");
        }
    }

    pub(super) fn render_gpu_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = &self.gpu_panel;
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(6.))
            .text_size(px(11.));
        let telemetry = self.bridge.telemetry_rx.current();
        let memory = state
            .frozen
            .as_ref()
            .map_or(&telemetry.gpu_memory, |(_, memory)| memory);
        let accent = match memory.pressure {
            MemoryPressure::Normal => 0x5ee3b9,
            MemoryPressure::High => 0xf5be69,
            MemoryPressure::Critical => 0xff8c82,
        };
        panel = panel.child(
            div()
                .id("gpu-memory")
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .bg(rgb(0x0d131b))
                .rounded(px(4.))
                .p(px(6.))
                .hover(|s| s.bg(rgb(0x243247)))
                .child(format!(
                    "Memory #{}   ·   {:.0} MiB local",
                    memory.frame_id,
                    mib(memory.allocations.live.device_local_bytes)
                ))
                .child(
                    div()
                        .text_color(rgb(accent))
                        .child(format!("{:?}", memory.pressure)),
                )
                .child(if state.memory_details {
                    "Hide −"
                } else {
                    "Details +"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.gpu_panel.memory_details = !this.gpu_panel.memory_details;
                    cx.notify();
                })),
        );
        if state.memory_details {
            panel = panel.child(memory_table(memory));
        }
        let Some(frame) = state
            .frozen
            .as_ref()
            .map(|(frame, _)| frame.clone())
            .or_else(|| telemetry.gpu_profile.clone())
        else {
            return panel.child("Waiting for a completed GPU frame…");
        };
        let button = |id: &'static str| {
            div()
                .id(id)
                .cursor_pointer()
                .rounded(px(4.))
                .bg(rgb(0x243247))
                .px(px(7.))
                .py(px(4.))
                .hover(|s| s.bg(rgb(0x344863)))
        };
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(format!("GPU frame  #{}", frame.frame_index))
                .child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(
                            button("gpu-sort")
                                .child(if state.submission_order {
                                    "Sort by cost"
                                } else {
                                    "Show order"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.gpu_panel.submission_order =
                                        !this.gpu_panel.submission_order;
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("gpu-freeze")
                                .child(if state.frozen.is_some() {
                                    "Resume"
                                } else {
                                    "Freeze"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.gpu_panel.frozen = if this.gpu_panel.frozen.is_some() {
                                        None
                                    } else {
                                        let sample = this.bridge.telemetry_rx.current();
                                        sample
                                            .gpu_profile
                                            .clone()
                                            .map(|frame| (frame, sample.gpu_memory))
                                    };
                                    this.update_gpu_sampling();
                                    cx.notify();
                                })),
                        ),
                ),
        );
        let mut cards = div().flex().gap(px(4.));
        for queue in [
            GpuQueue::Graphics,
            GpuQueue::AsyncCompute,
            GpuQueue::Transfer,
        ] {
            let (label, color) = style(queue);
            let mut batches = frame.batches.iter().filter(|b| b.queue == queue).peekable();
            let (title, value) = if let Some(batch) = batches.peek() {
                let title = format!("{label}  {}:0", batch.family);
                (title, ms(batches.map(|b| b.duration_ms()).sum()))
            } else {
                (label.to_owned(), "Idle".to_owned())
            };
            cards = cards.child(
                div()
                    .id(label)
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .cursor_pointer()
                    .p(px(6.))
                    .rounded(px(4.))
                    .bg(rgb(if state.queue == Some(queue) {
                        0x2d4359
                    } else {
                        0x0d131b
                    }))
                    .child(div().text_color(rgb(color)).child(title))
                    .child(div().text_size(px(13.)).child(value))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.gpu_panel.queue =
                            (this.gpu_panel.queue != Some(queue)).then_some(queue);
                        cx.notify();
                    })),
            );
        }
        let mut rows = Vec::new();
        let mut max_ms = 1e-6f64;
        for (b, batch) in frame.batches.iter().enumerate() {
            if state.queue.is_some_and(|q| q != batch.queue) {
                continue;
            }
            for (i, pass) in batch.passes.iter().enumerate() {
                rows.push((b, i));
                max_ms = max_ms.max(pass.gpu_ms.unwrap_or_default());
            }
        }
        if !state.submission_order {
            let cost = |&(b, i): &(usize, usize)| frame.batches[b].passes[i].gpu_ms.unwrap_or(-1.);
            rows.sort_by(|a, b| cost(b).total_cmp(&cost(a)));
        }
        let status = if state.frozen.is_some() {
            "Frozen"
        } else {
            "Every 12 frames"
        };
        panel = panel
            .child(cards)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_color(rgb(0x9bafc6))
                    .child(
                        button("gpu-mode")
                            .child(format!("{:?}  ⇄", frame.mode))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.gpu_panel.mode = match this.gpu_panel.mode {
                                    GpuProfileMode::Isolated => GpuProfileMode::Overlap,
                                    GpuProfileMode::Overlap => GpuProfileMode::Isolated,
                                };
                                this.gpu_panel.frozen = None;
                                this.update_gpu_sampling();
                                cx.notify();
                            })),
                    )
                    .child("Filter by queue  ·  Times may overlap"),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_color(rgb(0xabc0d7))
                    .child(format!("{} scopes   ·   {status}", rows.len()))
                    .child(if state.submission_order {
                        "Submission order"
                    } else {
                        "Highest cost first"
                    }),
            );
        if rows.is_empty() {
            return panel.child("No submissions on this queue in this frame.");
        }
        panel.child(
            uniform_list("gpu-pass-list", rows.len(), move |range, _, _| {
                range
                    .map(|n| {
                        let (b, i) = rows[n];
                        let batch = &frame.batches[b];
                        let pass = &batch.passes[i];
                        let (label, color) = style(batch.queue);
                        let id = batch
                            .index
                            .map_or_else(|| "DMA".to_string(), |v| format!("B{v}"));
                        let waits = if batch.waits.is_empty() {
                            String::new()
                        } else {
                            format!("  waits {:?}", batch.waits)
                        };
                        let width = (pass.gpu_ms.unwrap_or(0.) / max_ms) as f32 * 328.;
                        div()
                            .h(px(48.))
                            .w_full()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .px(px(6.))
                            .bg(rgb(if n % 2 == 0 { 0x101720 } else { 0x151e2a }))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(rgb(0xe2e8f0))
                                            .child(pass.name.to_string()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(rgb(color))
                                            .child(ms(pass.gpu_ms)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(px(10.))
                                    .text_color(rgb(0x9bafc6))
                                    .child(format!("{label}   {id}.{i}   {}{waits}", pass.kind))
                                    .child(format!("+{}", ms(pass.start_ms))),
                            )
                            .child(div().h(px(2.)).mt(px(3.)).w(px(width)).bg(rgb(color)))
                    })
                    .collect::<Vec<_>>()
            })
            .min_h_0()
            .flex_1()
            .w_full(),
        )
    }
}

fn memory_table(m: &RenderMemoryStats) -> impl IntoElement {
    let stats = &m.allocations;
    let heaps = m.heaps;
    let budget = if heaps.driver_budget_bytes == 0 {
        format!(
            "Heap {:.0} MiB   ·   Driver budget unavailable",
            mib(heaps.heap_bytes)
        )
    } else {
        format!(
            "Driver #{}   {:.0} / {:.0} MiB",
            m.heaps_frame_id,
            mib(heaps.driver_usage_bytes),
            mib(heaps.driver_budget_bytes)
        )
    };
    let row = |label: String, count: String, live: String, local: String, peak: String| {
        div()
            .flex()
            .child(div().flex_1().child(label))
            .child(div().w(px(38.)).text_right().child(count))
            .child(div().w(px(56.)).text_right().child(live))
            .child(div().w(px(56.)).text_right().child(local))
            .child(div().w(px(56.)).text_right().child(peak))
    };
    let mut list = div()
        .id("gpu-memory-table")
        .max_h(px(230.))
        .overflow_y_scroll()
        .p(px(6.))
        .bg(rgb(0x0d131b))
        .rounded(px(4.))
        .child(budget)
        .child(format!(
            "Live {:.1} / {:.1} MiB in allocator blocks",
            mib(stats.live.bytes),
            mib(stats.block_capacity_bytes)
        ))
        .child(format!(
            "Staging {:.1} / {:.1} MiB   ·   {} pending retirements",
            mib(m.staging_used_bytes),
            mib(m.staging_capacity_bytes),
            m.deletions.pending
        ))
        .child(
            row(
                "MiB".into(),
                "Count".into(),
                "Live".into(),
                "Local".into(),
                "Peak".into(),
            )
            .mt(px(6.))
            .text_color(rgb(0x9bafc6)),
        );
    for class in MemoryClass::ALL {
        let u = stats.usage(class);
        list = list.child(row(
            format!("{class:?}"),
            u.allocations.to_string(),
            format!("{:.2}", mib(u.bytes)),
            format!("{:.2}", mib(u.device_local_bytes)),
            format!("{:.2}", mib(u.peak_bytes)),
        ));
    }
    list
}
