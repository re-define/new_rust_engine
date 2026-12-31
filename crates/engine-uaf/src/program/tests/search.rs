use super::*;
use crate::{PoseQuery, SearchOutcome};
use glam::Vec3;
use serde_json::json;

fn channels() -> serde_json::Value {
    json!({"channels":[
        {"feature":{"kind":"trajectory_position","time_s":0.35},"weight":3.0},
        {"feature":{"kind":"trajectory_heading","time_s":0.6,"axes":"x"},"weight":1.0},
        {"feature":{"kind":"trajectory_velocity","time_s":0.2},"weight":2.0},
        {"feature":{"kind":"speed"},"weight":1.0}
    ]})
}

#[test]
fn trajectory_only_matching_uses_actor_space_and_needs_no_fk_history() {
    let mut bank = bank();
    bank.set_pose_search(channels().to_string().as_bytes())
        .unwrap();
    assert!(!bank.matching_needs_feet());
    assert_eq!(bank.pose_search_dimensions(), Some(6));
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::X * 2.);
    let stack = TraitStack::default();
    for (mirrored, name) in [(false, "strafe-right"), (true, "strafe-left")] {
        let mut a = actor(&bank, 1);
        a.mirrored = mirrored;
        a.desired_clip_range = None;
        stack.tick(&ctx, &mut a);
        let SearchOutcome::Candidate(hit) = a.decision.search else {
            panic!("not searching")
        };
        assert!(
            bank.sample_range_by_prefix(name)
                .unwrap()
                .contains(&a.current_sample)
        );
        assert_eq!(a.current_sample, hit.sample_index);
        assert!(hit.feature_cost < 1e-6);
        assert!(a.last_root_motion.translation.x > 0.);
        assert_eq!(a.last_evaluation.samples, 1);
    }
}

#[test]
fn diagnostics_use_the_same_hip_feet_phase_bone_and_normalized_rows_as_selection() {
    let mut config = channels();
    config["normalize"] = json!(true);
    for feature in [
        json!({"kind":"hip","axes":"yz"}),
        json!({"kind":"phase"}),
        json!({"kind":"foot_position","side":"right"}),
        json!({"kind":"foot_velocity","side":"left","axes":"xz"}),
        json!({"kind":"bone_rotation","bone":"elbow_r"}),
    ] {
        config["channels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"feature":feature,"weight":1.5}));
    }
    let mut bank = bank();
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    assert!(bank.matching_needs_feet());
    assert_eq!(bank.pose_search_dimensions(), Some(21));
    let mut a = actor(&bank, 2);
    a.current_sample = bank.sample_range_by_prefix("walk").unwrap().start + 15;
    a.current_pose.hip = bank.poses[a.current_sample].hip;
    a.current_pose.rotations = bank
        .pose_rotations(a.current_sample)
        .iter()
        .map(|q| -*q)
        .collect();
    a.last_evaluation.revision = 1;
    let p = prediction(Vec3::Z * 1.6);
    let mut q = PoseQuery::new(&a, &p);
    let first = bank.match_pose(&q).unwrap();
    assert_eq!(first.sample_index, a.current_sample);
    assert!(first.feature_cost < 1e-6);
    let range = bank.sample_range_by_prefix("run").unwrap();
    q.allowed_range = Some(&range);
    let hit = bank.match_pose(&q).unwrap();
    assert!(range.contains(&hit.sample_index));
    let costs = bank.channel_costs(&q, hit.sample_index).unwrap();
    assert_eq!(costs.len(), 9);
    assert!((costs.iter().sum::<f32>() - hit.feature_cost).abs() < 1e-4);
    assert!(costs[0] > 0. && costs[3] > 0.);
    assert!(bank.channel_costs(&q, usize::MAX).is_none());
    q.allowed_range = Some(&(0..0));
    assert!(bank.match_pose(&q).is_none());
}

#[test]
fn custom_file_and_failed_reconfiguration_leave_a_known_index() {
    let dir = crate::test_motion::directory();
    let path = dir.path().join("pose-search.json");
    std::fs::remove_file(dir.path().join("search.json")).unwrap();
    std::fs::write(&path, channels().to_string()).unwrap();
    let mut bank = MotionBank::load_from_dir(dir.path()).unwrap();
    for bad in [
        json!({"kind":"trajectory_heading","time_s":0.7}),
        json!({"kind":"trajectory_velocity","time_s":0.4,"axes":"y"}),
        json!({"kind":"bone_rotation","bone":"missing"}),
        json!({"kind":"hip","unknown":true}),
    ] {
        let data = json!({"channels":[{"feature":bad,"weight":1.0}]});
        assert!(bank.set_pose_search(data.to_string().as_bytes()).is_err());
    }
    assert!(bank.set_pose_search(br#"{"channels":[]}"#).is_err());
    assert_eq!(bank.pose_search_dimensions(), Some(6));
    let a = actor(&bank, 1);
    let mut traj = prediction(Vec3::Z * 4.);
    let hit = bank.match_pose(&PoseQuery::new(&a, &traj)).unwrap();
    assert!(
        bank.sample_range_by_prefix("run")
            .unwrap()
            .contains(&hit.sample_index)
    );
    traj.points[0].time_offset_s = 0.41;
    assert!(bank.match_pose(&PoseQuery::new(&a, &traj)).is_none());
    std::fs::write(&path, "{}").unwrap();
    let Err(e) = MotionBank::load_from_dir(dir.path()) else {
        panic!()
    };
    assert!(e.to_string().contains("pose-search.json"));
}

#[test]
fn independent_libraries_link_to_disjoint_samples_and_graph_players() {
    use std::fs;
    let main = crate::test_motion::directory();
    let external = crate::test_motion::directory();
    let file = main.path().join("bank.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    manifest["libraries"] = json!([{"namespace":"park","path":external.path()}]);
    fs::write(&file, manifest.to_string()).unwrap();
    let mut bank = MotionBank::load_from_dir(main.path()).unwrap();
    assert!(bank.kd_tree.is_some());
    let a = bank.sample_range_by_prefix("run").unwrap();
    let b = bank.sample_range_by_prefix("park/run").unwrap();
    assert!(b.start > a.end);
    assert!(bank.is_looped(b.start));
    assert_eq!(bank.pose_rotations(a.start), bank.pose_rotations(b.start));
    bank.set_pose_search(channels().to_string().as_bytes())
        .unwrap();
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::Z * 4.);
    let mut actor = actor(&bank, 9);
    actor.desired_clip_range = Some(b.clone());
    TraitStack::default().tick(&ctx, &mut actor);
    assert!(b.contains(&actor.current_sample));
    bank.set_evaluation_graph(
        br#"{"root":"run","nodes":[{"id":"run","op":"sequence","clip":"park/run_41"}]}"#,
    )
    .unwrap();
    TraitStack::default().tick(&context(&bank), &mut actor);
    assert_eq!(actor.sequence_frame(0), Some(0.));
    assert!(
        actor
            .current_pose
            .rotations
            .iter()
            .zip(bank.pose_rotations(b.start))
            .all(|(x, y)| x.abs_diff_eq(*y, 1e-6))
    );

    let child = external.path().join("bank.json");
    let mut other: serde_json::Value = serde_json::from_slice(&fs::read(&child).unwrap()).unwrap();
    other["fps"] = json!(60);
    fs::write(&child, other.to_string()).unwrap();
    let Err(err) = MotionBank::load_from_dir(main.path()) else {
        panic!()
    };
    assert!(err.to_string().contains("park"));
    other["fps"] = json!(30);
    other["bones"][0] = json!("not_hips");
    fs::write(&child, other.to_string()).unwrap();
    assert!(MotionBank::load_from_dir(main.path()).is_err());
}

#[test]
fn actor_database_changes_preempt_cooldowns_and_keep_shared_storage_independent() {
    use crate::SelectionReason;
    let mut config = channels();
    config["databases"] = json!([
        {"name":"street","clips":["walk_*","walk_41"]},
        {"name":"rush","clips":["run_*"]},
        {"name":"preferred","clips":["run_42"],"bias":-0.1}
    ]);
    let mut bank = bank();
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    assert_eq!(
        bank.databases()
            .map(|(_, n, count)| (n, count))
            .collect::<Vec<_>>(),
        [("street", 360), ("rush", 270), ("preferred", 90)]
    );
    let street = bank.database_set(&["street"]).unwrap();
    let rush = bank.database_set(&["rush", "rush"]).unwrap();
    assert_eq!(rush.ids().len(), 1);
    let mut a = actor(&bank, 11);
    a.desired_clip_range = None;
    let mut b = actor(&bank, 12);
    b.desired_clip_range = None;
    let stack = TraitStack::default();
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::Z * 4.);
    bank.set_databases(&mut a, Some(&street)).unwrap();
    stack.tick(&ctx, &mut a);
    stack.tick(&ctx, &mut b);
    assert_eq!(
        bank.database_name(a.decision.database.unwrap()),
        Some("street")
    );
    assert_eq!(
        bank.database_name(b.decision.database.unwrap()),
        Some("preferred")
    );
    assert!(a.search_cooldown_s > ctx.dt);
    bank.set_databases(&mut a, Some(&rush)).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(
        bank.database_name(a.decision.database.unwrap()),
        Some("rush")
    );
    assert_eq!(a.decision.reason, SelectionReason::DatabaseChange);
    assert!(
        bank.sample_range_by_prefix("run")
            .unwrap()
            .contains(&a.current_sample)
    );
    bank.set_databases(&mut a, Some(&rush)).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(a.decision.search, SearchOutcome::Skipped);
    assert_eq!(a.decision.database, Some(rush.ids()[0]));
    a.desired_clip_range = bank.sample_range_by_prefix("idle");
    stack.tick(&ctx, &mut a);
    assert_eq!(a.decision.search, SearchOutcome::NoMatch);
    assert_eq!(a.decision.database, None);
    a.desired_clip_range = None;
    bank.set_databases(&mut a, None).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(
        bank.database_name(a.decision.database.unwrap()),
        Some("preferred")
    );
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    assert!(bank.database_name(street.ids()[0]).is_none());
    assert!(bank.set_databases(&mut a, Some(&street)).is_err());
    assert!(bank.database_set(&[]).is_err());
    assert!(bank.database_set(&["absent"]).is_err());
}

#[test]
fn overlapping_databases_use_author_order_and_reject_broken_filters() {
    let mut config = channels();
    let mut bank = bank();
    let walk = json!({"name":"walk","clips":["walk_*"]});
    config["databases"] = json!([walk,{"name":"second","clips":["walk_*"]}]);
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    let set = bank.database_set(&["second", "walk"]).unwrap();
    let mut a = actor(&bank, 0);
    bank.set_databases(&mut a, Some(&set)).unwrap();
    let p = prediction(Vec3::Z * 1.6);
    let hit = bank.match_pose(&PoseQuery::new(&a, &p)).unwrap();
    assert_eq!(hit.database, Some(set.ids()[0]));
    for bad in [
        json!([]),
        json!([walk, walk]),
        json!([{"name":"","clips":["*"]}]),
        json!([{"name":"a","clips":["jog*left"]}]),
        json!([{"name":"a","clips":["unknown"]}]),
    ] {
        config["databases"] = bad;
        assert!(bank.set_pose_search(config.to_string().as_bytes()).is_err());
        assert_eq!(bank.database_name(set.ids()[0]), Some("walk"));
    }
}

fn chooser_config() -> serde_json::Value {
    let mut config = channels();
    config["databases"] = json!([
        {"name":"walk","clips":["walk_*"]},
        {"name":"run","clips":["run_*"]},
        {"name":"idle","clips":["idle_*"]}
    ]);
    let forward = json!([
        {"kind":"speed_range","min":3.,"max":5.},
        {"kind":"angle_sector","min_deg":-45.,"max_deg":45.}
    ]);
    config["database_chooser"] = json!({
        "rows":[
            {"filters":forward,"databases":["run","walk","run"]},
            {"filters":forward,"databases":["walk"]},
            {"filters":[{"kind":"gameplay_tag","tag":"State.Sneak"}],"databases":["walk"],"priority":1}
        ],
        "fallback":["idle"]
    });
    config
}

#[test]
fn motion_match_chooser_preempts_cooldown_but_respects_an_explicit_override() {
    let dir = crate::test_motion::directory();
    std::fs::write(
        dir.path().join("pose-search.json"),
        chooser_config().to_string(),
    )
    .unwrap();
    let mut bank = MotionBank::load_from_dir(dir.path()).unwrap();
    bank.set_evaluation_graph(br#"{"root":"move","nodes":[{"id":"move","op":"motion_match"}]}"#)
        .unwrap();
    let mut a = actor(&bank, 1);
    a.desired_clip_range = None;
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::Z * 4.);
    let stack = TraitStack::default();
    let selected = |a: &UafInstance| bank.database_name(a.decision.database.unwrap()).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(selected(&a), "idle");
    assert!(a.search_cooldown_s > ctx.dt);
    let graph = bank.graph.evaluation();
    assert!(graph.try_advance_throttled_steady_state(&ctx, &mut a));
    ctx.physics.velocity = Vec3::new(0., 12., 4.);
    assert!(!graph.try_advance_throttled_steady_state(&ctx, &mut a));
    stack.tick(&ctx, &mut a);
    assert_eq!(
        a.chooser_databases.as_ref().unwrap().ids(),
        bank.database_set(&["walk", "run"]).unwrap().ids()
    );
    assert_eq!(selected(&a), "run");
    assert!(
        bank.sample_range_by_prefix("run")
            .unwrap()
            .contains(&a.current_sample)
    );
    stack.tick(&ctx, &mut a);
    assert_eq!(a.decision.search, SearchOutcome::Skipped);

    a.add_gameplay_tag("State.Sneak.Aim");
    stack.tick(&ctx, &mut a);
    assert_eq!(selected(&a), "walk");
    let manual = bank.database_set(&["idle"]).unwrap();
    bank.set_databases(&mut a, Some(&manual)).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(selected(&a), "idle");
    a.clear_gameplay_tags();
    stack.tick(&ctx, &mut a);
    assert_eq!(selected(&a), "idle");
    bank.set_databases(&mut a, None).unwrap();
    stack.tick(&ctx, &mut a);
    assert_eq!(selected(&a), "run");
    ctx.physics.velocity = -Vec3::Z * 4.;
    stack.tick(&ctx, &mut a);
    assert_eq!(selected(&a), "idle");
}

#[test]
fn chooser_reload_rejects_bad_references_and_retires_same_named_handles() {
    let mut bank = bank();
    let mut config = chooser_config();
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    let walk = bank.database_set(&["walk"]).unwrap();
    for (path, value, cause) in [
        (
            "/database_chooser/rows/0/databases",
            json!(["missing"]),
            "missing",
        ),
        ("/database_chooser/fallback", json!(["bad"]), "fallback"),
        (
            "/database_chooser/fallback",
            json!([]),
            "empty database selection",
        ),
        (
            "/database_chooser/rows/0/filters/0/min",
            json!(6.),
            "speed_range",
        ),
        ("/database_chooser/rows/0/filters", json!([]), "filters"),
    ] {
        let mut broken = config.clone();
        *broken.pointer_mut(path).unwrap() = value;
        let error = bank
            .set_pose_search(broken.to_string().as_bytes())
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("database_chooser") && message.contains(cause),
            "{path}: {message}"
        );
        assert_eq!(bank.database_name(walk.ids()[0]), Some("walk"));
    }

    let stack = TraitStack::default();
    let mut automatic = actor(&bank, 1);
    let mut manual = actor(&bank, 2);
    automatic.desired_clip_range = None;
    manual.desired_clip_range = None;
    bank.set_databases(&mut manual, Some(&walk)).unwrap();
    for a in [&mut automatic, &mut manual] {
        stack.tick(&context(&bank), a);
    }
    assert_eq!(
        bank.database_name(automatic.decision.database.unwrap()),
        Some("idle")
    );
    assert_eq!(manual.decision.database, Some(walk.ids()[0]));

    config["database_chooser"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    assert!(bank.set_databases(&mut manual, Some(&walk)).is_err());
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::Z * 4.);
    for a in [&mut automatic, &mut manual] {
        // Same names and slots, different generation. Neither selector survives.
        stack.tick(&ctx, a);
        assert!(a.databases.is_none() && a.chooser_databases.is_none());
        assert_eq!(
            bank.database_name(a.decision.database.unwrap()),
            Some("run")
        );
    }
    automatic.add_gameplay_tag("State.Sneak");
    stack.tick(&ctx, &mut automatic);
    assert_eq!(
        bank.database_name(automatic.decision.database.unwrap()),
        Some("walk")
    );
    automatic.clear_gameplay_tags();
    stack.tick(&ctx, &mut automatic);
    assert_eq!(
        bank.database_name(automatic.decision.database.unwrap()),
        Some("run")
    );

    automatic.add_gameplay_tag("State.Sneak");
    stack.tick(&ctx, &mut automatic);
    config.as_object_mut().unwrap().remove("database_chooser");
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::Z * 4.);
    stack.tick(&ctx, &mut automatic);
    assert!(automatic.chooser_databases.is_none());
    assert_eq!(
        bank.database_name(automatic.decision.database.unwrap()),
        Some("run")
    );

    // Replacing the whole bank with a legacy one must not keep any stale
    // index or unconditionally block the steady-state path.
    let manual = bank.database_set(&["walk"]).unwrap();
    bank.set_databases(&mut automatic, Some(&manual)).unwrap();
    let legacy = crate::test_motion::bank();
    stack.tick(&context(&legacy), &mut automatic);
    assert!(automatic.databases.is_none() && !automatic.databases_changed);
    assert!(automatic.decision.database.is_none());
}

fn bank_with_throttled_chooser() -> MotionBank {
    let mut config = chooser_config();
    config["database_chooser"]["fallback"] = json!(["walk"]);
    config["database_chooser"]["rows"][2]["databases"] = json!(["run"]);
    let mut bank = bank();
    bank.set_pose_search(config.to_string().as_bytes()).unwrap();
    bank.set_evaluation_graph(br#"{"root":"move","nodes":[{"id":"move","op":"motion_match"}]}"#)
        .unwrap();
    bank
}

#[test]
fn chooser_steady_steps_count_elapsed_time_once_and_defer_a_due_search_to_update() {
    let bank = bank_with_throttled_chooser();
    let graph = bank.graph.evaluation();
    let stack = TraitStack::default();
    let ctx = context(&bank);
    let mut a = actor(&bank, 16);
    stack.tick(&ctx, &mut a);
    let mut reference = a.clone();
    stack.tick(&ctx, &mut reference);
    assert!(graph.try_advance_throttled_steady_state(&ctx, &mut a));
    assert_eq!(a.search_cooldown_s, reference.search_cooldown_s);
    a.search_cooldown_s = ctx.dt;
    let before = (
        a.current_sample,
        a.sample_fraction,
        a.time_since_last_jump_s,
    );
    assert!(!graph.try_advance_throttled_steady_state(&ctx, &mut a));
    assert_eq!(
        before,
        (
            a.current_sample,
            a.sample_fraction,
            a.time_since_last_jump_s
        )
    );
    assert_eq!(a.search_cooldown_s, ctx.dt);
    stack.tick(&ctx, &mut a);
    assert!(matches!(a.decision.search, SearchOutcome::Candidate(_)));
    assert!(a.search_cooldown_s > ctx.dt);
}

#[test]
fn chooser_force_interrupts_run_on_the_next_steady_display_tick() {
    use crate::PoseSearchInterruptMode::*;
    let bank = bank_with_throttled_chooser();
    for mode in [ForceInterrupt, ForceInterruptAndInvalidateContinuingPose] {
        with_warm_pose(&bank, |pool, job| {
            let before = job.instance.last_update.revision;
            assert!(job.instance.search_cooldown_s > job.ctx.dt);
            job.instance.set_pose_search_interrupt_mode(mode);
            evaluate_pose_jobs(pool, std::slice::from_mut(job));
            assert!(job.instance.last_update.revision > before, "{mode:?}");
            assert!(matches!(
                job.instance.decision.search,
                SearchOutcome::Candidate(_)
            ));
            assert_eq!(job.instance.interrupt_mode, InterruptOnDatabaseChange);
        });
    }
}

#[test]
fn chooser_database_cuts_publish_the_new_pose_between_display_deadlines() {
    let bank = bank_with_throttled_chooser();
    let run = bank.database_set(&["run"]).unwrap();
    for manual in [false, true] {
        with_warm_pose(&bank, |pool, job| {
            let before = job.instance.last_evaluation.revision;
            assert_eq!(
                bank.database_name(job.instance.decision.database.unwrap()),
                Some("walk")
            );
            job.instance.desired_clip_range = None;
            if manual {
                bank.set_databases(job.instance, Some(&run)).unwrap();
            } else {
                job.instance.add_gameplay_tag("State.Sneak");
            }
            let evaluated = evaluate_pose_jobs(pool, std::slice::from_mut(job));
            assert_eq!(
                job.instance.decision.reason,
                crate::SelectionReason::DatabaseChange
            );
            assert_eq!(job.instance.decision.database, Some(run.ids()[0]));
            assert_eq!(evaluated, 1, "manual={manual}");
            assert!(job.instance.last_evaluation.revision > before);
            assert_eq!(
                job.instance.last_evaluation.revision,
                job.instance.last_update.revision
            );
        });
    }
}

#[test]
fn chooser_releasing_an_equivalent_override_keeps_the_search_deadline() {
    let bank = bank_with_throttled_chooser();
    let ctx = context(&bank);
    let stack = TraitStack::default();
    let mut a = actor(&bank, 17);
    stack.tick(&ctx, &mut a);
    let walk = bank.database_set(&["walk"]).unwrap();
    for selection in [Some(&walk), None] {
        let cooldown = a.search_cooldown_s;
        bank.set_databases(&mut a, selection).unwrap();
        stack.tick(&ctx, &mut a);
        assert_eq!(a.decision.database, Some(walk.ids()[0]));
        assert_eq!(a.decision.search, SearchOutcome::Skipped, "{selection:?}");
        assert_eq!(a.search_cooldown_s, cooldown - ctx.dt);
    }
}

#[test]
fn chooser_overlapping_sets_preserve_valid_continuing_bias_unless_explicitly_invalidated() {
    use crate::PoseSearchInterruptMode::*;
    let bank = bank_with_throttled_chooser();
    let both = bank.database_set(&["walk", "run"]).unwrap();
    let mut ctx = context(&bank);
    ctx.trajectory = prediction(Vec3::Z * 1.6);
    let stack = TraitStack::default();
    let mut start = actor(&bank, 18);
    start.desired_clip_range = None;
    stack.tick(&ctx, &mut start);
    for mode in [
        InterruptOnDatabaseChange,
        InterruptOnDatabaseChangeAndInvalidateContinuingPose,
    ] {
        let mut a = start.clone();
        a.set_pose_search_interrupt_mode(mode);
        bank.set_databases(&mut a, Some(&both)).unwrap();
        stack.tick(&ctx, &mut a);
        let SearchOutcome::Candidate(hit) = a.decision.search else {
            panic!("no search for {mode:?}")
        };
        assert_eq!(hit.database, start.decision.database);
        assert_eq!(
            hit.adjustment < 0.,
            mode == InterruptOnDatabaseChange,
            "{mode:?}"
        );
    }
}
