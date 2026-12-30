//! One frame decision shared by the World, character jobs and the asynchronous solver.
//! Resource retirement, profiling and streaming deadlines use independent monotonic clocks.

pub const FIXED_HZ: u32 = 60;
pub const FIXED_DT: f32 = 1.0 / FIXED_HZ as f32;
const REALTIME_LIMIT: f64 = 0.05;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimeMode {
    Interactive,
    Benchmark,
    Offline,
    #[default]
    Warmup,
    Paused,
    SingleStep,
}

/// Constructed once at the application boundary. The scene can sample daylight
/// with the admitted delta before the runtime seals the frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInput {
    mode: TimeMode,
    real_s: f64,
    game_s: f64,
    dropped_s: f64,
    cut: bool,
}

impl FrameInput {
    pub const WARMUP: Self = Self::fixed(TimeMode::Warmup, 0.);
    pub const BENCHMARK: Self = Self::fixed(TimeMode::Benchmark, 1. / FIXED_HZ as f64);
    pub const SINGLE_STEP: Self = Self::fixed(TimeMode::SingleStep, 1. / FIXED_HZ as f64);

    const fn fixed(mode: TimeMode, game_s: f64) -> Self {
        Self {
            mode,
            real_s: 0.,
            game_s,
            dropped_s: 0.,
            cut: false,
        }
    }

    pub fn offline(fps: u32) -> anyhow::Result<Self> {
        anyhow::ensure!(fps > 0, "offline frame rate must be positive");
        Ok(Self::fixed(TimeMode::Offline, 1. / f64::from(fps)))
    }

    /// Scale applies only to simulation. Never accumulate paused time as catch-up debt.
    pub fn interactive(real_s: f64, scale: f64) -> Self {
        let real_s = if real_s.is_finite() {
            real_s.max(0.)
        } else {
            0.
        };
        let scaled = real_s * scale;
        if !scaled.is_finite() || scale <= 0. {
            return Self {
                real_s,
                ..Self::fixed(TimeMode::Paused, 0.)
            };
        }
        let game_s = scaled.min(REALTIME_LIMIT);
        Self {
            mode: TimeMode::Interactive,
            real_s,
            game_s,
            dropped_s: scaled - game_s,
            cut: false,
        }
    }

    /// The next snapshot starts a new history without rewinding gameplay or GPU frame IDs.
    pub fn with_camera_cut(mut self) -> Self {
        self.cut = true;
        self
    }

    pub fn mode(self) -> TimeMode {
        self.mode
    }
    pub fn real_s(self) -> f64 {
        self.real_s
    }
    pub fn game_s(self) -> f64 {
        self.game_s
    }
    pub fn dt(self) -> f32 {
        self.game_s as f32
    }
    pub fn dropped_s(self) -> f64 {
        self.dropped_s
    }

    /// The free camera can move while gameplay is paused or slowed.
    pub fn view_dt(self) -> f32 {
        match self.mode {
            TimeMode::Interactive | TimeMode::Paused => self.real_s.min(REALTIME_LIMIT) as f32,
            _ => self.dt(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StepPlan {
    /// Last scheduled tick, or the previous tick for a zero-step update.
    pub last_step: u64,
    pub count: u32,
    /// Display weight for the last simulated pose pair. A debug step shows the latest state.
    pub alpha: f32,
}

impl StepPlan {
    pub fn ids(self) -> std::ops::RangeInclusive<u64> {
        (self.last_step - u64::from(self.count) + 1)..=self.last_step
    }
    pub fn sim_time_s(self) -> f64 {
        self.last_step as f64 / f64::from(FIXED_HZ)
    }
}

/// Frame whose authored collision edits are visible to synchronous queries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QueryStamp {
    pub frame_id: u64,
    pub steps: StepPlan,
}

/// Submitted work represented by a completed asynchronous solver output.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhysicsStamp {
    pub submission_frame: u64,
    pub steps: StepPlan,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTime {
    pub frame_id: u64,
    /// First frame of this continuous stretch of presentation history.
    pub history_epoch: u64,
    pub input: FrameInput,
    /// End of the admitted interval, shared by camera, wind and character logic.
    pub game_end_s: f64,
    pub steps: StepPlan,
}

impl FrameTime {
    pub fn resets_history(self) -> bool {
        self.frame_id == self.history_epoch
    }
    pub fn game_start_s(self) -> f64 {
        self.game_end_s - self.input.game_s
    }
}

#[derive(Default)]
pub struct EngineClock {
    current: FrameTime,
    fraction: f64,
}

impl EngineClock {
    pub fn current(&self) -> FrameTime {
        self.current
    }

    /// Commit a presentation discontinuity discovered after simulation (for
    /// example, a late follow camera). Preserve this frame's id, elapsed time
    /// and admitted step plan, and carry the new epoch into future frames.
    pub fn cut_camera_now(&mut self) -> FrameTime {
        self.current.input = self.current.input.with_camera_cut();
        self.current.history_epoch = self.current.frame_id;
        self.current
    }

    pub fn advance(&mut self, input: FrameInput) -> FrameTime {
        // Accumulate fractions of a step in f64. Snap just below integer boundaries
        // so, for example, 144 samples at 144 Hz complete exactly 60 steps.
        let ticks = self.fraction + input.game_s * f64::from(FIXED_HZ);
        let count = (ticks + 1e-12).floor() as u32;
        self.fraction = (ticks - f64::from(count)).max(0.);
        // After inspecting the latest state, don't rewind to the previous pose
        // when real-time playback resumes on a frame shorter than one tick.
        let alpha = if input.mode == TimeMode::SingleStep
            || (count == 0 && self.current.steps.alpha == 1.)
        {
            1.
        } else {
            self.fraction as f32
        };
        let steps = StepPlan {
            last_step: self.current.steps.last_step + u64::from(count),
            count,
            alpha,
        };
        let frame_id = self.current.frame_id + 1;
        self.current = FrameTime {
            frame_id,
            history_epoch: if input.cut || frame_id == 1 {
                frame_id
            } else {
                self.current.history_epoch
            },
            input,
            game_end_s: steps.sim_time_s() + self.fraction / f64::from(FIXED_HZ),
            steps,
        };
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_samples_conserve_steps_and_time() {
        for fps in [1, 10, 24, 30, 59, 60, 120, 144, 240] {
            let mut clock = EngineClock::default();
            let input = FrameInput::offline(fps).unwrap();
            let mut last = 0;
            for i in 0..fps * 10 {
                let time = clock.advance(input);
                assert!((time.game_start_s() - f64::from(i) / f64::from(fps)).abs() < 1e-10);
                for id in time.steps.ids() {
                    last += 1;
                    assert_eq!(id, last);
                }
            }
            assert_eq!(last, 600);
            assert_eq!(clock.current().steps.last_step, last);
        }
        assert!(FrameInput::offline(0).is_err());
    }

    #[test]
    fn pause_and_single_step_preserve_fraction_without_catch_up() {
        let mut clock = EngineClock::default();
        let half = FrameInput::offline(120).unwrap();
        assert_eq!(clock.advance(half).steps.count, 0);
        for _ in 0..300 {
            let t = clock.advance(FrameInput::interactive(1., 0.));
            assert_eq!((t.steps.last_step, t.steps.alpha), (0, 0.5));
            assert!(t.input.view_dt() > 0.);
        }
        let t = clock.advance(FrameInput::SINGLE_STEP);
        assert_eq!(
            (t.steps.last_step, t.steps.count, t.steps.alpha),
            (1, 1, 1.)
        );
        assert_eq!(clock.advance(FrameInput::WARMUP).steps.alpha, 1.);
        let quarter = FrameInput::offline(240).unwrap();
        let resume = clock.advance(quarter);
        assert_eq!((resume.steps.count, resume.steps.alpha), (0, 1.));
        let next = clock.advance(quarter);
        assert_eq!((next.steps.last_step, next.steps.alpha), (2, 0.));
    }

    #[test]
    fn only_realtime_discards_excess_scaled_time() {
        let mut clock = EngineClock::default();
        for invalid in [-0.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                clock
                    .advance(FrameInput::interactive(invalid, 1.))
                    .game_end_s,
                0.
            );
        }
        let t = clock.advance(FrameInput::interactive(0.1, 1.));
        assert_eq!(t.steps.count, 3);
        assert_eq!(t.input.dropped_s(), 0.05);
        assert_eq!(
            clock.advance(FrameInput::offline(10).unwrap()).steps.count,
            6
        );
        let slow = clock.advance(FrameInput::interactive(1. / 30., 0.5));
        assert_eq!(slow.steps.count, 1);
        assert_eq!(slow.input.view_dt(), 2. * slow.input.dt());
    }
}
