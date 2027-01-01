//! Prediction follows game-view time. Offline sampling, cuts and discontinuous
//! frame ids discard timing history. IO wall-clock jitter is not a time source.
use super::*;

#[derive(Default)]
pub(super) struct ReadyHistory {
    frame: Option<u64>,
    starts: [f64; 32],
    frames: usize,
    now: f64,
    last_sample: f64,
    samples: [f32; 32],
    count: usize,
    head: usize,
}

impl ReadyHistory {
    pub(super) fn begin(&mut self, frame: Option<u64>, dt: Option<f32>) {
        let (Some(frame), Some(dt)) = (frame, dt.filter(|s| *s > 0.)) else {
            if self.frame.is_some() {
                *self = Self::default();
            }
            return;
        };
        if self
            .frame
            .is_some_and(|last| last.checked_add(1) != Some(frame))
        {
            *self = Self::default();
        }
        self.frame = Some(frame);
        self.now += f64::from(dt);
        self.starts[frame as usize % self.starts.len()] = self.now;
        self.frames = (self.frames + 1).min(self.starts.len());
        if self.now - self.last_sample > 2. {
            self.count = 0;
            self.head = 0;
        }
    }

    // Only a successful asynchronous cold activation may train the predictor.
    // Ignore stale completions and requests made before the last cut.
    pub(super) fn published(&mut self, requested: u64) {
        let Some(age) = self.frame.and_then(|f| f.checked_sub(requested)) else {
            return;
        };
        if age == 0 || age >= self.frames as u64 {
            return;
        }
        let start = self.starts[requested as usize % self.starts.len()];
        self.samples[self.head] = (self.now - start) as f32;
        self.last_sample = self.now;
        self.head = (self.head + 1) % self.samples.len();
        self.count = (self.count + 1).min(self.samples.len());
    }

    fn lookahead(&self, base: f32) -> f32 {
        if base == 0. || self.count < 4 {
            return base;
        }
        let mut samples = self.samples;
        let rank = (self.count * 95).div_ceil(100) - 1;
        let (_, value, _) = samples[..self.count].select_nth_unstable_by(rank, f32::total_cmp);
        value.clamp(base, base * 2.)
    }
}

impl World {
    /// Bounds queue feedback to twice the configured lead. The camera's
    /// prediction_limit_m still applies and zero disables prediction entirely.
    pub fn streaming_lookahead_s(&self) -> f32 {
        self.partition
            .ready_history
            .lookahead(self.config.lookahead_s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_prediction_is_bounded_and_rejects_pre_cut_or_stale_frames() {
        let mut times = ReadyHistory::default();
        for n in 1..=12 {
            times.begin(Some(n), Some(0.1));
            if n >= 9 {
                times.published(n - 8);
            }
        }
        assert_eq!(times.lookahead(0.25), 0.50);
        assert_eq!(times.lookahead(0.), 0.);
        times.begin(Some(13), None);
        times.begin(Some(14), Some(0.1));
        for _ in 0..4 {
            times.published(12);
        }
        assert_eq!(times.lookahead(0.25), 0.25);
        times.begin(None, Some(0.25));
        assert_eq!(times.count, 0);
    }
}
