//! Memory uses the render frame ID, not the game-thread iteration that
//! receives the result. The GPU timestamp CSV uses the same frame key.
use anyhow::{Result, ensure};
use engine_runtime::{MemoryClass, RenderMemoryStats, RenderThreadMetrics};
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

pub(super) fn summary(stats: &RenderMemoryStats) {
    let mib = |bytes: u64| bytes as f64 / (1024. * 1024.);
    let a = &stats.allocations;
    let h = stats.heaps;
    println!(
        "GPU memory      frame={} live={:.2} MiB local={:.2} MiB peak_local={:.2} MiB blocks={:.2} MiB allocations={} pending={} failures={}/{}",
        stats.frame_id,
        mib(a.live.bytes),
        mib(a.live.device_local_bytes),
        mib(a.peak_device_local_bytes),
        mib(a.block_capacity_bytes),
        a.live.allocations,
        stats.deletions.pending,
        a.allocation_failures,
        a.release_failures,
    );
    let driver = if h.driver_budget_bytes == 0 {
        "unavailable".to_owned()
    } else {
        format!(
            "{:.2}/{:.2} MiB",
            mib(h.driver_usage_bytes),
            mib(h.driver_budget_bytes)
        )
    };
    let target = if stats.local_budget_bytes == 0 {
        "off".to_owned()
    } else {
        format!("{:.2} MiB", mib(stats.local_budget_bytes))
    };
    println!(
        "GPU local heap  driver_frame={} driver={driver} heap={:.2} MiB local_target={target} pressure={:?}",
        stats.heaps_frame_id,
        mib(h.heap_bytes),
        stats.pressure
    );
    print!("GPU live MiB   ");
    for class in MemoryClass::ALL {
        print!(" {class:?}={:.2}", mib(a.usage(class).bytes));
    }
    println!();
}

pub(super) struct Report<W> {
    writer: W,
    next: u64,
}

impl Report<BufWriter<File>> {
    pub fn start(path: &Path, first: u64) -> Result<Self> {
        Self::new(crate::gpu_report::csv_writer(path)?, first)
    }
}

// Keep CSV and graph captures on one schema. Only diagnostic paths format
// field names. Normal frames carry the typed counters directly.
fn counters(metrics: &RenderThreadMetrics) -> impl Iterator<Item = (&'static str, u64)> {
    let m = &metrics.gpu_memory;
    let h = m.heaps;
    let a = &m.allocations;
    let s = &metrics.gpu_stream;
    [
        ("heap_sample_frame", m.heaps_frame_id),
        ("feedback_frame", s.feedback_frame_id.unwrap_or_default()),
        ("rhi_sample_frame", metrics.rhi.frame_index),
        ("local_budget_bytes", m.local_budget_bytes),
        ("heap_bytes", h.heap_bytes),
        ("driver_budget_bytes", h.driver_budget_bytes),
        ("driver_usage_bytes", h.driver_usage_bytes),
        ("live_bytes", a.live.bytes),
        ("local_bytes", a.live.device_local_bytes),
        ("peak_bytes", a.live.peak_bytes),
        ("peak_local_bytes", a.peak_device_local_bytes),
        ("block_capacity_bytes", a.block_capacity_bytes),
        ("allocations", u64::from(a.live.allocations)),
        ("allocated_bytes_total", a.allocated_bytes_total),
        ("allocations_total", a.allocations_total),
        ("allocation_failures", a.allocation_failures),
        ("release_failures", a.release_failures),
        ("deletions_pending", m.deletions.pending as u64),
        ("deletions_drained_total", m.deletions.drained_total),
        ("staging_used_bytes", m.staging_used_bytes),
        ("staging_capacity_bytes", m.staging_capacity_bytes),
        (
            "transient_heap_saved_bytes",
            metrics.rdg.transient_heap_saved_bytes,
        ),
        ("geom_resident_bytes", s.geom_resident_vram_bytes),
        ("geom_roots", u64::from(s.geom_root_pages_resident)),
        ("geom_root_capacity", u64::from(s.geom_root_pages_capacity)),
        ("geom_pages", u64::from(s.geom_stream_pages_resident)),
        (
            "geom_page_capacity",
            u64::from(s.geom_stream_pages_capacity),
        ),
        ("svt_tiles", u64::from(s.svt_tiles_resident)),
        ("svt_tile_capacity", u64::from(s.svt_tiles_capacity)),
        ("vsm_admitted", u64::from(s.vsm_pool_used)),
    ]
    .into_iter()
}

fn class_counters(m: &RenderMemoryStats, class: MemoryClass) -> [(&'static str, u64); 4] {
    let usage = m.allocations.usage(class);
    [
        ("bytes", usage.bytes),
        ("local_bytes", usage.device_local_bytes),
        ("peak_bytes", usage.peak_bytes),
        ("allocations", u64::from(usage.allocations)),
    ]
}

pub(super) fn graph(
    metrics: &RenderThreadMetrics,
    inventory: &engine_runtime::GpuAllocationReport,
) -> serde_json::Value {
    use serde_json::json;
    let m = &metrics.gpu_memory;
    let mut data = json!({"frame":m.frame_id, "pressure":format!("{:?}", m.pressure)});
    for (key, value) in counters(metrics) {
        data[key] = value.into();
    }
    for class in MemoryClass::ALL {
        let name = format!("{class:?}");
        for (key, value) in class_counters(m, class) {
            data["classes"][&name][key] = value.into();
        }
    }
    // Retirements can occur between recording and flush. Never attribute
    // this inventory to the earlier per-frame sample.
    let blocks: Vec<_> = inventory
        .blocks
        .iter()
        .map(|b| {
            let chunks: Vec<_> = b
                .chunks
                .iter()
                .map(|r| {
                    json!({
                        "name":r.name, "offset":r.offset, "occupied_bytes":r.occupied_bytes
                    })
                })
                .collect();
            json!({"capacity_bytes":b.capacity_bytes,"chunks":chunks})
        })
        .collect();
    data["after_flush"] = json!({
        "live_bytes":inventory.stats.live.bytes, "padding_bytes":inventory.padding_bytes,
        "occupied_bytes":inventory.occupied_bytes, "unused_block_bytes":inventory.unused_block_bytes,
        "block_capacity_bytes":inventory.stats.block_capacity_bytes, "blocks":blocks
    });
    data
}

impl<W: Write> Report<W> {
    fn new(mut writer: W, next: u64) -> Result<Self> {
        let schema = RenderThreadMetrics::default();
        write!(writer, "frame,pressure")?;
        for (key, _) in counters(&schema) {
            write!(writer, ",{key}")?;
        }
        for class in MemoryClass::ALL {
            for (key, _) in class_counters(&schema.gpu_memory, class) {
                write!(writer, ",{class:?}_{key}")?;
            }
        }
        writeln!(writer)?;
        Ok(Self { writer, next })
    }

    pub fn record(&mut self, metrics: &RenderThreadMetrics) -> Result<()> {
        let m = &metrics.gpu_memory;
        ensure!(
            m.frame_id == self.next,
            "missing memory sample for frame {}, received {}",
            self.next,
            m.frame_id
        );
        let w = &mut self.writer;
        write!(w, "{},{:?}", m.frame_id, m.pressure)?;
        for (_, value) in counters(metrics) {
            write!(w, ",{value}")?;
        }
        for class in MemoryClass::ALL {
            for (_, value) in class_counters(m, class) {
                write!(w, ",{value}")?;
            }
        }
        writeln!(w)?;
        self.next += 1;
        Ok(())
    }

    pub fn finish(mut self, end: u64) -> Result<()> {
        ensure!(
            self.next == end,
            "incomplete GPU memory report at frame {}",
            self.next
        );
        self.writer.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_rejects_frame_gaps_and_aligns_columns() -> Result<()> {
        let mut bytes = Vec::new();
        let mut report = Report::new(&mut bytes, 11)?;
        let mut metrics = RenderThreadMetrics::default();
        metrics.gpu_memory.frame_id = 12;
        assert!(report.record(&metrics).is_err());
        metrics.gpu_memory.frame_id = 11;
        metrics.gpu_memory.heaps_frame_id = 1;
        metrics.gpu_memory.staging_used_bytes = 456;
        metrics.gpu_stream.svt_tiles_resident = 73;
        report.record(&metrics)?;
        assert!(report.record(&metrics).is_err());
        report.finish(12)?;
        let data = std::str::from_utf8(&bytes)?;
        let mut lines = data.lines();
        let header = lines.next().unwrap().split(',').collect::<Vec<_>>();
        let row = lines.next().unwrap().split(',').collect::<Vec<_>>();
        assert_eq!(header.len(), row.len());
        let columns = header
            .into_iter()
            .zip(row)
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(columns["frame"], "11");
        assert_eq!(columns["heap_sample_frame"], "1");
        assert_eq!(columns["staging_used_bytes"], "456");
        assert_eq!(columns["svt_tiles"], "73");
        assert_eq!(columns["Transient_allocations"], "0");
        assert!(lines.next().is_none());
        Ok(())
    }
}
