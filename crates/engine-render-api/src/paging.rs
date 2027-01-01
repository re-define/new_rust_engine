//! Shared policies for CPU-managed page pools. Shadow depth pages stay GPU-managed.
use std::collections::BTreeSet;
mod ranges;
pub use ranges::TableRanges;

pub const FEEDBACK_SLOTS: usize = 4096;
pub const FEEDBACK_BYTES: usize = (FEEDBACK_SLOTS + 1) * 8;
pub const FEEDBACK_MASK: u32 = (FEEDBACK_SLOTS - 1) as u32;
const _: () = assert!(FEEDBACK_SLOTS.is_power_of_two());

/// Decode a retired request table in descending priority, then ascending key order.
/// The first pair is reserved for diagnostics. The backing byte slice may be unaligned.
pub fn read_feedback(bytes: &[u8], requests: &mut Vec<(u32, u32)>) -> u32 {
    requests.clear();
    let mut table = bytes[..FEEDBACK_BYTES]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|pair| bytemuck::pod_read_unaligned::<[u32; 2]>(pair));
    let [failed, _] = table.next().unwrap();
    requests.extend(table.filter_map(|[key, priority]| (key != 0).then_some((key, priority))));
    requests.sort_unstable_by_key(|&(key, priority)| (std::cmp::Reverse(priority), key));
    failed
}

/// Per-frame limits. Pinned roots take precedence over optional detail.
#[derive(Clone, Copy, Debug)]
pub struct PageBudgets {
    /// Frames a mesh and its pinned geometry pages may remain unused before retirement.
    pub geometry_idle_frames: u32,
    pub geometry_installs: usize,
    /// Subset of geometry installs available for requests from shadow views only.
    pub shadow_geometry_installs: usize,
    pub texture_uploads: u32,
    pub runtime_texture_uploads: u32,
    pub shadow_updates: u32,
    /// Per-pass hardware voxel raster jobs. Only scenes with voxel data allocate the lists.
    pub hardware_brick_jobs: u32,
    /// Optional lower per-queue workgroup cap for constrained workloads and stress tests.
    pub shadow_job_limit: u32,
}

impl Default for PageBudgets {
    fn default() -> Self {
        Self {
            geometry_idle_frames: 120,
            geometry_installs: 24,
            shadow_geometry_installs: 6,
            texture_uploads: 64,
            runtime_texture_uploads: 8,
            shadow_updates: 160,
            hardware_brick_jobs: 1 << 19,
            shadow_job_limit: u32::MAX,
        }
    }
}

/// One ordered entry per evictable page, including the logical page or physical slot
/// used by its owner. Older frames first, finer detail first within a frame.
#[derive(Default)]
pub struct PageLru(BTreeSet<(u64, u32, u32)>);

impl PageLru {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn touch(&mut self, key: u32, detail: u32, previous: Option<u64>, frame: u64) {
        if let Some(old) = previous {
            if old == frame {
                return;
            }
            self.remove(key, detail, old);
        }
        self.0.insert((frame, detail, key));
    }

    pub fn remove(&mut self, key: u32, detail: u32, frame: u64) {
        self.0.remove(&(frame, detail, key));
    }

    pub fn take_oldest(&mut self, completed: u64, eligible: impl Fn(u32) -> bool) -> Option<u32> {
        let entry = self
            .0
            .range(..=(completed, u32::MAX, u32::MAX))
            .find(|&&(_, _, key)| eligible(key))
            .copied()?;
        self.0.remove(&entry);
        Some(entry.2)
    }
}

/// A short overload window and a much longer recovery window avoid changing
/// the cut on every frame near a budget boundary.
#[derive(Default)]
pub struct QualityScale {
    step: u8,
    high: u8,
    low: u8,
}

impl QualityScale {
    pub fn update(&mut self, pressure: f32) -> f32 {
        self.high = if pressure > 0.85 {
            self.high.saturating_add(1)
        } else {
            0
        };
        self.low = if pressure < 0.70 {
            self.low.saturating_add(1)
        } else {
            0
        };
        if pressure > 1.0 || self.high >= 2 {
            self.step = (self.step + 1).min(12);
            self.high = 0;
        } else if self.low >= 30 {
            self.step = self.step.saturating_sub(1);
            self.low = 0;
        }
        (self.step as f32 / 4.0).exp2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_pages_do_not_grow_the_queue_or_evict_in_flight_data() {
        let mut lru = PageLru::default();
        lru.touch(2, 0, None, 1);
        lru.touch(3, 1, None, 1);
        lru.touch(4, 0, None, 1);
        for i in 2..1000 {
            lru.touch(4, 0, Some(i - 1), i);
        }
        assert_eq!(lru.0.len(), 3);
        assert_eq!(lru.take_oldest(2, |k| k != 2), Some(3));
        assert_eq!(lru.take_oldest(2, |k| k != 2), None);
        assert_eq!(lru.take_oldest(2, |_| true), Some(2));
        assert_eq!(lru.take_oldest(999, |_| true), Some(4));
    }

    #[test]
    fn feedback_keeps_high_priority_tail_and_counts_failed_probes() {
        let mut table = vec![[0u32; 2]; FEEDBACK_SLOTS + 1];
        table[0][0] = 42;
        table[1] = [16, 5];
        table[300] = [11, 5];
        table[FEEDBACK_SLOTS] = [8, 30];
        let mut out = vec![(1, 1)];
        // A byte offset into a readback allocation need not align to a u32.
        let mut words = vec![0u32; FEEDBACK_BYTES / 4 + 1];
        let buffer = &mut bytemuck::cast_slice_mut::<_, u8>(&mut words)[1..1 + FEEDBACK_BYTES];
        buffer.copy_from_slice(bytemuck::cast_slice(&table));
        assert_eq!(read_feedback(buffer, &mut out), 42);
        assert_eq!(out, [(8, 30), (11, 5), (16, 5)]);
    }

    #[test]
    fn pressure_hysteresis() {
        let mut q = QualityScale::default();
        assert_eq!(q.update(0.86), 1.0);
        let coarse = q.update(0.86);
        assert!(coarse > 1.0);
        for _ in 0..29 {
            assert_eq!(q.update(0.65), coarse);
        }
        assert_eq!(q.update(0.65), 1.0);
        assert!(q.update(1.1) > 1.0);
    }
}
