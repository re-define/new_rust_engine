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
        register_project_builder(registry)
    }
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
    for event in [
        json!({"down":"stick_up"}),
        json!({"stick":[-2,0]}),
        json!({"position":[1,2,3]}),
    ] {
        let bad = json!({"version":1,"hz":60,"frames":4,"events":[{"tick":1,"event":event}]});
        assert!(Replay::parse(&bad.to_string()).is_err());
    }
    let mut unordered = json!({"version":1,"hz":60,"frames":4,"events":[{"tick":2,"event":"reset"},{"tick":1,"event":"reset"}]});
    assert!(Replay::parse(&unordered.to_string()).is_err());
    unordered["events"][1]["tick"] = json!(4);
    let mut tape = Replay::parse(&unordered.to_string())?;
    assert!(tape.events(3, &mut events).is_err());
    Ok(())
}

#[test]
fn reject_incompatible_projects_and_conflicting_cli_modes_before_loading() -> Result<()> {
    let root = tempfile::tempdir()?;
    create_new_project(&root.path().join("zone"), "Sandbox")?;
    let mut cases = vec![
        ("/version", json!(0)),
        ("/logic", json!("unlinked")),
        ("/entry", json!("assets/scene.json")),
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
    for (path, replacement) in cases.drain(..) {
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
    for args in [
        "--export game",
        "--assets x",
        "--profile vsm --verify",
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
