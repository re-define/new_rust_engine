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
    features: std::collections::HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
    features: Vec<String>,
    optional: bool,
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
    let direct: std::collections::HashMap<_, _> = graph
        .packages
        .iter()
        .map(|p| {
            let dependencies = p
                .dependencies
                .iter()
                .filter(|d| d.kind.is_none())
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>();
            (p.name.as_str(), dependencies)
        })
        .collect();
    for package in &graph.packages {
        let name = package.name.as_str();
        if name != "citadel-studio" {
            for path in package.features.values().flatten() {
                assert!(
                    !matches!(
                        path.as_str(),
                        "engine-input/native" | "engine-input?/native"
                    ),
                    "only the Studio host can activate native input: {name}"
                );
            }
        }
        for dep in &package.dependencies {
            if dep.kind.is_none()
                && dep.name == "engine-input"
                && dep.features.iter().any(|f| f == "native")
            {
                assert!(
                    name == "citadel-studio" && dep.optional,
                    "native input must be an optional Studio dependency: {name}"
                );
            }
            if name == "engine-sim" && dep.name == "engine-telemetry" {
                assert!(
                    !dep.features.iter().any(|f| f == "bridge"),
                    "simulation uses the asset catalog without the Studio bridge"
                );
            }
            assert_ne!(dep.name, "engine-gpu-tests", "tests must be a leaf: {name}");
            if name == "engine-gpu-tests" {
                assert_eq!(
                    dep.kind.as_deref(),
                    Some("dev"),
                    "GPU suite accepts dev-dependencies only"
                );
                assert!(
                    !matches!(dep.name.as_str(), "engine-ui" | "gpui"),
                    "GPU suite must stay headless"
                );
            }
        }
        for &to in &direct[name] {
            assert_direct_dependency(name, to);
        }
        let mut visited = std::collections::HashSet::new();
        let mut stack = vec![name];
        while let Some(parent) = stack.pop() {
            if let Some(children) = direct.get(parent) {
                for &to in children {
                    if visited.insert(to) {
                        assert_transitive_dependency(name, parent, to);
                        stack.push(to);
                    }
                }
            }
        }
    }
}

// The workspace graph includes optional production dependencies and external
// leaf names. Build and test tooling cannot leak into these runtime checks.
fn assert_transitive_dependency(root: &str, parent: &str, to: &str) {
    let feature = to.starts_with("render-");
    let backend = matches!(to, "engine-rhi-vulkan" | "ash");
    let ui = matches!(to, "engine-ui" | "gpui");
    let cpu_scene = root == "engine-sim" || root.starts_with("scene-");
    let forbidden = if cpu_scene {
        feature || backend || ui || matches!(to, "engine-runtime" | "engine-render-core")
    } else if root.starts_with("render-") {
        feature || to == "engine-world"
    } else {
        match root {
            "engine-render-core" => feature || matches!(to, "engine-world" | "engine-vfx"),
            "engine-render-api" => {
                feature || backend || matches!(to, "engine-world" | "engine-render-core")
            }
            "engine-rdg" => backend || feature || ui || to == "engine-render-core",
            "engine-baker" => {
                backend
                    || feature
                    || ui
                    || matches!(
                        to,
                        "mp4" | "openh264" | "engine-runtime" | "engine-render-core"
                    )
            }
            "engine-input" | "engine-hud" => {
                backend || ui || feature || (to.starts_with("engine-") && to != "engine-gpu-abi")
            }
            "engine-telemetry" | "engine-harness" => ui,
            _ => false,
        }
    };
    assert!(
        !forbidden,
        "forbidden production dependency {root} via {parent} -> {to}"
    );
}

fn assert_direct_dependency(name: &str, to: &str) {
    let feature = name.starts_with("render-");
    let engine = name.starts_with("engine-");
    let internal = to.starts_with("engine-")
        || to.starts_with("render-")
        || to.starts_with("scene-")
        || to == "citadel-studio";
    if name.starts_with("scene-") && internal {
        assert!(
            matches!(to, "engine-sim" | "engine-render-api"),
            "use the CPU authoring or render API: {name} -> {to}"
        );
    }
    if engine || feature {
        assert!(
            !(to.starts_with("scene-") || to == "citadel-studio"),
            "reversed ownership: {name} -> {to}"
        );
    }
    if feature && name != "render-ngx" {
        assert!(
            !matches!(to, "engine-rhi-vulkan" | "ash"),
            "use RHI abstractions: {name} -> {to}"
        );
    }
    let forbidden = match name {
        "engine-input" if internal => true,
        "engine-hud" if internal => to != "engine-gpu-abi",
        "engine-ui" if internal => to != "engine-telemetry",
        "engine-telemetry" if internal => !matches!(to, "engine-core" | "engine-jobs"),
        "engine-uaf" => matches!(to, "engine-mover" | "engine-physics"),
        "engine-harness" => matches!(to, "engine-uaf" | "engine-assets" | "engine-render-core"),
        "engine-world" => matches!(
            to,
            "engine-physics" | "engine-uaf" | "engine-mover" | "engine-render-core"
        ),
        _ => false,
    };
    assert!(
        !forbidden,
        "forbidden direct production dependency {name} -> {to}"
    );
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
        let txt =
            std::fs::read_to_string(crates_dir.join(rel)).expect("read backend-agnostic file");
        assert!(
            !txt.contains("engine_rhi_vulkan") && !txt.contains("VulkanDevice"),
            "{rel} must stay backend-agnostic (zero Vulkan imports)"
        );
    }
    scan_dir(
        &crates_dir.join("engine-render-api/src"),
        &["engine_rhi_vulkan", "ash::vk", "VulkanDevice"],
    );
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
