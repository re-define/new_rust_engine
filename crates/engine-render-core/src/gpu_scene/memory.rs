//! Per-frame observation of physical allocations and render-thread memory.
//! Logical page residency is reported separately by GpuStreamStats.
use super::GpuSceneCache;
pub use engine_telemetry::{MemoryPressure, RenderMemoryStats};

#[derive(Default)]
pub(super) struct MemoryMonitor {
    last: RenderMemoryStats,
    sample_in: u32,
}

impl GpuSceneCache {
    /// Last successfully recorded frame. No GPU wait or allocator traversal.
    pub fn memory_stats(&self) -> &RenderMemoryStats {
        &self.memory.last
    }

    pub(crate) fn record_memory(
        &mut self,
        frame_id: u64,
        local_budget_bytes: u64,
        transfer: &crate::GpuTransferStaging,
    ) {
        let monitor = &mut self.memory;
        let stats = &mut monitor.last;
        if monitor.sample_in == 0 || frame_id < stats.frame_id {
            stats.heaps = self.device.memory_budget();
            stats.heaps_frame_id = frame_id;
            monitor.sample_in = 30;
        }
        monitor.sample_in -= 1;
        stats.frame_id = frame_id;
        stats.allocations = self.device.memory_stats();
        stats.local_budget_bytes = local_budget_bytes;
        stats.pressure = stats.pressure.next(
            stats.heaps,
            stats.allocations.live.device_local_bytes,
            local_budget_bytes,
        );
        stats.deletions = self.deletions.stats();
        let staging = &transfer.staging;
        stats.staging_capacity_bytes = staging.capacity;
        stats.staging_used_bytes = staging.capacity - staging.available_bytes();
    }
}
