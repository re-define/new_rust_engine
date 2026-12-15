use engine_render_core::CameraSnapshot;
use engine_runtime::camera::CameraPath;
use engine_runtime::scene::CelestialFrame;
use glam::DVec3;

fn aspect([width, height]: [u32; 2]) -> f32 {
    (width.max(1) as f32 / height.max(1) as f32).clamp(0.25, 4.)
}

/// Start with the same coverage the first frame will request.
pub(super) fn prime_view(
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

fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    while index > 0 {
        f /= base as f32;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

pub(super) fn jitter(frame: u32, width: u32, height: u32) -> [f32; 2] {
    let sample = frame % 8 + 1;
    [
        (halton(sample, 2) - 0.5) * 2.0 / width as f32,
        (halton(sample, 3) - 0.5) * 2.0 / height as f32,
    ]
}

pub(super) fn make_camera(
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
