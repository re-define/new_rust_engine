/// Single frame timing sample stored inside `FrameTimelineHistory`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimingSample {
    pub frame_ms: f32,
    pub hitch: bool,
}

/// One resource bar in the 2D RDG Transient Memory Aliasing Gantt timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RdgGanttEntry {
    pub name: String,
    pub is_buffer: bool,
    pub byte_start: u64,
    pub byte_end: u64,
    pub first_use: u32,
    pub last_use: u32,
    pub touches_async: bool,
}

/// Snapshot of compiled RDG & RHI efficiency metrics published per frame to Studio UI.
#[derive(Clone, Debug, Default)]
pub struct RdgTelemetrySummary {
    pub transient_physical_bytes: u64,
    pub transient_saved_bytes: u64,
    pub buffer_transient_saved_bytes: u64,
    pub executed_passes: u32,
    pub merged_render_passes: u32,
    pub merged_render_passes_hoisted: u32,
    pub async_compute_passes: u32,
    pub transfer_passes: u32,
    pub cross_queue_forks: u32,
    pub parallel_recorded_passes: u32,
    pub parallel_secondary_cmds: u32,
    pub bind_calls_saved: u32,
    pub placed_cache_hits: u32,
    pub placed_cache_misses: u32,
    pub barriers_input: u32,
    pub barriers_submitted: u32,
    pub gantt: Vec<RdgGanttEntry>,
}

/// 120-frame rolling performance timeline, hitch detector (`frame_ms > 2x avg`), and
/// RDG transient memory + Sync2 barrier folding + 2D Gantt summary published to Studio UI.
#[derive(Clone, Debug, Default)]
pub struct FrameTimelineHistory {
    pub samples: std::collections::VecDeque<FrameTimingSample>,
    pub avg_frame_ms: f32,
    pub p99_frame_ms: f32,
    /// Threshold used to classify the most recent sample, before it entered the window.
    pub hitch_threshold_ms: f32,
    pub hitch_count: u32,
    pub latest_hitch: bool,
    pub rdg: RdgTelemetrySummary,
}

impl FrameTimelineHistory {
    pub const CAPACITY: usize = 120;

    pub fn push(&mut self, mut sample: FrameTimingSample) {
        let baseline = if self.samples.len() >= 8 {
            self.avg_frame_ms
        } else {
            16.67
        };
        self.hitch_threshold_ms = (baseline * 2.0).max(20.0);
        sample.hitch = sample.frame_ms > self.hitch_threshold_ms;
        self.latest_hitch = sample.hitch;
        if sample.hitch {
            self.hitch_count = self.hitch_count.saturating_add(1);
        }
        if self.samples.len() >= Self::CAPACITY {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
        self.recompute_stats();
    }

    pub fn update_rdg_summary(&mut self, s: RdgTelemetrySummary) {
        self.rdg = s;
    }

    fn recompute_stats(&mut self) {
        let len = self.samples.len();
        debug_assert!((1..=Self::CAPACITY).contains(&len));
        // Nearest-rank P99 skips floor(N / 100) of the slowest frames.
        // For this window only the two largest values can contribute.
        const { assert!(Self::CAPACITY < 200) };
        let mut slowest = f32::from_bits(u32::MAX); // Minimum under total_cmp.
        let mut second = slowest;
        let mut sum = 0.0f32;
        for sample in &self.samples {
            sum += sample.frame_ms;
            if sample.frame_ms.total_cmp(&second).is_gt() {
                second = sample.frame_ms;
                if second.total_cmp(&slowest).is_gt() {
                    std::mem::swap(&mut slowest, &mut second);
                }
            }
        }
        self.avg_frame_ms = sum / len as f32;
        self.p99_frame_ms = if len < 100 { slowest } else { second };
    }

    #[inline]
    pub fn transient_saved_percent(&self) -> f32 {
        let total = u128::from(self.rdg.transient_physical_bytes)
            + u128::from(self.rdg.transient_saved_bytes);
        if total == 0 {
            0.0
        } else {
            (self.rdg.transient_saved_bytes as f64 / total as f64 * 100.0) as f32
        }
    }

    #[inline]
    pub fn barriers_folded(&self) -> u32 {
        self.rdg
            .barriers_input
            .saturating_sub(self.rdg.barriers_submitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_p99_matches_nearest_rank_across_ties_and_evictions() {
        let mut history = FrameTimelineHistory::default();
        let mut elapsed = Vec::new();
        for frame in 0..4 * FrameTimelineHistory::CAPACITY {
            let frame_ms = match frame {
                0 | 100 | 101 => 240.0,
                120..=239 => (frame - 120) as f32,
                240..=359 => (359 - frame) as f32,
                _ => ((frame * 53) % 37) as f32 * 0.7,
            };
            history.push(FrameTimingSample {
                frame_ms,
                hitch: false,
            });
            elapsed.push(frame_ms);
            let start = elapsed.len().saturating_sub(FrameTimelineHistory::CAPACITY);
            let window = &elapsed[start..];
            let mean = window.iter().sum::<f32>() / window.len() as f32;
            assert_eq!(history.avg_frame_ms, mean, "mean at frame {frame}");
            let mut sorted = window.to_vec();
            sorted.sort_unstable_by(f32::total_cmp);
            let rank = (sorted.len() * 99).div_ceil(100) - 1;
            assert_eq!(history.p99_frame_ms, sorted[rank], "P99 at frame {frame}");
        }
    }

    #[test]
    fn timeline_history_bounds_capacity_and_reports_hitch_thresholds() {
        let mut h = FrameTimelineHistory::default();
        for i in 1..=130u64 {
            let ms = if i == 50 { 42.0 } else { 8.0 };
            h.push(FrameTimingSample {
                frame_ms: ms,
                hitch: false,
            });
            if i == 100 {
                assert_eq!(h.p99_frame_ms, 8.0, "one spike is above the 99th sample");
            }
        }
        assert_eq!(h.samples.len(), FrameTimelineHistory::CAPACITY);
        assert_eq!(h.hitch_count, 1);
        assert_eq!(h.samples.iter().filter(|s| s.hitch).count(), 1);
        assert_eq!(h.p99_frame_ms, 8.0);
        h.push(FrameTimingSample {
            frame_ms: 36.0,
            hitch: false,
        });
        assert_eq!(h.p99_frame_ms, 36.0);

        let mut history = FrameTimelineHistory::default();
        for frame_ms in [25.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, 200.0] {
            history.push(FrameTimingSample {
                frame_ms,
                hitch: false,
            });
        }
        assert!(!history.samples.front().unwrap().hitch);
        assert!(history.latest_hitch);
        assert_eq!(history.hitch_threshold_ms, 20.25);
        assert_eq!(history.hitch_count, 1);
    }

    #[test]
    fn rdg_summary_distinguishes_physical_and_saved_memory() {
        let mut h = FrameTimelineHistory::default();

        h.update_rdg_summary(RdgTelemetrySummary {
            transient_physical_bytes: 192 * 1024 * 1024,
            transient_saved_bytes: 64 * 1024 * 1024,
            barriers_input: 372,
            barriers_submitted: 110,
            ..Default::default()
        });
        assert_eq!(h.transient_saved_percent(), 25.0);
        assert_eq!(h.barriers_folded(), 262);
    }

    #[test]
    fn transient_saved_percent_handles_large_independent_totals() {
        let mut history = FrameTimelineHistory::default();
        assert_eq!(history.transient_saved_percent(), 0.0);
        for (physical, saved, expected) in [
            (u64::MAX, u64::MAX, 50.0),
            (1 << 63, 1 << 63, 50.0),
            (u64::MAX, u64::MAX / 3, 25.0),
            (0, u64::MAX, 100.0),
        ] {
            history.update_rdg_summary(RdgTelemetrySummary {
                transient_physical_bytes: physical,
                transient_saved_bytes: saved,
                ..Default::default()
            });
            assert_eq!(history.transient_saved_percent(), expected);
        }
    }
}
