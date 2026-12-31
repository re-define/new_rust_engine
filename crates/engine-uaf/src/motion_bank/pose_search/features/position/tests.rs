use super::*;
use crate::{PoseQuery, UafInstance};
use engine_core::{EntityId, motion::TrajectoryPrediction};
use glam::Quat;
use serde_json::{Value, json};
use std::{f32::consts::FRAC_PI_2, fs};

fn load(mut data: Value, poses: &[Vec<Quat>]) -> Result<MotionBank> {
    let tmp = tempfile::tempdir()?;
    data["version"] = json!(1);
    data["fps"] = json!(30);
    data["clips"] = json!([{"name":"idle","frames":poses.len(),"looped":true}]);
    fs::write(tmp.path().join("bank.json"), data.to_string())?;
    let samples: Vec<u8> = poses
        .iter()
        .flat_map(|pose| {
            [0.; 28]
                .into_iter()
                .chain(pose.iter().flat_map(|q| q.to_array()))
        })
        .flat_map(f32::to_le_bytes)
        .collect();
    fs::write(tmp.path().join("poses.bin"), samples)?;
    MotionBank::load_from_dir(tmp.path())
}

fn config(bone: &str) -> Vec<u8> {
    // Three axes and weight three keep the matrix in metres.
    json!({"channels":[{"feature":{"kind":"bone_position","bone":bone},"weight":3.0}]})
        .to_string()
        .into_bytes()
}

#[test]
fn authored_offsets_and_mirrored_live_pose_share_hip_relative_fk() {
    let mut a = vec![Quat::IDENTITY; 6];
    a[0] = Quat::from_rotation_z(FRAC_PI_2);
    a[1] = Quat::from_rotation_x(FRAC_PI_2);
    a[3] = Quat::from_rotation_x(-FRAC_PI_2);
    a[4] = Quat::from_rotation_z(-FRAC_PI_2);
    let mut b = a.clone();
    b[2] = Quat::from_rotation_z(FRAC_PI_2);
    let mut bank = load(
        json!({
            "bones":["root","hips","arm_l","wrist_l","arm_r","wrist_r"],
            "bone_parents":[null,0,1,2,1,4],
            "bind_translations":[[9,8,7],[1,1,1],[0.3,0,0],[0,0.65,0],[-0.3,0,0],[0,0.65,0]]
        }),
        &[a, b],
    )
    .unwrap();
    bank.set_pose_search(&config("LeftHand")).unwrap();
    let rows = &bank.pose_search.as_ref().unwrap().matrix;
    assert!(Vec3::from_slice(rows).abs_diff_eq(Vec3::new(0., 0.3, 0.65), 1e-6));
    assert!(Vec3::from_slice(&rows[3..]).abs_diff_eq(-0.35 * Vec3::Y, 1e-6));
    let mut actor = UafInstance::new(EntityId::new(1, 1), 6, 0., false);
    let prediction = TrajectoryPrediction::default();
    // Current index stays on frame zero. The evaluated pose must select frame one.
    for mirror in [false, true] {
        actor.mirrored = mirror;
        actor.last_evaluation.revision = 1;
        crate::traits::sample_pose(
            &bank,
            1,
            1,
            0.,
            mirror,
            &mut actor.current_pose,
            Default::default(),
        );
        actor.current_pose.hip = Vec3::new(0.15, 0.08, -0.32);
        let query = PoseQuery::new(&actor, &prediction);
        let hit = bank.match_pose(&query).unwrap();
        assert_eq!(hit.sample_index, 1, "mirror={mirror}");
        assert!(hit.cost < 1e-10, "mirror={mirror}");
        let other = bank.channel_costs(&query, 0).unwrap();
        assert!((other[0] - 2. * 0.65_f32.powi(2)).abs() < 1e-5);
    }
}

#[test]
fn deep_fk_retains_root_rotation_and_every_segment() {
    let count = 43;
    let names: Vec<_> = (0..count).map(|i| format!("joint_{i}")).collect();
    let parents: Vec<_> = (0..count).map(|i: usize| i.checked_sub(1)).collect();
    let mut rotations = vec![Quat::IDENTITY; count];
    rotations[0] = Quat::from_rotation_z(FRAC_PI_2);
    let mut bank = load(
        json!({"bones":names,"bone_parents":parents,
        "bind_translations":vec![[0.125, 0., 0.]; count]}),
        &[rotations],
    )
    .unwrap();
    bank.set_pose_search(&config("joint_42")).unwrap();
    let row = &bank.pose_search.as_ref().unwrap().matrix;
    assert!(Vec3::from_slice(row).abs_diff_eq(5.25 * Vec3::Y, 1e-5));
}

#[test]
fn bad_hierarchy_and_missing_offsets_fail_before_publishing() {
    let poses = [vec![Quat::IDENTITY; 3]];
    let mut data = json!({"bones":["hips","a","b"]});
    for parents in [
        json!([null, 0]),
        json!([null, 1, 0]),
        json!([null, 2, 1]),
        json!([null, 0, 9]),
    ] {
        data["bone_parents"] = parents;
        let error = load(data.clone(), &poses).err().expect("invalid parents");
        assert!(format!("{error:#}").contains("bone_parents"));
    }
    data["bone_parents"] = json!([null, 0, null]);
    let mut bank = load(data.clone(), &poses).unwrap();
    bank.set_pose_search(&config("Pelvis")).unwrap();
    let error = bank.set_pose_search(&config("a")).unwrap_err();
    assert!(format!("{error:#}").contains("bind_translations"));
    assert_eq!(bank.pose_search.as_ref().unwrap().matrix, [0.; 3]);

    data["bind_translations"] = json!([[0, 0, 0], [0, 0, 1], [0, 1, 0]]);
    let mut bank = load(data, &poses).unwrap();
    bank.set_pose_search(&config("a")).unwrap();
    let error = bank.set_pose_search(&config("b")).unwrap_err();
    assert!(format!("{error:#}").contains("disconnected"));
    assert_eq!(bank.pose_search.as_ref().unwrap().matrix, [0., 0., 1.]);
}
