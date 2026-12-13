//! Daylight and exposure controls shared by Studio and scene packages.
pub mod day_night;
use crate::day_night::{CelestialFrame, sample_celestial};
use engine_world::World;
pub type AuditShot = (&'static str, f32, bool);
pub const DEFAULT_AUDIT_SHOTS: &[AuditShot] = &[
    ("early_moving_sun", 0.32, true),
    ("early_steady_sun", 0.32, false),
    ("late_moving_sun", 0.82, true),
];

/// Studio input. Cameras and scene systems sample the same frame of the clock.
pub struct SceneClock {
    pub audit_shots: &'static [AuditShot],
    pub hour: f32,
    pub cycle_seconds: f32,
    /// Per-scene pacing factor used by `--record-video` (`cycle_seconds = (seconds * mult).max(min)`).
    pub video_cycle_multiplier: f32,
    pub min_video_cycle_seconds: f32,
}

impl SceneClock {
    pub fn apply_video_duration(&mut self, seconds: f32) {
        self.cycle_seconds =
            (seconds * self.video_cycle_multiplier).max(self.min_video_cycle_seconds);
    }

    pub fn publish_daylight(
        &mut self,
        world: &mut World,
        hour_override: Option<f32>,
        day_cycle_enabled: bool,
        dt: f32,
    ) -> CelestialFrame {
        if let Some(ov) = hour_override {
            self.hour = ov;
        } else if day_cycle_enabled {
            self.hour = (self.hour + 24.0 * dt / self.cycle_seconds).rem_euclid(24.0);
        }
        let cel = sample_celestial(self.hour);

        if let Some(sample) = world.resource_mut::<CelestialFrame>() {
            *sample = cel;
        } else {
            world.insert_resource(cel);
        }
        cel
    }
}
