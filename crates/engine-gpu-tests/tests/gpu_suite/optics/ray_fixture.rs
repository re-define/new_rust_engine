//! Global TLAS flags and pose counts require a scene containing only the test surfaces.
use super::*;
use engine_runtime::{EngineConfig, ResourceValidation};

pub(super) fn isolated(
    options: RenderOptions,
) -> Result<(EngineRuntime, CameraSnapshot, ResourceValidation)> {
    let [width, height] = SIZE;
    let validation = ResourceValidation::capture();
    let mut engine = EngineRuntime::new(
        EngineConfig {
            validation: validation.clone(),
            width,
            height,
            render: RenderOptions {
                particles: ParticleMode::Off,
                pcg: engine_render_core::PcgMode::Off,
                ..options
            },
            ..Default::default()
        },
        None,
    )?;
    engine.synchronous_streaming = true;
    engine.render_config.enable_taa = false;
    let center = DVec3::new(0., 340., 0.);
    let sun = Vec3::new(0.3, -0.8, 0.5).normalize();
    let cam = CameraSnapshot {
        world_pos: center,
        target: center + DVec3::Z,
        fov_y_rad: 1.,
        near: 0.1,
        aspect: width as f32 / height as f32,
        width,
        height,
        hour_of_day: 20.65,
        sun_toward_sky: sun,
        moon_toward_sky: -sun,
        wind_strength: 0.,
        exposure_ev: 0.,
        jitter_ndc: [0.; 2],
    };
    Ok((engine, cam, validation))
}
