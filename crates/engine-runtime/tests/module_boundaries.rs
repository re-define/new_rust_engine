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
                "render-lighting" | "render-denoise" | "render-effects" | "render-material"
                | "render-post" => {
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
