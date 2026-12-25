//! Headless benchmark, capture, flicker-audit, GPU/memory/streaming CSV telemetry,
//! RDG HTML system-graph export, and native H.264 MP4 recording harness completely
//! decoupled from interactive Studio UI (`engine-ui` / `gpui`).

pub mod benchmark;
pub mod camera;
pub mod capture;
pub mod gpu_report;
pub mod graphs;
pub mod memory_report;
pub mod stream_report;
pub mod video;

use std::path::Path;

/// Create all missing parent directories of `path`.
pub fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// Convert a byte count to mebibytes (MiB).
pub fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Return the 0-based index of the P95 sample in a sorted slice of length `len`.
pub fn p95_index(len: usize) -> usize {
    (len * 95).div_ceil(100).saturating_sub(1)
}
