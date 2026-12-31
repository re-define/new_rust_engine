//! Exercise discovery and publication with a second, data-only project.
//! No sample package, renderer or native window is needed for these tests.
use super::*;
use crate::cli::Args;
use engine_sim::{
    SceneClock, SceneRegistry, create_new_project, game::Replay, register_project_builder,
};
use serde_json::json;

struct EmptyProject;
impl GameProject for EmptyProject {
    const LOGIC: &'static str = "sandbox";
    const ACTIONS: &'static [&'static str] = &["move", "trigger"];

    fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
        register_project_builder(registry)?;
        registry.register("animated", build_animated, |eye| eye)
    }
}

fn build_animated(
    builder: &mut engine_sim::SceneBuilder<'_>,
    assets: &Path,
    _: usize,
) -> Result<SceneClock> {
    use engine_sim::authoring::{MotionBank, SkeletonAsset, TraitStack};
    let bank = MotionBank::load_from_assets(assets, Path::new("hero"))?;
    let skeleton = builder.assets().insert_named(
        "hero",
        SkeletonAsset {
            name: "rig".into(),
            joint_names: bank.bone_names.clone(),
            parents: vec![None],
            inverse_bind_matrices: vec![Default::default()],
            bind_local_transforms: vec![Default::default()],
        },
    );
    builder.set_locomotion_for_skeleton(skeleton, bank.into(), TraitStack::default());
    Ok(SceneClock {
        hour: 12.,
        cycle_seconds: 0.,
        audit_shots: &[],
        video_cycle_multiplier: 1.,
        sky: |hour| engine_sim::CelestialFrame {
            hour,
            phase: "day",
            true_sun_dir: [0., 1., 0.].into(),
            true_moon_dir: [0., -1., 0.].into(),
            exposure_ev: 0.,
            wind_strength: 0.,
        },
    })
}

fn manifest() -> serde_json::Value {
    json!({
        "version":1, "id":"sandbox-1", "logic":"sandbox","title":"Test window",
        "entry":"zone/scene.json", "assets":[],
        "runtime":{"profile":"screen","width":960,"height":540,"look_scale":0.005},
        "export":{"package":"player-sandbox","executable":"Sandbox.exe","target":"windows-x86_64"},
        "actions":{"move":["w","stick_up"],"trigger":["pad_a","space"]}
    })
}

fn write_project(data: &Path, document: serde_json::Value) -> Result<Project> {
    fs::write(data.join("game.json"), serde_json::to_vec(&document)?)?;
    Project::open::<EmptyProject>(&data.join("game.json"), None)
}

#[test]
fn publishing_preserves_authored_motion_and_rejects_silent_fallback_or_drift() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path();
    let scene = create_new_project(&root.join("zone"), "Animated")?;
    let mut description: serde_json::Value = read_json(&scene)?;
    description["builder"] = json!("animated");
    fs::write(scene, description.to_string())?;
    let hero = root.join("assets/hero");
    let library = hero.join("extra");
    fs::create_dir_all(&library)?;
    let mut bank = json!({
        "version":1,"fps":30,"bones":["hips"],"clips":[{"name":"take","frames":2}]
    });
    fs::write(library.join("bank.json"), bank.to_string())?;
    bank["libraries"] = json!([{"namespace":"shared","path":"extra"}]);
    fs::write(hero.join("bank.json"), bank.to_string())?;
    let mut row = [0_f32; 32];
    row[31] = 1.;
    let poses = row
        .repeat(2)
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect::<Vec<_>>();
    for dir in [&hero, &library] {
        fs::write(dir.join("poses.bin"), &poses)?;
    }
    let graph = r#"{"root":"play","parameters":{"marker":true},
        "nodes":[{"id":"play","op":"sequence","clip":"shared/take"}]}"#;
    fs::create_dir(hero.join("pose-graphs"))?;
    fs::write(hero.join("pose-graphs/evaluation.json"), graph)?;
    fs::write(hero.join("draft.txt"), "local editor notes")?;

    let stage = tempfile::tempdir()?;
    let data = stage.path().join("data");
    let mut doc = manifest();
    // The main file is also declared manually. All remaining inputs are implicit.
    doc["assets"] = json!(["hero/bank.json"]);
    let mut project = write_project(root, doc.clone())?;
    let Prepared {
        ctx,
        copies,
        motion,
    } = Prepared::load(&project, &data)?;
    project
        .scene
        .cook_cells(&ctx.world, &ctx.assets, &data.join("zone"), 0)?;
    drop(ctx);
    copies.copy()?;
    source.close()?;
    let staged = write_project(&data, doc)?;
    assert!(!staged.assets.join("hero/draft.txt").exists());
    let loaded = verify_contents(&staged, Some(&motion))?;
    let (bank, _) = loaded.locomotion_sets.values().next().unwrap();
    assert!(bank.graph.evaluation().parameter("marker").is_some());
    assert!(bank.sample_range_by_prefix("shared/take").is_some());
    drop(loaded);

    let path = staged.assets.join("hero/pose-graphs/evaluation.json");
    // Equal length, still valid, but a different program.
    fs::write(&path, graph.replace("marker", "marked"))?;
    let changed = verify_contents(&staged, Some(&motion))
        .err()
        .context("accepted changed graph")?;
    assert!(
        changed.to_string().contains("changed staged motion input")
            && changed.to_string().contains("evaluation.json"),
        "{changed:#}"
    );
    fs::remove_file(path)?;
    let missing = verify_contents(&staged, Some(&motion))
        .err()
        .context("accepted missing graph")?;
    assert!(
        missing.to_string().contains("missing staged motion input")
            && missing.to_string().contains("evaluation.json"),
        "{missing:#}"
    );
    // Authoring the same project with no custom graph is intentionally legal.
    let defaulted = verify(&staged)?;
    let (bank, _) = defaulted.locomotion_sets.values().next().unwrap();
    assert!(bank.graph.evaluation().parameter("marker").is_none());
    Ok(())
}

#[test]
fn player_rejects_shadowed_actions_in_the_manifest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    create_new_project(&dir.path().join("zone"), "Room")?;
    let file = dir.path().join("game.json");
    let json = serde_json::to_string(&manifest())?;
    fs::write(
        &file,
        json.replacen(r#""actions":{"#, r#""actions":{"move":["s"],"#, 1),
    )?;
    assert!(Project::open::<EmptyProject>(&file, None).is_err());
    Ok(())
}

#[test]
fn player_rejects_shadowed_file_records_in_an_otherwise_valid_index() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let exe = root.join("Sandbox.exe");
    fs::write(&exe, b"compiled")?;
    fs::create_dir(root.join("data"))?;
    let index = Index::build(root, "Sandbox.exe")?;
    let mut unsupported = serde_json::to_value(&index)?;
    assert_eq!(unsupported["version"], 1);
    unsupported["version"] = json!(2);
    fs::write(root.join(INDEX), serde_json::to_vec(&unsupported)?)?;
    let error = Index::read(&exe).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported package.json version 2"),
        "{error:#}"
    );

    let json = serde_json::to_string(&index)?;
    let bad = json.replacen(
        r#""files":{"#,
        r#""files":{"Sandbox.exe":{"bytes":0,"sha256":"wrong"},"#,
        1,
    );
    fs::write(root.join(INDEX), bad)?;
    assert!(Index::read(&exe).is_err());
    fs::write(root.join(INDEX), json)?;
    Index::read(&exe)?;
    Ok(())
}

const MODEL_WITH_BUFFER: &str =
    r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"part.bin","byteLength":4}]}"#;

fn model_scene(zone: &Path, models: serde_json::Value) -> Result<PathBuf> {
    let file = create_new_project(zone, "Room")?;
    let mut scene: serde_json::Value = read_json(&file)?;
    scene["assets"] = models;
    fs::write(&file, serde_json::to_vec(&scene)?)?;
    Ok(file)
}

#[test]
fn player_collects_model_dependencies_even_when_also_listed_as_raw_assets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let name = if cfg!(windows) {
        "MODEL.asset"
    } else {
        "model.asset"
    };
    let file = model_scene(
        &root.join("zone"),
        json!([{"id":"model","kind":"model","path":name}]),
    )?;
    let mut doc = manifest();
    doc["assets"] = json!(["model.asset"]);
    let assets = root.join("assets");
    fs::create_dir(&assets)?;
    fs::write(assets.join("model.asset"), MODEL_WITH_BUFFER)?;
    let project = write_project(root, doc.clone())?;
    let staging = root.join("stage/data");
    assert!(Copies::collect(&project, &staging).is_err());
    assert!(!staging.exists());
    fs::write(assets.join("part.bin"), b"mesh")?;
    Copies::collect(&project, &staging)?.copy()?;
    fs::create_dir(staging.join("zone"))?;
    fs::copy(file, staging.join("zone/scene.json"))?;
    fs::remove_file(assets.join("part.bin"))?;
    assert_eq!(fs::read(staging.join("assets/part.bin"))?, b"mesh");
    verify(&write_project(&staging, doc)?)?;
    Ok(())
}

#[test]
fn nested_asset_root_keeps_scene_precedence_and_relocates_fallback_models() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let zone = root.join("zone");
    let file = model_scene(
        &zone,
        json!([
            {"id":"local", "kind":"model", "path":"local.asset"},
            {"id":"fallback", "kind":"model", "path":"other.asset"},
        ]),
    )?;
    let local = zone.join("assets");
    fs::write(local.join("local.asset"), MODEL_WITH_BUFFER)?;
    fs::write(local.join("part.bin"), b"near")?;
    let library = zone.join("development");
    fs::create_dir(&library)?;
    fs::write(library.join("local.asset"), b"shadowed")?;
    fs::write(library.join("other.asset"), MODEL_WITH_BUFFER)?;
    fs::write(library.join("part.bin"), b"far!")?;
    let game = root.join("game.json");
    fs::write(&game, serde_json::to_vec(&manifest())?)?;
    let project = Project::open::<EmptyProject>(&game, Some(library.canonicalize()?))?;
    let staging = root.join("stage/data");
    Copies::collect(&project, &staging)?.copy()?;
    fs::copy(file, staging.join("zone/scene.json"))?;
    assert_eq!(fs::read(staging.join("zone/assets/part.bin"))?, b"near");
    assert_eq!(fs::read(staging.join("assets/part.bin"))?, b"far!");
    assert!(!staging.join("zone/development").exists());
    verify(&write_project(&staging, manifest())?)?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn player_checks_existing_cache_destinations_before_starting_workers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = dir.path().join("cache");
    fs::create_dir(&cache)?;
    let args = Args::read(["--cache".into(), cache.clone().into_os_string()].into_iter())?;
    for name in [
        "baked_dags",
        "baked_vtex",
        "pipeline_cache",
        "baked_dags/hlod",
    ] {
        let child = cache.join(name);
        fs::create_dir_all(child.parent().unwrap())?;
        fs::write(&child, b"preserve")?;
        assert!(
            crate::archive_dirs("sandbox", &args, None).is_err(),
            "{name}"
        );
        assert_eq!(fs::read(&child)?, b"preserve");
        fs::remove_file(&child)?;
        fs::create_dir(&child)?;
        assert!(crate::archive_dirs("sandbox", &args, Some(&child.canonicalize()?)).is_err());
        assert_eq!(fs::read_dir(&child)?.count(), 0);
    }
    let dirs = crate::archive_dirs("sandbox", &args, None)?;
    assert_eq!(
        dirs.writable,
        Some(cache.canonicalize()?.join("baked_dags"))
    );
    Ok(())
}

#[test]
fn project_and_replay_enforce_action_edges_and_cancel_stale_input() -> Result<()> {
    let root = tempfile::tempdir()?;
    create_new_project(&root.path().join("zone"), "Room")?;
    let mut project = write_project(root.path(), manifest())?;
    verify(&project)?;
    let mut tape = Replay::parse(
        r#"{"version":1,"hz":144,"frames":6,"events":[
        {"tick":1,"event":{"stick":[0,0.75]}},
        {"tick":1,"event":{"down":"space"}},
        {"tick":1,"event":{"up":"space"}},
        {"tick":1,"event":{"look":[100,-50]}},
        {"tick":2,"event":{"down":"pad_a"}},
        {"tick":2,"event":{"down":"w"}},
        {"tick":3,"event":{"up":"w"}},
        {"tick":3,"event":{"down":"space"}},
        {"tick":4,"event":{"up":"space"}},
        {"tick":5,"event":{"scroll":2}},
        {"tick":5,"event":"reset"},
        {"tick":6,"event":{"down":"pad_a"}}
    ]}"#,
    )?;
    let mut events = Vec::new();
    let input = &mut project.input;
    for n in 1..=tape.frames {
        tape.events(n, &mut events)?;
        input.update(events.drain(..));
        assert_eq!(input.reset, n == 5);
        assert_eq!(input.pressed("trigger"), matches!(n, 1 | 2 | 6));
        assert_eq!(
            input.value("trigger"),
            if matches!(n, 2..=4 | 6) { 1. } else { 0. }
        );
        assert_eq!(
            input.value("move"),
            match n {
                1 | 3 | 4 => 0.75,
                2 => 1.,
                _ => 0.,
            }
        );
        assert_eq!(input.look.x, if n == 1 { 0.5 } else { 0. });
        assert_eq!(input.wheel, 0.);
    }
    Ok(())
}

#[test]
fn reject_incompatible_projects_and_conflicting_cli_modes_before_loading() -> Result<()> {
    let root = tempfile::tempdir()?;
    create_new_project(&root.path().join("zone"), "Sandbox")?;
    for path in ["assets", "GAME.JSON", "baked_dags", "BAKED_VTEX"] {
        let mut document = manifest();
        document["entry"] = json!(format!("{path}/scene.json"));
        let Err(error) = write_project(root.path(), document) else {
            panic!("reserved entry accepted: {path}")
        };
        assert!(
            error.to_string().contains("reserved data directory"),
            "{path}: {error:#}"
        );
    }
    let cases = [
        ("/version", json!(0)),
        ("/logic", json!("unlinked")),
        ("/entry", json!("../scene.json")),
        ("/assets", json!(["a.bin", "A.bin"])),
        ("/actions/move", json!(["w", "w"])),
        ("/actions/trigger", json!([])),
        ("/runtime/width", json!(0)),
        ("/runtime/look_scale", json!(0)),
        ("/export/package", json!("--bin")),
        ("/export/target", json!("other")),
        ("/export/executable", json!("dir/foo.exe")),
        ("/id", json!("con")),
    ];
    for (path, replacement) in cases {
        let mut document = manifest();
        *document.pointer_mut(path).unwrap() = replacement;
        assert!(write_project(root.path(), document).is_err(), "{path}");
    }
    for path in [
        "",
        "//machine/share/x",
        "a//b",
        "C:/files/a",
        "a/./b",
        "a/../b",
        "z./a",
        "AUX.txt",
        "assets/Com2",
        "a:x",
        "p/*.bin",
    ] {
        assert!(relative(Path::new(path)).is_err(), "{path}");
    }
    let args = Args::read(["--ray-backend", "khr-tlas"].into_iter().map(Into::into))?;
    assert_eq!(args.backend, engine_render_api::RayAccelBackend::KhrTlas);
    for args in [
        "--export game",
        "--assets x",
        "--profile vsm --verify",
        "--ray-backend unsupported",
        "--frames 0",
        "--capture 2",
        "--report x --capture 3 --frames 2",
        "--verify --verify",
        "--cache path --no-cache",
        "--replay route --fixed-hz 30",
        "--report out --gpu-stride 0",
    ] {
        assert!(
            Args::read(args.split_whitespace().map(Into::into)).is_err(),
            "{args}"
        );
    }
    Ok(())
}

#[test]
fn portable_closure_rejects_missing_modified_or_extra_payload_and_isolates_cache() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("Install with spaces");
    let data = root.join("data");
    create_new_project(&data.join("zone"), "Sandbox")?;
    let assets = data.join("assets");
    fs::create_dir_all(assets.join("models"))?;
    let mut value = manifest();
    value["assets"] = json!(["models/ship.gltf"]);
    let model = assets.join("models/ship.gltf");
    fs::write(
        &model,
        r#"{"buffers":[{"uri":"data:a"},{"uri":"./mesh%20data.bin"}],"images":[{"uri":"./map.png"}]}"#,
    )?;
    let project = write_project(&data, value)?;
    let buffer = assets.join("models/mesh data.bin");
    fs::write(&buffer, b"mesh")?;
    assert!(verify(&project).is_err());
    fs::write(assets.join("models/map.png"), b"map")?;
    let staging = fixture.path().join("staging");
    Copies::collect(&project, &staging)?.copy()?;
    assert_eq!(
        fs::read(staging.join("assets/models/mesh data.bin"))?,
        b"mesh"
    );
    let exe = root.join("Sandbox.exe");
    fs::write(&exe, b"compiled")?;
    fs::create_dir(data.join("baked_dags"))?;
    fs::write(data.join("baked_dags/x.ndag"), b"cooked")?;
    let index = Index::build(&root, "Sandbox.exe")?;
    fs::write(root.join(INDEX), serde_json::to_vec(&index)?)?;
    #[cfg(windows)]
    installed::<EmptyProject>(&root.join("sandbox.exe"))?;
    assert!(Index::read(&root.join("Renamed.exe")).is_err());
    #[cfg(windows)]
    {
        let install = root.canonicalize()?;
        assert!(crate::check_output(&data.join("uncreated/cache"), Some(&install)).is_err());
        assert!(!data.join("uncreated").exists());
        let cache = fixture.path().join("scratch");
        let mut args = Args::read(["--cache".into(), cache.clone().into_os_string()].into_iter())?;
        let dirs = crate::archive_dirs("sandbox", &args, Some(&install))?;
        let textures = dirs.sibling(engine_assets::ArchiveDirs::VTEX_DIR);
        assert_eq!(textures.installed.unwrap(), install.join("data/baked_vtex"));
        assert_eq!(
            textures.writable.unwrap(),
            cache.canonicalize()?.join("baked_vtex")
        );
        assert_eq!(dirs.installed.unwrap(), install.join("data/baked_dags"));
        assert_eq!(
            dirs.writable.unwrap(),
            cache.canonicalize()?.join("baked_dags")
        );
        assert_eq!(fs::read_dir(&cache)?.count(), 0);
        args.cache = Some(data.join("cache"));
        assert!(crate::archive_dirs("sandbox", &args, Some(&install)).is_err());
        args.cache = Some(exe.clone());
        assert!(crate::archive_dirs("sandbox", &args, None).is_err());
        let args = Args::read(["--no-cache".into()].into_iter())?;
        let dirs = crate::archive_dirs("sandbox", &args, Some(&install))?;
        assert!(
            dirs.sibling(engine_assets::ArchiveDirs::VTEX_DIR)
                .writable
                .is_none()
        );
        assert!(dirs.writable.is_none());
        assert_eq!(fs::read(dirs.installed.unwrap().join("x.ndag"))?, b"cooked");
    }
    let extra = data.join("new.bin");
    fs::write(&extra, b"?")?;
    assert!(Index::read(&exe).is_err());
    fs::remove_file(extra)?;
    fs::write(&buffer, b"mEsh")?;
    assert!(Index::read(&exe).is_err());
    fs::remove_file(&buffer)?;
    assert!(Index::read(&exe).is_err());
    fs::write(&buffer, b"mesh")?;
    verify(&installed::<EmptyProject>(&exe)?)?;
    fs::write(&exe, b"modified")?;
    assert!(installed::<EmptyProject>(&exe).is_err());
    Ok(())
}
