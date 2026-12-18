use super::*;
use crate::{PoseQuery, SearchOutcome};
use engine_core::motion::TrajectoryPrediction;
use glam::Vec3;
use serde_json::json;

fn prediction(v: Vec3) -> TrajectoryPrediction {
    let mut p = TrajectoryPrediction {
        desired_speed: v.length(),
        ..Default::default()
    };
    for (pt, t) in p.points.iter_mut().zip([0.2, 0.4, 0.6]) {
        pt.time_offset_s = t;
        pt.local_offset = t * v;
        pt.facing_dir = Vec3::Z;
    }
    p
}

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
    a.current_pose.rotations = bank.poses[a.current_sample]
        .rotations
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
    assert_eq!(bank.poses[a.start].rotations, bank.poses[b.start].rotations);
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
            .zip(&bank.poses[b.start].rotations)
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
