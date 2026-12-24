//! Test the workspace's production boundaries, allowing integration tests to
//! assemble real implementations as dev-dependencies.
use serde::Deserialize;
use std::process::Command;

#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
}

#[test]
fn feature_packages_do_not_import_their_consumers_or_peers() {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "metadata",
            "--no-deps",
            "--format-version=1",
            "--offline",
            "--locked",
        ])
        .output()
        .expect("read workspace dependency graph");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let graph: Workspace = serde_json::from_slice(&output.stdout).unwrap();
    for package in graph.packages {
        let name = package.name.as_str();
        let render = name.starts_with("render-");
        let engine = name.starts_with("engine-");
        if !render && !engine {
            continue;
        }
        for dep in package.dependencies.iter().filter(|d| d.kind.is_none()) {
            let to = dep.name.as_str();
            assert!(
                !to.starts_with("scene-"),
                "scene ownership reversed: {name} -> {to}"
            );
            if render || name == "engine-render-core" {
                assert!(
                    !to.starts_with("render-"),
                    "assemble features in runtime: {name} -> {to}"
                );
            }
            match name {
                "render-geometry" | "render-shadow" | "render-lighting" | "render-denoise"
                | "render-effects" | "render-material" | "render-post" => {
                    assert!(
                        !matches!(to, "engine-rhi-vulkan" | "ash"),
                        "use render-core commands: {name} -> {to}"
                    );
                }
                "engine-ui" | "engine-telemetry"
                    if to.starts_with("engine-") || to.starts_with("render-") =>
                {
                    let allowed = if name == "engine-ui" {
                        to == "engine-telemetry"
                    } else {
                        matches!(to, "engine-core" | "engine-jobs")
                    };
                    assert!(allowed, "keep UI reports independent: {name} -> {to}");
                }
                "engine-uaf" => assert!(
                    !matches!(to, "engine-mover" | "engine-physics"),
                    "use motion contracts: {name} -> {to}"
                ),
                "engine-rdg" => assert!(
                    !matches!(
                        to,
                        "engine-rhi-vulkan" | "ash" | "engine-render-core" | "engine-ui"
                    ),
                    "engine-rdg must remain pure RHI with zero Vulkan or renderer imports: {name} -> {to}"
                ),
                "engine-baker" => assert!(
                    !matches!(
                        to,
                        "engine-ui"
                            | "gpui"
                            | "mp4"
                            | "openh264"
                            | "engine-runtime"
                            | "engine-render-core"
                            | "engine-rhi-vulkan"
                            | "ash"
                    ),
                    "engine-baker must remain pure-CPU headless with zero GPU/UI/video deps: {name} -> {to}"
                ),
                "engine-harness" => assert!(
                    !matches!(to, "engine-ui" | "gpui"),
                    "engine-harness must remain headless with zero UI deps: {name} -> {to}"
                ),
                "engine-world" => assert!(
                    !matches!(
                        to,
                        "engine-physics" | "engine-uaf" | "engine-mover" | "engine-render-core"
                    ),
                    "world storage should not pull in executors: {name} -> {to}"
                ),
                _ => {}
            }
        }
    }
}

#[test]
fn rdg_core_has_zero_vulkan_imports() {
    fn check_dir(dir: &std::path::Path) {
        for entry in std::fs::read_dir(dir).expect("read rdg directory") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                check_dir(&path);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                let text = std::fs::read_to_string(&path).expect("read rdg source");
                assert!(
                    !text.contains("engine_rhi_vulkan") && !text.contains("ash::vk"),
                    "RDG compiler must remain backend-agnostic (zero Vulkan imports): {}",
                    path.display()
                );
            }
        }
    }
    let rdg_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine-rdg/src");
    check_dir(&rdg_src);
}
