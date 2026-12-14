//! Common authoring utilities and actor setup. Each package owns placement and behavior.
pub mod couriers;
pub mod landscape;
mod mannequin;
mod random;
use anyhow::Result;
use engine_assets::{AssetRegistry, ColliderShape, MaterialAsset};
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::scene::SceneBuilder;
use engine_world::{EntitySpawnDesc, LightComponent};
use glam::{DVec3, Quat, Vec3};
pub use random::Lcg;
use std::path::Path;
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
    pub hour: f64,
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
        input: engine_runtime::FrameInput,
    ) -> CelestialFrame {
        if let Some(ov) = hour_override {
            self.hour = f64::from(ov);
        } else if day_cycle_enabled {
            self.hour = (self.hour + 24.0 * input.game_s() / f64::from(self.cycle_seconds))
                .rem_euclid(24.0);
        }
        let cel = sample_celestial(self.hour as f32);

        if let Some(sample) = world.resource_mut::<CelestialFrame>() {
            *sample = cel;
        } else {
            world.insert_resource(cel);
        }
        cel
    }
}

pub fn paint(reg: &AssetRegistry, name: &str, base_color: [f32; 4], metallic: f32) -> AssetId {
    reg.insert_named(
        name,
        MaterialAsset {
            name: name.into(),
            base_color,
            roughness: 0.55,
            metallic,
            ..Default::default()
        },
    )
    .id
}
pub fn body(
    entity: EntityId,
    kind: BodyKind,
    position: DVec3,
    shape: ColliderShape,
) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity,
        kind,
        position,
        shape: shape.into(),
        rotation: Quat::IDENTITY,
        mass: if kind == BodyKind::Dynamic { 2. } else { 0. },
        friction: 0.62,
        restitution: 0.14,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}
enum Daylight {
    Sun,
    SkyFill,
}

pub fn daylight(engine: &mut SceneBuilder) -> Result<()> {
    let tags = T::LIGHT | T::LIGHT_INFINITE | T::PERSISTENT;
    let sun_entity = engine.world().spawn(EntitySpawnDesc {
        tags,
        light: Some(
            LightComponent::directional([1., 0.9, 0.8], 2., 0.4, 0.).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    let sky_fill_entity = engine.world().spawn(EntitySpawnDesc {
        tags,
        rotation: LightComponent::aiming_rotation(Vec3::new(0.4, -0.85, -0.32).normalize()),
        light: Some(LightComponent::directional(
            [0.55, 0.72, 0.95],
            0.45,
            1.,
            0.8,
        )),
        ..Default::default()
    })?;
    engine.world().insert_component(sun_entity, Daylight::Sun);
    engine
        .world()
        .insert_component(sky_fill_entity, Daylight::SkyFill);
    engine.world_graph().add(
        engine_runtime::SystemSpec::new("Daylight")
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
            .reads(&["CelestialFrame", "Daylight"])
            .writes(&["LightComponent", "SunTransform"]),
        |world, _, cmd| {
            let Some(cel) = world.resource::<CelestialFrame>() else {
                return;
            };
            for (id, kind) in world.query::<Daylight>() {
                let Some(mut light) = world.component::<LightComponent>(id).copied() else {
                    continue;
                };
                match kind {
                    Daylight::Sun => {
                        cmd.transform(
                            id,
                            DVec3::ZERO,
                            LightComponent::aiming_rotation(-cel.key_toward_sky),
                            None,
                        );
                        light.color = cel.key_color;
                        light.intensity = 2.15 * cel.key_intensity_scale;
                    }
                    Daylight::SkyFill => {
                        light.color = cel.sky_fill_color;
                        light.intensity = 0.44 * cel.sky_fill_intensity_scale;
                    }
                }
                cmd.insert(id, light);
            }
        },
    );
    Ok(())
}
