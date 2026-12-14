//! A compact exercise course. Only scene intent and presentation live here.
//! Both the demo and keyboard use the regular ECS controller and animation graph.
mod course;
mod pilot;
mod view;

use anyhow::Result;
use engine_mover::MoverComponent;
use engine_runtime::scene::{SceneBuilder, SceneRegistry};
use glam::{DVec3, Quat, Vec3};
use scene_shared::{
    SceneClock,
    couriers::{self, Courier},
};
use std::path::Path;

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("traversal", build, |eye| eye)
}

fn build(engine: &mut SceneBuilder, assets: &Path, count: usize) -> Result<SceneClock> {
    scene_shared::daylight(engine)?;
    course::build(engine, assets)?;
    couriers::spawn(engine, assets, count, |i| {
        let home = if i == 0 {
            DVec3::ZERO
        } else {
            DVec3::new(5.5, 0., (i - 1) as f64 * 1.5)
        };
        Courier {
            home,
            jade: false,
            behavior: Box::new(pilot::Pilot::new(home)),
        }
    })?;
    let actor = engine
        .world()
        .query::<MoverComponent>()
        .find(|(_, m)| m.state.position == DVec3::ZERO)
        .map(|(id, _)| id);
    if let Some(id) = actor {
        view::install(engine, id);
    }
    Ok(SceneClock {
        audit_shots: &[
            ("vault", 0.22, false),
            ("mantle", 0.36, false),
            ("slide", 0.55, false),
        ],
        hour: 14.7,
        cycle_seconds: 1800.,
        video_cycle_multiplier: 300.,
        min_video_cycle_seconds: 1800.,
    })
}
