use super::{Dependency, Package, Packages, features, layers::layer};
use std::collections::{BTreeSet, VecDeque};

const STUDIO: &str = "citadel-studio";
const GPU_TESTS: &str = "engine-gpu-tests";

fn ui(name: &str) -> bool {
    matches!(name, "engine-ui" | "gpui") || name.starts_with("gpui_") || name.starts_with("gpui-")
}

fn backend(name: &str) -> bool {
    matches!(
        name,
        "engine-rhi-vulkan" | "ash" | "ash-window" | "gpu-allocator"
    )
}

fn direct(from: &str, dep: &Dependency, internal: bool) -> Option<&'static str> {
    let to = dep.name.as_str();
    if let (Some(source), Some(target)) = (layer(from), layer(to))
        && target > source
    {
        return Some("production dependency points to a higher layer");
    }
    if ui(to) && !matches!(from, STUDIO | "engine-ui") {
        return Some("only Studio and its workbench may import UI packages");
    }
    if matches!(to, "kira" | "cpal" | "symphonia") && (from != "engine-audio" || !dep.optional) {
        return Some("native audio backends belong to optional engine-audio dependencies");
    }
    if to == "engine-shader-build" {
        return Some("shader compilation belongs in build-dependencies");
    }
    if from.starts_with("scene-") && internal && !matches!(to, "engine-sim" | "engine-render-api") {
        return Some("scenes use engine_sim::authoring and the render API");
    }
    if from.starts_with("game-")
        && (matches!(to, "windows-sys" | "raw-window-handle" | "winit")
            || (internal && layer(to) == Some(5) && !to.starts_with("scene-")))
    {
        return Some("game logic registers CPU scenes and cannot import hosts or other games");
    }
    if from.starts_with("player-")
        && (internal && to != "engine-player" && !to.starts_with("game-"))
    {
        return Some("a game binary links only the project and the player");
    }
    if backend(to)
        && !matches!(
            from,
            "engine-rhi-vulkan" | "engine-render-core" | "engine-runtime" | "render-ngx"
        )
    {
        return Some("use the abstract RHI instead of a GPU backend");
    }
    let forbidden = match from {
        "engine-gpu-abi" => true,
        "engine-input" | "engine-audio" => internal,
        "engine-hud" => internal && to != "engine-gpu-abi",
        "engine-ui" => internal && to != "engine-telemetry",
        "engine-telemetry" => internal && !matches!(to, "engine-core" | "engine-jobs"),
        "engine-rhi" => internal || matches!(to, "raw-window-handle" | "windows-sys" | "winit"),
        "engine-rdg" => internal && !matches!(to, "engine-core" | "engine-rhi"),
        "engine-uaf" => matches!(to, "engine-mover" | "engine-physics"),
        "engine-harness" => {
            to.starts_with("render-")
                || matches!(to, "engine-uaf" | "engine-assets" | "engine-render-core")
        }
        "render-ngx" => backend(to) && !dep.optional,
        _ => false,
    };
    forbidden.then_some("forbidden direct production dependency")
}

fn transitive(root: &str, to: &str) -> bool {
    let renderer = to.starts_with("render-");
    let gpu = renderer || backend(to) || matches!(to, "engine-runtime" | "engine-render-core");
    match root {
        "engine-sim" => gpu || ui(to),
        _ if root.starts_with("scene-") || root.starts_with("game-") => {
            gpu || ui(to) || to == "engine-player"
        }
        _ if root == "engine-player" || root.starts_with("player-") => {
            ui(to)
                || matches!(
                    to,
                    "citadel-studio" | "engine-harness" | "mp4" | "openh264" | "openh264-sys"
                )
        }
        "engine-baker" => gpu || ui(to) || matches!(to, "mp4" | "openh264" | "openh264-sys"),
        "engine-world" => gpu || matches!(to, "engine-physics" | "engine-uaf" | "engine-mover"),
        "engine-render-api" | "engine-rdg" | "engine-rhi" => gpu || ui(to) || to == "engine-world",
        "engine-render-core" => renderer || matches!(to, "engine-world" | "engine-vfx"),
        _ if root.starts_with("render-") => renderer || to == "engine-world",
        "engine-hud" | "engine-input" | "engine-audio" | "engine-telemetry" => gpu || ui(to),
        "engine-harness" | GPU_TESTS => ui(to),
        _ => false,
    }
}

// Follow every production declaration, even if optional or platform-specific.
// Only the GPU suite starts at dev-dependencies. Its dependencies' own tests
// and build scripts are separate compilations and must not become graph edges.
fn check_closure(packages: &Packages, root: &Package, errors: &mut Vec<String>) {
    let mut visited = BTreeSet::new();
    let mut pending = VecDeque::from([(root, root.name.clone(), features::all(root))]);
    while let Some((parent, path, active)) = pending.pop_front() {
        // Only the root starts with every forwarding declaration. Different
        // paths to a shared package can activate different downstream features.
        if !visited.insert((&parent.name, active.clone())) {
            continue;
        }
        let kind = (parent.name == GPU_TESTS).then_some("dev");
        for dep in &parent.dependencies {
            if dep.kind.as_deref() != kind {
                continue;
            }
            let to = dep.name.as_str();
            let next = format!("{path} -> {}", dep.label());
            if transitive(&root.name, to) {
                errors.push(format!("forbidden dependency path: {next}"));
                continue;
            }
            if let Some(target) = packages.get(to) {
                let requests = features::requested(&active, dep, target);
                if (root.name == "engine-sim"
                    || root.name.starts_with("scene-")
                    || root.name.starts_with("game-"))
                    && to == "engine-telemetry"
                    && requests.contains("bridge")
                {
                    errors.push(format!(
                        "simulation must not request engine-telemetry/bridge: {next}"
                    ));
                }
                if parent.name == root.name
                    && matches!(to, "engine-input" | "engine-audio")
                    && requests.contains("native")
                    && !(root.name == "engine-player"
                        && dep.target.as_deref() == Some("cfg(windows)"))
                    && (root.name != STUDIO || !features::gated_by(root, dep, "ui"))
                {
                    errors.push(format!(
                        "{to}/native requires Studio/ui or Windows engine-player: {next}"
                    ));
                }
                pending.push_back((target, next, requests));
            }
        }
    }
}

pub(super) fn violations(packages: &Packages) -> Vec<String> {
    let mut errors = Vec::new();
    for (name, package) in packages {
        if layer(name).is_none() {
            errors.push(format!(
                "unclassified workspace member {name} at {}: assign its layer in layers.rs",
                package.manifest_path.display()
            ));
        }
        for dep in &package.dependencies {
            let edge = format!("{name} -> {}", dep.label());
            if dep.name == GPU_TESTS {
                errors.push(format!("no package may depend on the GPU suite: {edge}"));
            }
            if name == GPU_TESTS && dep.kind.as_deref() != Some("dev") {
                errors.push(format!("GPU suite accepts dev-dependencies only: {edge}"));
            }
            if dep.kind.is_some() {
                continue;
            }
            let internal = packages.contains_key(&dep.name);
            if !internal && (dep.name.starts_with("engine-") || layer(&dep.name).is_some()) {
                errors.push(format!(
                    "missing workspace package for engine dependency: {edge}"
                ));
            }
            if let Some(reason) = direct(name, dep, internal) {
                errors.push(format!("{reason}: {edge}"));
            }
            if name == "engine-audio"
                && matches!(dep.name.as_str(), "kira" | "cpal" | "symphonia")
                && !features::gated_by(package, dep, "native")
            {
                errors.push(format!("audio device must be gated by native: {edge}"));
            }
            if name == STUDIO && ui(&dep.name) && !features::gated_by(package, dep, "ui") {
                errors.push(format!(
                    "Studio must gate its optional dependency behind ui: {edge}"
                ));
            }
        }
        check_closure(packages, package, &mut errors);
    }
    errors
}
