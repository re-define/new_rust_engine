//! Daylight and exposure controls shared by Studio and scene packages.
pub mod day_night;
use crate::day_night::{CelestialFrame, sample_celestial};
use engine_core::EntityId;
use engine_world::{LightComponent, World};
use glam::DVec3;
pub type AuditShot = (&'static str, f32, bool);
pub const DEFAULT_AUDIT_SHOTS: &[AuditShot] = &[
    ("early_moving_sun", 0.32, true),
    ("early_steady_sun", 0.32, false),
    ("late_moving_sun", 0.82, true),
];

/// Shared 24-hour celestial light rig controller for studio scenes.
pub struct SceneLightRig {
    pub sun_entity: EntityId,
    pub sky_fill_entity: EntityId,
    pub uplight_entities: Vec<EntityId>,
    pub beacon_entities: Vec<(EntityId, bool /* warm */)>,
    pub audit_shots: &'static [AuditShot],
    pub hour: f32,
    pub cycle_seconds: f32,
    /// Per-scene pacing factor used by `--record-video` (`cycle_seconds = (seconds * mult).max(min)`).
    pub video_cycle_multiplier: f32,
    pub min_video_cycle_seconds: f32,
}

impl SceneLightRig {
    pub fn apply_video_duration(&mut self, seconds: f32) {
        self.cycle_seconds =
            (seconds * self.video_cycle_multiplier).max(self.min_video_cycle_seconds);
    }

    pub fn update_day_night(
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

        let sun_rot = LightComponent::aiming_rotation(-cel.key_toward_sky);
        world.set_world_transform(self.sun_entity, DVec3::ZERO, sun_rot, None);
        if let Some(l) = world.component_mut::<LightComponent>(self.sun_entity) {
            l.color = cel.key_color;
            l.intensity = 2.15 * cel.key_intensity_scale;
        }

        if let Some(l) = world.component_mut::<LightComponent>(self.sky_fill_entity) {
            l.color = cel.sky_fill_color;
            l.intensity = 0.44 * cel.sky_fill_intensity_scale;
        }

        for &u in &self.uplight_entities {
            if let Some(l) = world.component_mut::<LightComponent>(u) {
                l.intensity = 34.0 * cel.beacon_intensity_scale;
            }
        }
        for &(b, warm) in &self.beacon_entities {
            if let Some(l) = world.component_mut::<LightComponent>(b) {
                let base = if warm { 26.0 } else { 24.0 };
                l.intensity = base * cel.beacon_intensity_scale;
            }
        }
        cel
    }
}
