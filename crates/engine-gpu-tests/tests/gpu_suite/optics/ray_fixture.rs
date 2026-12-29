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
    let cam = standalone_camera(
        SIZE,
        center,
        center + DVec3::Z,
        20.65,
        Vec3::new(0.3, -0.8, 0.5),
    );
    Ok((engine, cam, validation))
}
