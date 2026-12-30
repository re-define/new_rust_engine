//! Audit declarations, including disabled and target-specific dependencies.
//! Build scripts and integration tests have separate dependency scopes.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[path = "module_boundaries/features.rs"]
mod features;
#[path = "module_boundaries/layers.rs"]
mod layers;
#[path = "module_boundaries/metadata.rs"]
mod metadata;
#[path = "module_boundaries/policy.rs"]
mod policy;
#[path = "module_boundaries/regressions.rs"]
mod regressions;

type Packages = BTreeMap<String, Package>;

#[derive(Deserialize, Clone)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
    features: BTreeMap<String, Vec<String>>,
}

impl Package {
    fn src(&self) -> PathBuf {
        self.manifest_path
            .parent()
            .expect("package directory")
            .join("src")
    }
}

#[derive(Deserialize, Clone)]
struct Dependency {
    // Cargo reports the package name even when a dependency key is renamed.
    name: String,
    rename: Option<String>,
    kind: Option<String>,
    target: Option<String>,
    features: Vec<String>,
    optional: bool,
    uses_default_features: bool,
}

impl Dependency {
    fn key(&self) -> &str {
        self.rename.as_deref().unwrap_or(&self.name)
    }

    fn label(&self) -> String {
        let mut label = self.name.clone();
        if let Some(rename) = &self.rename {
            label.push_str(&format!(" as {rename}"));
        }
        if let Some(target) = &self.target {
            label.push_str(&format!(" [{target}]"));
        }
        if self.optional {
            label.push_str(" (optional)");
        }
        label
    }
}

static WORKSPACE: LazyLock<Packages> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Metadata {
        packages: Vec<Package>,
    }

    let graph: Metadata = metadata::read();
    let mut packages = Packages::new();
    for package in graph.packages {
        let name = package.name.clone();
        assert!(
            packages.insert(name.clone(), package).is_none(),
            "ambiguous workspace package {name}"
        );
    }
    packages
});

#[test]
fn feature_packages_do_not_import_their_consumers_or_peers() {
    assert_valid(&WORKSPACE);
}

fn assert_valid(packages: &Packages) {
    let violations = policy::violations(packages);
    assert!(
        violations.is_empty(),
        "workspace boundary violations:\n{}",
        violations.join("\n")
    );
}

// This lexical guard complements the Cargo graph. Ignore standalone documentation
// lines and normalize spacing so multi-line field access and imports are covered.
fn compact_source(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(str::split_whitespace)
        .collect()
}

fn check_source(path: &Path, forbidden: &[&str]) {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let source = compact_source(&text);
    for token in forbidden {
        assert!(
            !source.contains(token),
            "forbidden source reference `{token}` in {}",
            path.display()
        );
    }
}

fn scan_sources(dir: &Path, forbidden: &[&str]) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("read source entry").path();
        if path.is_dir() {
            scan_sources(&path, forbidden);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            check_source(&path, forbidden);
        }
    }
}

const BACKEND: &[&str] = &["engine_rhi_vulkan", "ash::vk", "VulkanDevice"];

#[test]
fn rdg_core_has_zero_vulkan_imports() {
    for name in ["engine-rhi", "engine-rdg", "engine-render-api"] {
        scan_sources(&WORKSPACE[name].src(), BACKEND);
    }
}

#[test]
fn render_features_and_reconstruction_have_zero_vulkan_leaks() {
    let mut forbidden = BACKEND.to_vec();
    forbidden.extend([
        ".gpu_scene.device",
        ".gpu_scene.shared.device",
        ".shared.device",
        "GpuBuffer",
        "GpuImage",
        "cmd_pools",
        "WorkerCommandPools",
        "PipelinePool",
        "SecondaryRecorder",
    ]);
    for (name, package) in WORKSPACE.iter() {
        if name.starts_with("render-") && name != "render-ngx" {
            scan_sources(&package.src(), &forbidden);
        }
    }
    let core = WORKSPACE["engine-render-core"].src();
    for file in [
        "reconstruction.rs",
        "resources.rs",
        "signals.rs",
        "blackboard.rs",
    ] {
        check_source(&core.join(file), BACKEND);
    }
    check_source(&core.join("lib.rs"), &["pubuseengine_rhi_vulkan"]);
    scan_sources(
        &core,
        &[
            "downcast_mut::<engine_rhi_vulkan::ResourceFrame>",
            "downcast_mut::<ResourceFrame>",
        ],
    );
}

#[test]
fn games_are_composed_only_in_application_packages() {
    let mut patterns = Vec::new();
    for name in WORKSPACE.keys() {
        if let Some(game) = name.strip_prefix("game-") {
            patterns.push(format!("{}::", name.replace('-', "_")));
            patterns.push(format!("games/{game}/"));
            patterns.push(format!(r"games\{game}\"));
        }
    }
    let forbidden: Vec<_> = patterns.iter().map(String::as_str).collect();
    for (name, package) in WORKSPACE.iter() {
        if !name.starts_with("game-") && !name.starts_with("player-") {
            scan_sources(&package.src(), &forbidden);
        }
    }
}
