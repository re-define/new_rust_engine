//! Mutate real Cargo declarations in memory. No fixture manifest, lockfile
//! edits, network access or nested builds are needed to exercise failures.
use super::{
    Dependency, Package, Packages, WORKSPACE, assert_valid, compact_source, policy::violations,
};

fn add_package(graph: &mut Packages, name: &str) {
    let package = Package {
        name: name.into(),
        manifest_path: format!("{name}/Cargo.toml").into(),
        dependencies: Vec::new(),
        features: Default::default(),
    };
    assert!(graph.insert(name.into(), package).is_none());
}

fn add_edge<'a>(graph: &'a mut Packages, from: &str, to: &str) -> &'a mut Dependency {
    let deps = &mut graph.get_mut(from).unwrap().dependencies;
    deps.push(Dependency {
        name: to.into(),
        rename: None,
        kind: None,
        target: None,
        features: Vec::new(),
        optional: false,
        uses_default_features: true,
    });
    deps.last_mut().unwrap()
}

fn expect_error(errors: &[String], expected: &str) {
    assert!(
        errors.iter().any(|error| error.contains(expected)),
        "expected `{expected}` in {errors:#?}"
    );
}

#[test]
fn native_input_rejects_renamed_weak_forwards_and_local_aliases() {
    let mut graph = WORKSPACE.clone();
    let input = graph.get_mut("engine-input").unwrap();
    input
        .features
        .insert("devices".into(), vec!["native".into()]);
    let dep = add_edge(&mut graph, "engine-runtime", "engine-input");
    dep.rename = Some("pad".into());
    dep.optional = true;
    dep.target = Some("cfg(windows)".into());
    graph
        .get_mut("engine-runtime")
        .unwrap()
        .features
        .insert("interactive".into(), vec!["pad?/devices".into()]);
    expect_error(
        &violations(&graph),
        "engine-input/native requires Studio/ui or Windows engine-player: engine-runtime -> engine-input as pad [cfg(windows)] (optional)",
    );
}

#[test]
fn native_audio_rejects_simulation_features_and_direct_decoder_imports() {
    let mut graph = WORKSPACE.clone();
    let sim = graph.get_mut("engine-sim").unwrap();
    sim.features
        .insert("sound".into(), vec!["engine-audio/native".into()]);
    add_edge(&mut graph, "engine-world", "kira");
    graph
        .get_mut("engine-audio")
        .unwrap()
        .features
        .insert("bypass".into(), vec!["dep:kira".into()]);
    let errors = violations(&graph);
    expect_error(
        &errors,
        "audio device must be gated by native: engine-audio -> kira",
    );
    expect_error(
        &errors,
        "engine-audio/native requires Studio/ui or Windows engine-player: engine-sim -> engine-audio",
    );
    expect_error(
        &errors,
        "native audio backends belong to optional engine-audio dependencies",
    );
}

#[test]
fn simulation_checks_every_path_to_telemetry_and_respects_default_features_false() {
    let mut graph = WORKSPACE.clone();
    let telemetry = graph.get_mut("engine-telemetry").unwrap();
    telemetry
        .features
        .insert("default".into(), vec!["studio".into()]);
    telemetry
        .features
        .insert("studio".into(), vec!["bridge".into()]);
    for package in graph.values_mut() {
        for dep in &mut package.dependencies {
            if dep.name == "engine-telemetry" {
                dep.uses_default_features = false;
            }
        }
    }
    assert_valid(&graph);
    let assets = graph.get_mut("engine-assets").unwrap();
    let dep = assets
        .dependencies
        .iter_mut()
        .find(|d| d.name == "engine-telemetry")
        .unwrap();
    dep.uses_default_features = true;
    expect_error(
        &violations(&graph),
        "engine-telemetry/bridge: engine-sim -> engine-assets -> engine-telemetry",
    );
}

#[test]
fn bridge_forward_is_checked_only_on_paths_requesting_the_intermediate_feature() {
    let mut graph = WORKSPACE.clone();
    let assets = graph.get_mut("engine-assets").unwrap();
    assets
        .features
        .insert("inspect".into(), vec!["engine-telemetry/bridge".into()]);
    // A feature for a separate consumer does not imply a request by simulation.
    assert_valid(&graph);
    let api = graph.get_mut("engine-render-api").unwrap();
    let dep = api
        .dependencies
        .iter_mut()
        .find(|d| d.name == "engine-assets")
        .unwrap();
    dep.features.push("inspect".into());
    // Simulation also imports assets directly without the feature. A visited
    // set keyed by package name alone would miss this second activation.
    expect_error(
        &violations(&graph),
        "engine-telemetry/bridge: engine-sim -> engine-render-api -> engine-assets -> engine-telemetry",
    );
}

#[test]
fn unclassified_packages_and_reverse_dependencies_cannot_hide_behind_aliases() {
    let mut graph = WORKSPACE.clone();
    add_package(&mut graph, "helper");
    add_edge(&mut graph, "scene-afterlight", "helper").rename = Some("authoring".into());
    add_edge(&mut graph, "engine-jobs", "engine-procgen").optional = true;
    add_edge(&mut graph, "engine-assets", "engine-vfx");
    let errors = violations(&graph);
    expect_error(&errors, "unclassified workspace member helper");
    expect_error(&errors, "scene-afterlight -> helper as authoring");
    expect_error(
        &errors,
        "higher layer: engine-jobs -> engine-procgen (optional)",
    );
    expect_error(&errors, "engine-render-core -> engine-assets -> engine-vfx");
}

#[test]
fn gpu_suite_follows_dev_roots_and_only_their_production_dependencies() {
    let mut graph = WORKSPACE.clone();
    add_edge(&mut graph, "engine-uaf", "gpui_platform").kind = Some("dev".into());
    add_edge(&mut graph, "engine-assets", "engine-shader-build").kind = Some("build".into());
    assert_valid(&graph);
    add_edge(&mut graph, "engine-gpu-tests", "citadel-studio").kind = Some("dev".into());
    add_edge(&mut graph, "engine-gpu-tests", "gpui_platform").kind = Some("dev".into());
    add_edge(&mut graph, "engine-core", "engine-gpu-tests").kind = Some("build".into());
    let errors = violations(&graph);
    expect_error(&errors, "engine-gpu-tests -> citadel-studio -> engine-ui");
    expect_error(&errors, "engine-gpu-tests -> gpui_platform");
    expect_error(&errors, "engine-core -> engine-gpu-tests");
}

#[test]
fn studio_features_must_not_switch_on_the_workbench_without_ui() {
    let mut graph = WORKSPACE.clone();
    let studio = graph.get_mut("citadel-studio").unwrap();
    studio
        .features
        .insert("capture".into(), vec!["dep:engine-ui".into()]);
    expect_error(
        &violations(&graph),
        "behind ui: citadel-studio -> engine-ui",
    );
}

#[test]
fn multiline_device_access_is_detected_without_matching_doc_comments() {
    let text = "/// See VulkanDevice\nlet d = ctx.gpu_scene\n    .shared\n    .device;";
    let source = compact_source(text);
    assert!(source.contains(".gpu_scene.shared.device"));
    assert!(!source.contains("VulkanDevice"));
}

#[test]
fn games_keep_gameplay_on_cpu_and_the_executable_free_of_editor_and_video() {
    let mut graph = WORKSPACE.clone();
    // Projects can live entirely outside the engine workspace.
    let game = "game-fixture";
    let player = "player-fixture";
    add_package(&mut graph, game);
    add_package(&mut graph, player);
    add_edge(&mut graph, player, "engine-player");
    add_edge(&mut graph, player, game);
    add_edge(&mut graph, game, "engine-sim");
    add_edge(&mut graph, game, "engine-parkour");
    assert_valid(&graph);
    add_edge(&mut graph, game, "engine-runtime").rename = Some("rt".into());
    add_edge(&mut graph, game, "windows-sys");
    add_edge(&mut graph, player, "engine-world");
    add_edge(&mut graph, "engine-player", "engine-harness");
    add_edge(&mut graph, "engine-player", "engine-input")
        .features
        .push("native".into());
    let errors = violations(&graph);
    expect_error(
        &errors,
        &format!("forbidden dependency path: {game} -> engine-runtime as rt"),
    );
    expect_error(&errors, "game logic registers CPU scenes");
    expect_error(&errors, "a game binary links only the project");
    expect_error(
        &errors,
        "forbidden dependency path: engine-player -> engine-harness",
    );
    expect_error(
        &errors,
        "native requires Studio/ui or Windows engine-player: engine-player -> engine-input",
    );
}
