//! Device and allocator telemetry in bytes. The backend provides heap
//! readings and allocation events. Presentation uses the same units.
/// Purpose is independent of memory placement. An upload may be device-local.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryClass {
    Scene,
    Geometry,
    GeometryPool,
    Texture,
    TexturePool,
    Shadow,
    Visibility,
    Frame,
    Target,
    Transient,
    RayTracing,
    Compute,
    Upload,
    Readback,
}

impl MemoryClass {
    pub const ALL: [Self; Self::Readback as usize + 1] = [
        Self::Scene,
        Self::Geometry,
        Self::GeometryPool,
        Self::Texture,
        Self::TexturePool,
        Self::Shadow,
        Self::Visibility,
        Self::Frame,
        Self::Target,
        Self::Transient,
        Self::RayTracing,
        Self::Compute,
        Self::Upload,
        Self::Readback,
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    /// Bound allocation sizes, including Vulkan requirements but excluding
    /// padding before each suballocation in its parent memory block.
    pub bytes: u64,
    pub device_local_bytes: u64,
    pub peak_bytes: u64,
    pub allocations: u32,
}
impl MemoryUsage {
    fn add(&mut self, size: u64, local: bool) {
        self.bytes += size;
        self.peak_bytes = self.peak_bytes.max(self.bytes);
        if local {
            self.device_local_bytes += size;
        }
        self.allocations += 1;
    }

    fn remove(&mut self, size: u64, local: bool) {
        self.bytes = self.bytes.saturating_sub(size);
        if local {
            self.device_local_bytes = self.device_local_bytes.saturating_sub(size);
        }
        self.allocations = self.allocations.saturating_sub(1);
    }
}

/// Allocator block capacity includes reusable space and all memory types.
/// Device-local bytes are a subset of live bytes, even on a unified GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemoryStats {
    pub live: MemoryUsage,
    pub peak_device_local_bytes: u64,
    pub block_capacity_bytes: u64,
    /// Cumulative allocation traffic, including allocations that have since been freed.
    pub allocated_bytes_total: u64,
    pub allocations_total: u64,
    pub allocation_failures: u64,
    pub release_failures: u64,
    classes: [MemoryUsage; MemoryClass::ALL.len()],
}
impl GpuMemoryStats {
    pub fn usage(&self, class: MemoryClass) -> MemoryUsage {
        self.classes[class as usize]
    }

    pub fn charge(&mut self, class: MemoryClass, size: u64, local: bool) {
        self.live.add(size, local);
        // Traffic outlives individual allocations. A full historical counter
        // must not wrap or interrupt updates to the live per-class ledger.
        self.allocated_bytes_total = self.allocated_bytes_total.saturating_add(size);
        self.allocations_total = self.allocations_total.saturating_add(1);
        self.classes[class as usize].add(size, local);
        self.peak_device_local_bytes = self
            .peak_device_local_bytes
            .max(self.live.device_local_bytes);
    }

    pub fn release(&mut self, class: MemoryClass, size: u64, local: bool) {
        self.live.remove(size, local);
        self.classes[class as usize].remove(size, local);
    }
}

/// Physical heap telemetry. Driver usage includes resources outside this allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceMemoryBudget {
    pub heap_bytes: u64,
    pub driver_budget_bytes: u64,
    pub driver_usage_bytes: u64,
}

/// Counts timeline records. A single record can own many allocations.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeletionStats {
    pub pending: usize,
    pub drained_total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    #[default]
    Normal,
    High,
    Critical,
}

impl MemoryPressure {
    pub fn next(self, heaps: DeviceMemoryBudget, live_local: u64, target: u64) -> Self {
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

/// Logical FastGeo column slots. These counters exclude static cluster pages and GPU heaps.
#[derive(Default, Clone, Copy, Debug)]
pub struct FastGeoSlotStats {
    pub live: u32,
    pub free: u32,
    pub largest_hole: u32,
    pub end: u32,
    pub peak: u32,
    pub merges_this_frame: u32,
}

#[cfg(test)]
mod tests {
    use super::{DeviceMemoryBudget as Heaps, GpuMemoryStats, MemoryClass, MemoryPressure::*};

    #[test]
    fn cumulative_traffic_saturates_without_losing_live_allocations() {
        let mut stats = GpuMemoryStats::default();
        stats.charge(MemoryClass::Upload, u64::MAX, false);
        stats.release(MemoryClass::Upload, u64::MAX, false);
        stats.charge(MemoryClass::Texture, 512, true);
        assert_eq!(stats.allocated_bytes_total, u64::MAX);
        assert_eq!(stats.allocations_total, 2);
        assert_eq!(stats.live.bytes, 512);
        assert_eq!(stats.live.peak_bytes, u64::MAX);
        assert_eq!(stats.peak_device_local_bytes, 512);
        assert_eq!(stats.usage(MemoryClass::Upload).allocations, 0);
        assert_eq!(stats.usage(MemoryClass::Texture).device_local_bytes, 512);
    }

    #[test]
    fn memory_pressure_gauges_handle_hysteresis_and_unavailable_budgets() {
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
