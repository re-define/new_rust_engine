//! Scene-authored lighting driven by the same frame input as simulation.
use engine_world::World;
use glam::Vec3;

pub type AuditShot = (&'static str, f32, bool);

#[derive(Debug, Clone, Copy)]
pub struct CelestialFrame {
    pub hour: f32,
    pub phase: &'static str,
    pub true_sun_dir: Vec3,
    pub true_moon_dir: Vec3,
    pub exposure_ev: f32,
    pub wind_strength: f32,
}

pub struct SceneClock {
    pub hour: f64,
    pub cycle_seconds: f32,
    pub audit_shots: &'static [AuditShot],
    /// Minimum number of video lengths to complete a full day.
    pub video_cycle_multiplier: f32,
    pub sky: fn(f32) -> CelestialFrame,
}
impl SceneClock {
    pub fn apply_video_duration(&mut self, seconds: f32) {
        self.cycle_seconds = self
            .cycle_seconds
            .max(seconds * self.video_cycle_multiplier);
    }

    pub fn publish_daylight(
        &mut self,
        world: &mut World,
        hour_override: Option<f32>,
        enabled: bool,
        input: crate::FrameInput,
    ) -> CelestialFrame {
        if let Some(hour) = hour_override {
            self.hour = f64::from(hour);
        } else if enabled && self.cycle_seconds > 0. {
            self.hour =
                (self.hour + 24. * input.game_s() / f64::from(self.cycle_seconds)).rem_euclid(24.);
        }
        let sample = (self.sky)(self.hour as f32);
        if let Some(frame) = world.resource_mut::<CelestialFrame>() {
            *frame = sample;
        } else {
            world.insert_resource(sample);
        }
        sample
    }
}
