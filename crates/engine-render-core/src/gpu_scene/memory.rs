//! Per-frame observation of physical allocations and render-thread memory.
//! Logical page residency is reported separately by GpuStreamStats.
use super::GpuSceneCache;
use engine_rhi_vulkan::{DeletionStats, DeviceMemoryBudget, GpuMemoryStats};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    #[default]
    Normal,
    High,
    Critical,
}

impl MemoryPressure {
    fn next(self, heaps: DeviceMemoryBudget, live_local: u64, target: u64) -> Self {
        let (used, limit) = if heaps.driver_budget_bytes > 0 {
            (heaps.driver_usage_bytes, heaps.driver_budget_bytes)
        } else {
            (live_local, heaps.heap_bytes)
        };
        // The two gauges overlap. Compare them independently, never add them.
        let at_least = |percent: u128| {
            [(used, limit), (live_local, target)]
                .into_iter()
                .any(|(used, limit)| {
                    limit != 0 && u128::from(used) * 100 >= u128::from(limit) * percent
                })
        };
        if at_least(if self == Self::Critical { 92 } else { 97 }) {
            Self::Critical
        } else if at_least(if self == Self::Normal { 90 } else { 85 }) {
            Self::High
        } else {
            Self::Normal
        }
    }
}

/// Pressure is diagnostic. It never alters page policy, queue sizes or rendering.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderMemoryStats {
    pub frame_id: u64,
    pub allocations: GpuMemoryStats,
    pub heaps: DeviceMemoryBudget,
    /// Frame at which the driver heap counters were actually queried.
    pub heaps_frame_id: u64,
    pub pressure: MemoryPressure,
    pub local_budget_bytes: u64,
    pub deletions: DeletionStats,
    pub staging_capacity_bytes: u64,
    /// Current ring occupancy, including alignment padding and in-flight copies.
    pub staging_used_bytes: u64,
}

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

#[cfg(test)]
mod tests {
    use super::{DeviceMemoryBudget as Heaps, MemoryPressure::*};

    #[test]
    fn overlapping_gauges_are_independent_and_hysteretic() {
        let heaps = Heaps {
            heap_bytes: 2000,
            driver_usage_bytes: 850,
            driver_budget_bytes: 1000,
        };
        assert_eq!(Normal.next(heaps, 850, 1000), Normal);
        assert_eq!(Normal.next(heaps, 900, 1000), High);
        assert_eq!(Normal.next(heaps, 970, 1000), Critical);
        assert_eq!(Critical.next(heaps, 920, 1000), Critical);
        assert_eq!(Critical.next(heaps, 910, 1000), High);
        assert_eq!(High.next(heaps, 100, 1000), High);
        assert_eq!(
            High.next(
                Heaps {
                    driver_usage_bytes: 849,
                    ..heaps
                },
                0,
                0
            ),
            Normal
        );
        assert_eq!(
            Normal.next(
                Heaps {
                    driver_usage_bytes: 1010,
                    ..heaps
                },
                0,
                0
            ),
            Critical
        );
    }

    #[test]
    fn unavailable_budget_falls_back_without_overflow() {
        let heaps = Heaps {
            heap_bytes: 100,
            ..Heaps::default()
        };
        assert_eq!(Normal.next(heaps, 90, 0), High);
        assert_eq!(Normal.next(heaps, 97, 0), Critical);
        assert_eq!(Normal.next(Heaps::default(), u64::MAX, 0), Normal);
        assert_eq!(Normal.next(Heaps::default(), u64::MAX, u64::MAX), Critical);
    }
}
