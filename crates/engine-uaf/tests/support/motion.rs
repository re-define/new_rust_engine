//! Build a small analytic rig through the real on-disk loading path. No scene
//! installation, network model, or external training data is needed in CI.
use crate::MotionBank;
use glam::Quat;
use serde_json::{Value, json};
use std::{f32::consts::TAU, fs};

const BONES: [&str; 21] = [
    "hips",
    "spine",
    "chest",
    "Neck_07",
    "head",
    "shoulder_r",
    "arm_r",
    "elbow_r",
    "wrist_r",
    "shoulder_l",
    "arm_l",
    "elbow_l",
    "wrist_l",
    "thigh_r",
    "knee_r",
    "foot_r",
    "toe_r",
    "thigh_l",
    "knee_l",
    "foot_l",
    "toe_l",
];

fn append(bytes: &mut Vec<u8>, data: &[f32]) {
    for v in data {
        bytes.extend(v.to_le_bytes());
    }
}

fn pose(bytes: &mut Vec<u8>, phase: f32, stride: f32) {
    let swing = phase.sin() * stride;
    append(bytes, &[0., 0., 0.04 * (phase * 2.).cos() * stride, 0.]);
    for j in 0..BONES.len() {
        let angle = match j {
            13 | 10 => 0.47 * swing,
            17 | 6 => -0.47 * swing,
            14 => (0.48 + 0.42 * phase.cos()) * stride,
            18 => (0.48 - 0.42 * phase.cos()) * stride,
            _ => 0.08 * (phase + j as f32).cos() * stride,
        };
        append(bytes, &Quat::from_rotation_x(angle).to_array());
    }
}

pub fn directory() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut clips = Vec::new();
    let mut classes = json!({});
    let mut bytes = Vec::new();
    let mut velocities = Vec::new();
    for (style, x, z) in [
        ("idle", 0., 0.),
        ("walk", 0., 1.6),
        ("run", 0., 4.),
        ("strafe-left", -2., 0.),
        ("strafe-right", 2., 0.),
        ("slow-walk", 0., 0.8),
        ("jog-left", -1., 2.2),
        ("jog-right", 1., 2.2),
        ("backward", 0., -1.),
        ("walk-left", -0.5, 1.2),
        ("walk-right", 0.5, 1.2),
        ("start", 0., 1.),
    ] {
        for variant in 41..44 {
            let name = format!("{style}_{variant}");
            let count = if style == "run" { 90 } else { 120 };
            // Periodic gait samples omit the duplicate endpoint. Starts are one-shots.
            clips.push(json!({"name":name,"frames":count,"looped":style!="start"}));
            classes[name] = json!(if style == "idle" { "idle" } else { "steady" });
            for i in 0..count {
                let phase = TAU * (i as f32 / 30. + (variant - 41) as f32 / 3.);
                let mut f = [0.; 24];
                for (j, t) in [0.2, 0.4, 0.6].into_iter().enumerate() {
                    f[4 * j..4 * j + 4].copy_from_slice(&[x * t, z * t, 0., 1.]);
                }
                for j in 0..2 {
                    let side = 2. * j as f32 - 1.;
                    let lift = (side * phase.sin()).max(0.);
                    f[12 + 3 * j..15 + 3 * j].copy_from_slice(&[
                        0.13 * side,
                        0.05 + 0.14 * lift,
                        0.22 * phase.cos() * side,
                    ]);
                    f[18 + 3 * j..21 + 3 * j].copy_from_slice(&[-x, 0., -z + lift]);
                }
                velocities.push(f[1]);
                append(&mut bytes, &f);
                pose(&mut bytes, phase, if style == "idle" { 0.04 } else { 1. });
            }
        }
    }
    fs::write(root.join("poses.bin"), bytes).unwrap();
    fs::write(
        root.join("bank.json"),
        json!({"version":1,"fps":30,"bones":BONES,"clips":clips}).to_string(),
    )
    .unwrap();
    // Exact split by projected forward travel. The other five axes are
    // orthogonal and conservatively bounded over the whole walking set.
    let mut order = (0..velocities.len()).collect::<Vec<_>>();
    order.sort_by(|&i, &j| velocities[i].total_cmp(&velocities[j]));
    let mid = order.len() / 2;
    let leaf = |first: usize, count: usize| {
        let mut low = [-1.; 6];
        let mut high = [2.; 6];
        low[1] = velocities[order[first]];
        high[1] = velocities[order[first + count - 1]];
        json!({"low":low,"high":high,"first":first,"count":count})
    };
    let nodes = [
        json!({"low":vec![-1.;6],"high":vec![2.;6],"first":1,"count":0}),
        leaf(0, mid),
        leaf(mid, order.len() - mid),
    ];
    let mut axes = [[0.; 24]; 6];
    for (i, row) in axes.iter_mut().enumerate() {
        row[i] = 1.;
    }
    fs::write(
        root.join("search.json"),
        json!({"tree":{"order":order,"gain":vec![1.;24],
        "mean":vec![0.;24],"axes":axes,"nodes":nodes}})
        .to_string(),
    )
    .unwrap();

    let tracks = root.join("traversal");
    fs::create_dir(&tracks).unwrap();
    let mut actions = json!({});
    for (name, height, width, speed) in [
        ("jump", 0., 0., 0.),
        ("dash", 0., 0., 0.),
        ("slide", 0., 0., 0.),
        ("vault", 0.8, 0.4, 3.1),
        ("vault_fast", 1., 0.53, 5.),
        ("mantle", 1.1, 2.3, 3.),
        ("mantle_high", 1.42, 3.6, 4.7),
    ] {
        let vault = name.starts_with("vault");
        let (kind, markers) = if vault {
            ("vault", [0.31, 0.65])
        } else {
            ("mantle", [0.27, 0.61])
        };
        let moving = height > 0.;
        let motion = if moving {
            json!({"kind":kind,"markers":markers,"rate":1.,"height":height,"thickness":width,
                "speed":speed,"contacts":[[0.1,0.24,0.45,0.61],null,[0.77,0.92,1.,1.04],null]})
        } else {
            Value::Null
        };
        actions[name] = json!({"motion":motion});
        let len = if vault { 22 } else { 32 };
        let mut track = Vec::new();
        for i in 0..=len {
            let t = i as f32 / len as f32;
            if moving {
                let y = if vault {
                    4.8 * height * t * (1. - t)
                } else {
                    height * (t / 0.6).min(1.)
                };
                append(&mut track, &[0., y, t * 2.4, 0.]);
            }
            pose(&mut track, t * TAU, 1.);
        }
        fs::write(tracks.join(format!("{name}.bin")), track).unwrap();
    }
    fs::write(
        root.join("character-profile.json"),
        json!({"clips":classes,"actions":actions}).to_string(),
    )
    .unwrap();
    dir
}

pub fn bank() -> MotionBank {
    MotionBank::load_from_dir(directory().path()).unwrap()
}
