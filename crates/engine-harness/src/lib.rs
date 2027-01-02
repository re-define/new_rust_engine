//! Headless benchmark, capture, flicker-audit, GPU/memory/streaming CSV telemetry,
//! RDG HTML system-graph export, and native H.264 MP4 recording harness completely
//! decoupled from interactive Studio UI (`engine-ui` / `gpui`).

pub mod benchmark;
pub mod capture;
pub mod gpu_report;
pub mod graphs;
pub mod memory_report;
pub mod stream_report;
pub mod video;

use engine_render_api::CameraSnapshot;
use engine_runtime::{
    EngineRuntime, FrameInput,
    camera::{jitter, make_camera, scene_view},
    scene::{CelestialFrame, SceneClock, ScenePackage},
};
use std::path::Path;

/// Video includes the last tour sample. Benchmarks stop before the loop
/// wraps. Each runner supplies its progress and shares the camera setup.
fn tour_frame(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    input: FrameInput,
    size: [u32; 2],
    frame: u32,
    progress: f32,
) -> (CelestialFrame, CameraSnapshot) {
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
        engine.studio.day_cycle_enabled,
        input,
    );
    let view = scene_view(scene, engine, progress);
    let offset = jitter(frame, size[0], size[1]);
    let camera = make_camera(scene.camera(), view, size, size, &cel, offset);
    (cel, camera)
}

/// Create all missing parent directories of `path`.
pub fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub use engine_runtime::telemetry::mib;

/// Return the 0-based index of the P95 sample in a sorted slice of length `len`.
pub fn p95_index(len: usize) -> usize {
    (len * 95).div_ceil(100).saturating_sub(1)
}
