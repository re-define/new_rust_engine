//! Shared camera projection, TAA jitter, and initial streaming priming helpers
//! used by both headless harness runners and interactive Studio.

use engine_render_core::CameraSnapshot;
use engine_runtime::{
    EngineRuntime,
    camera::CameraPath,
    scene::{CelestialFrame, SceneClock, ScenePackage},
};
use glam::DVec3;

fn aspect([width, height]: [u32; 2]) -> f32 {
    (width.max(1) as f32 / height.max(1) as f32).clamp(0.25, 4.)
}

/// Interactive, recorded, and benchmark frames share the scene's active camera
/// (falling back to the manifest tour track when no `SceneControls` follow camera is active).
pub fn scene_view(
    scene: &ScenePackage<SceneClock>,
    engine: &EngineRuntime,
    progress: f32,
) -> (DVec3, DVec3) {
    engine
        .world
        .resource::<engine_runtime::SceneControls>()
        .map_or_else(|| scene.sample_camera(progress), |c| c.view)
}

/// Start with the same streaming coverage that the first rendered frame will request.
pub fn prime_view(
    world: &mut engine_world::World,
    lens: &CameraPath,
    (eye, target): (DVec3, DVec3),
    viewport: [u32; 2],
) -> anyhow::Result<engine_world::StreamingStats> {
    let view = engine_world::StreamView::new(
        target - eye,
        lens.fov_y_degrees.to_radians(),
        aspect(viewport),
    )
    .with_height(viewport[1]);
    world.stream_sync_view(engine_world::StreamSources::camera(eye), view, None)
}

/// Halton sub-pixel jitter in NDC space for native TAA / reconstruction phases.
pub fn jitter(frame: u32, width: u32, height: u32) -> [f32; 2] {
    use engine_render_core::reconstruction;
    reconstruction::jitter(
        u64::from(frame),
        [width, height],
        reconstruction::TAA_JITTER_PHASES,
    )
}

/// Construct a [`CameraSnapshot`] from a scene lens, view pose, viewport dimensions, and daylight state.
pub fn make_camera(
    lens: &CameraPath,
    (world_pos, target): (DVec3, DVec3),
    [width, height]: [u32; 2],
    viewport: [u32; 2],
    cel: &CelestialFrame,
    jitter_ndc: [f32; 2],
) -> CameraSnapshot {
    CameraSnapshot {
        world_pos,
        target,
        fov_y_rad: lens.fov_y_degrees.to_radians(),
        near: lens.near,
        aspect: aspect(viewport),
        width,
        height,
        hour_of_day: cel.hour,
        sun_toward_sky: cel.true_sun_dir,
        moon_toward_sky: cel.true_moon_dir,
        wind_strength: cel.wind_strength,
        exposure_ev: cel.exposure_ev,
        jitter_ndc,
    }
}
