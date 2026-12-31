//! Skyway Relay is content plus CPU systems. It has no window, Vulkan or editor dependency.
mod course;
mod hud;
mod movement;
mod runner;
mod systems;
#[cfg(test)]
mod tests;

use anyhow::Result;
use engine_sim::{
    CelestialFrame, SceneBuilder, SceneClock, SceneRegistry, authoring::World, game::GameProject,
};
use glam::Vec3;
use std::path::Path;

pub struct Skyway;

impl GameProject for Skyway {
    const LOGIC: &'static str = "relay-v2";
    const ACTIONS: &'static [&'static str] = &[
        "forward", "back", "left", "right", "jump", "dash", "duck", "pause", "restart", "home",
        "quit",
    ];

    fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
        registry.register("relay", build, std::convert::identity)
    }

    fn inspect(world: &World) -> serde_json::Value {
        systems::inspect(world)
    }
}

fn build(builder: &mut SceneBuilder<'_>, root: &Path, _npcs: usize) -> Result<SceneClock> {
    course::install(builder)?;
    let actor = runner::spawn(builder, root)?;
    systems::register(builder, actor);
    builder.add_extractor(hud::RelayHud);
    Ok(SceneClock {
        hour: 16.,
        cycle_seconds: 0.,
        audit_shots: &[],
        video_cycle_multiplier: 1.,
        sky: |hour| CelestialFrame {
            hour,
            phase: "Afternoon",
            true_sun_dir: course::sun(),
            true_moon_dir: Vec3::Y,
            exposure_ev: -0.45,
            wind_strength: 0.,
        },
    })
}
