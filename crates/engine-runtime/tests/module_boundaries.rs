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
    let deps_by_pkg: std::collections::HashMap<&str, Vec<&str>> = graph
        .packages
        .iter()
        .map(|p| {
            (
                p.name.as_str(),
                p.dependencies
                    .iter()
                    .filter(|d| d.kind.is_none())
                    .map(|d| d.name.as_str())
                    .collect(),
            )
        })
        .collect();
    let transitive_deps = |root: &str| -> std::collections::HashSet<&str> {
        let mut visited = std::collections::HashSet::new();
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            if let Some(children) = deps_by_pkg.get(cur) {
                for &child in children {
                    if visited.insert(child) {
                        stack.push(child);
                    }
                }
            }
        }
        visited
    };

    // Transitive zero-GPU / zero-renderer isolation guarantees for pure-CPU crates and scene packages.
    for package in &graph.packages {
        let name = package.name.as_str();
        if name == "engine-sim" || name.starts_with("scene-") {
            let closure = transitive_deps(name);
            for forbidden in [
                "engine-runtime",
                "engine-render-core",
                "engine-rhi-vulkan",
                "ash",
                "render-geometry",
                "render-material",
                "render-shadow",
                "render-lighting",
                "render-denoise",
                "render-effects",
                "render-post",
                "render-ngx",
            ] {
                assert!(
                    !closure.contains(forbidden),
                    "pure-CPU crate / scene package `{name}` transitively depends on `{forbidden}`!"
                );
            }
        }
        if name == "engine-render-core" {
            let closure = transitive_deps(name);
            for forbidden in ["engine-world", "engine-vfx"] {
                assert!(
                    !closure.contains(forbidden),
                    "`engine-render-core` transitively depends on `{forbidden}`!"
                );
            }
        }
        if name.starts_with("render-") {
            let closure = transitive_deps(name);
            assert!(
                !closure.contains("engine-world"),
                "render feature crate `{name}` transitively depends on `engine-world`!"
            );
        }
        if name == "engine-render-api" {
            let closure = transitive_deps(name);
            for forbidden in [
                "engine-rhi-vulkan",
                "ash",
                "engine-world",
                "engine-render-core",
                "render-geometry",
                "render-material",
                "render-shadow",
                "render-lighting",
                "render-denoise",
                "render-effects",
                "render-post",
                "render-ngx",
            ] {
                assert!(
                    !closure.contains(forbidden),
                    "`engine-render-api` transitively depends on `{forbidden}`!"
                );
            }
        }
    }

    for package in &graph.packages {
        let name = package.name.as_str();
        if name == "engine-gpu-tests" {
            assert!(
                package.dependencies.iter().all(|d| d.kind.is_some()),
                "engine-gpu-tests must have zero production dependencies (dev-dependencies only)"
            );
            for dep in &package.dependencies {
                assert!(
                    !matches!(dep.name.as_str(), "engine-ui" | "gpui"),
                    "engine-gpu-tests must stay headless with zero UI/gpui dependency: -> {}",
                    dep.name
                );
            }
            continue;
        }
        for dep in package.dependencies.iter().filter(|d| d.kind.is_none()) {
            assert_ne!(
                dep.name.as_str(),
                "engine-gpu-tests",
                "production crate `{name}` must never depend on test suite `engine-gpu-tests`"
            );
        }
        let render = name.starts_with("render-");
        let engine = name.starts_with("engine-");
        let scene = name.starts_with("scene-");
        if !render && !engine && !scene {
            continue;
        }
        for dep in package.dependencies.iter().filter(|d| d.kind.is_none()) {
            let to = dep.name.as_str();
            if scene {
                assert!(
                    !matches!(
                        to,
                        "engine-runtime"
                            | "engine-render-core"
                            | "engine-rhi-vulkan"
                            | "ash"
                            | "engine-rdg"
                    ) && !to.starts_with("render-"),
                    "scenes must depend on engine-sim + engine-render-api (not renderer/runtime internals): {name} -> {to}"
                );
                continue;
            }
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
            if name == "engine-render-core" {
                assert!(
                    !matches!(to, "engine-world" | "engine-vfx"),
                    "engine-render-core must remain decoupled from engine-world and engine-vfx (consume RenderSnapshot + SnapshotExtensions): {name} -> {to}"
                );
            }
            if render && name != "render-ngx" {
                assert!(
                    !matches!(to, "engine-rhi-vulkan" | "ash"),
                    "use render-core / engine-rhi abstractions: {name} -> {to}"
                );
            }
            match name {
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
                "engine-render-api" => assert!(
                    !matches!(
                        to,
                        "engine-rhi-vulkan" | "ash" | "engine-world" | "engine-render-core"
                    ) && !to.starts_with("render-"),
                    "engine-render-api must remain zero-Vulkan and world-agnostic: {name} -> {to}"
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
                    !matches!(
                        to,
                        "engine-ui" | "gpui" | "engine-uaf" | "engine-assets" | "engine-render-core"
                    ),
                    "engine-harness must remain headless and use engine-runtime / engine-render-api facades: {name} -> {to}"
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

#[test]
fn render_features_and_reconstruction_have_zero_vulkan_leaks() {
    let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let forbidden = [
        "engine_rhi_vulkan",
        "ash::vk",
        ".gpu_scene.device",
        ".gpu_scene.shared.device",
        ".shared.device",
        "GpuBuffer",
        "GpuImage",
        "cmd_pools",
        "WorkerCommandPools",
        "PipelinePool",
        "SecondaryRecorder",
    ];
    fn scan_dir(dir: &std::path::Path, forbidden: &[&str]) {
        for entry in std::fs::read_dir(dir).expect("read render feature directory") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan_dir(&path, forbidden);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs")
                && path.file_name().and_then(|s| s.to_str()) != Some("tests.rs")
            {
                let text = std::fs::read_to_string(&path).expect("read render feature source");
                for token in forbidden {
                    assert!(
                        !text.contains(token),
                        "render feature crate leaked Vulkan token `{token}` in {}",
                        path.display()
                    );
                }
            }
        }
    }
    for entry in std::fs::read_dir(&crates_dir).expect("read crates directory") {
        let path = entry.unwrap().path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with("render-") && name != "render-ngx" {
            scan_dir(&path.join("src"), &forbidden);
        }
    }
    for rel in [
        "engine-render-core/src/reconstruction.rs",
        "engine-render-core/src/resources.rs",
        "engine-render-core/src/signals.rs",
        "engine-render-core/src/blackboard.rs",
    ] {
        let txt = std::fs::read_to_string(crates_dir.join(rel)).expect("read backend-agnostic file");
        assert!(
            !txt.contains("engine_rhi_vulkan") && !txt.contains("VulkanDevice"),
            "{rel} must stay backend-agnostic (zero Vulkan imports)"
        );
    }
    scan_dir(&crates_dir.join("engine-render-api/src"), &["engine_rhi_vulkan", "ash::vk", "VulkanDevice"]);
    let rc_lib = std::fs::read_to_string(crates_dir.join("engine-render-core/src/lib.rs"))
        .expect("read engine-render-core/src/lib.rs");
    assert!(
        !rc_lib.contains("pub use engine_rhi_vulkan"),
        "engine-render-core public API must not re-export engine_rhi_vulkan types"
    );
    // Verify zero `downcast_mut::<.*ResourceFrame>` calls remain in engine-render-core.
    fn scan_no_downcast(dir: &std::path::Path) {
        for entry in std::fs::read_dir(dir).expect("read render-core directory") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan_no_downcast(&path);
            } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                let text = std::fs::read_to_string(&path).expect("read render-core source");
                assert!(
                    !text.contains("downcast_mut::<engine_rhi_vulkan::ResourceFrame>")
                        && !text.contains("downcast_mut::<ResourceFrame>"),
                    "use ResourceAuditFrame directly instead of downcasting to ResourceFrame: {}",
                    path.display()
                );
            }
        }
    }
    scan_no_downcast(&crates_dir.join("engine-render-core/src"));
}
