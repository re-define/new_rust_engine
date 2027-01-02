//! Shared by dependency checks and the generated manual catalog.
//! New engine packages need a layer decision. New renderers and scenes
//! inherit their role regardless of their manifest directory.
pub(crate) fn layer(name: &str) -> Option<u8> {
    match name {
        "engine-core"
        | "engine-gpu-abi"
        | "engine-jobs"
        | "engine-telemetry"
        | "engine-input"
        | "engine-audio"
        | "engine-hud"
        | "engine-shader-build" => Some(0),
        "engine-assets" | "engine-procgen" | "engine-world" | "engine-physics" | "engine-mover"
        | "engine-parkour" | "engine-uaf" | "engine-vfx" => Some(1),
        "engine-rhi" | "engine-rhi-vulkan" | "engine-rdg" | "engine-render-api"
        | "engine-render-core" => Some(2),
        _ if name.starts_with("render-") => Some(3),
        "engine-sim" | "engine-baker" | "engine-harness" | "engine-runtime" | "engine-ui"
        | "engine-gpu-tests" | "engine-player" => Some(4),
        "citadel-studio" => Some(5),
        _ if name.starts_with("scene-")
            || name.starts_with("game-")
            || name.starts_with("player-") =>
        {
            Some(5)
        }
        _ => None,
    }
}
