//! Procedural 30-fps 15-bone multi-keyframe combat animation synthesizer.

use engine_sim::authoring::{MotionBank, MotionPose, smoothstep};
use glam::{Quat, Vec2, Vec3};

#[derive(Clone, Copy, Default)]
struct BoneFrame {
    /// Time in `[0.0, 1.0]` normalized over the clip.
    t: f32,
    /// Relative hip displacement in meters (e.g. crouch `-0.12`, airborne leap `+0.70`).
    hip_offset: Vec3,
    /// Euler angles in degrees `(pitch_x, yaw_y, roll_z)` per semantic bone.
    pelvis: [f32; 3],
    spine: [f32; 3],
    head: [f32; 3],
    upperarm_r: [f32; 3],
    lowerarm_r: [f32; 3],
    hand_r: [f32; 3],
    upperarm_l: [f32; 3],
    lowerarm_l: [f32; 3],
    hand_l: [f32; 3],
    thigh_r: [f32; 3],
    calf_r: [f32; 3],
    foot_r: [f32; 3],
    thigh_l: [f32; 3],
    calf_l: [f32; 3],
    foot_l: [f32; 3],
}

fn deg_quat([x, y, z]: [f32; 3]) -> Quat {
    // Yaw -> Pitch -> Roll in Pico's identity-aligned bone space (+Y up, +Z forward, +X left).
    Quat::from_rotation_y(y.to_radians())
        * Quat::from_rotation_x(x.to_radians())
        * Quat::from_rotation_z(z.to_radians())
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn bake_combat_clip(
    bank: &MotionBank,
    duration_s: f32,
    keys: &[BoneFrame],
    ground_vel: Vec2,
) -> (Vec<MotionPose>, Vec<Quat>) {
    let base_hip = bank
        .poses
        .first()
        .map_or(Vec3::new(0.0, 0.65, 0.0), |p| p.hip);
    let n_bones = bank.bone_names.len();
    let idx = |name: &str| bank.bank_bone_index(name);
    let b_pelvis = idx("pelvis");
    let b_spine = idx("spine");
    let b_head = idx("head");
    let b_ua_r = idx("upperarm_r");
    let b_la_r = idx("lowerarm_r");
    let b_hd_r = idx("hand_r");
    let b_ua_l = idx("upperarm_l");
    let b_la_l = idx("lowerarm_l");
    let b_hd_l = idx("hand_l");
    let b_th_r = idx("thigh_r");
    let b_cf_r = idx("calf_r");
    let b_ft_r = idx("foot_r");
    let b_th_l = idx("thigh_l");
    let b_cf_l = idx("calf_l");
    let b_ft_l = idx("foot_l");

    let frames = ((duration_s * bank.fps).round() as usize).max(4);
    let mut out = Vec::with_capacity(frames);
    let mut out_rots = Vec::with_capacity(frames * n_bones);
    for f in 0..frames {
        let u = f as f32 / (frames - 1).max(1) as f32;
        let seg = keys
            .windows(2)
            .position(|w| u <= w[1].t)
            .unwrap_or(keys.len().saturating_sub(2));
        let ka = keys[seg];
        let kb = keys[(seg + 1).min(keys.len() - 1)];
        let span = (kb.t - ka.t).max(1e-4);
        let alpha = smoothstep((u - ka.t) / span);

        let rot_start = out_rots.len();
        out_rots.resize(rot_start + n_bones, Quat::IDENTITY);
        let rots = &mut out_rots[rot_start..rot_start + n_bones];
        let mut set = |opt: Option<usize>, a: [f32; 3], b: [f32; 3]| {
            if let Some(bi) = opt {
                rots[bi] = deg_quat(lerp3(a, b, alpha));
            }
        };
        set(b_pelvis, ka.pelvis, kb.pelvis);
        set(b_spine, ka.spine, kb.spine);
        set(b_head, ka.head, kb.head);
        set(b_ua_r, ka.upperarm_r, kb.upperarm_r);
        set(b_la_r, ka.lowerarm_r, kb.lowerarm_r);
        set(b_hd_r, ka.hand_r, kb.hand_r);
        set(b_ua_l, ka.upperarm_l, kb.upperarm_l);
        set(b_la_l, ka.lowerarm_l, kb.lowerarm_l);
        set(b_hd_l, ka.hand_l, kb.hand_l);
        set(b_th_r, ka.thigh_r, kb.thigh_r);
        set(b_cf_r, ka.calf_r, kb.calf_r);
        set(b_ft_r, ka.foot_r, kb.foot_r);
        set(b_th_l, ka.thigh_l, kb.thigh_l);
        set(b_cf_l, ka.calf_l, kb.calf_l);
        set(b_ft_l, ka.foot_l, kb.foot_l);

        let hip_off = ka.hip_offset.lerp(kb.hip_offset, alpha);
        out.push(MotionPose {
            features: [0.0; 24],
            feet: [0.0; 12],
            planted: [hip_off.y < 0.08, hip_off.y < 0.08],
            heading: 0.0,
            hip: base_hip + hip_off,
            ground_velocity: ground_vel,
        });
    }
    (out, out_rots)
}

fn append_clip(
    bank: &mut MotionBank,
    name: &str,
    looping: bool,
    duration_s: f32,
    keys: &[BoneFrame],
    ground_vel: Vec2,
) {
    let (poses, rots) = bake_combat_clip(bank, duration_s, keys, ground_vel);
    bank.append_procedural_clip(name, looping, poses, &rots);
}

fn stance_pose(t: f32) -> BoneFrame {
    BoneFrame {
        t,
        hip_offset: Vec3::new(0.0, -0.05, 0.0),
        pelvis: [6.0, -18.0, 0.0],
        spine: [10.0, 12.0, 0.0],
        head: [-6.0, 6.0, 0.0],
        upperarm_r: [-36.0, -15.0, -22.0],
        lowerarm_r: [-58.0, 10.0, 12.0],
        hand_r: [-12.0, 0.0, -10.0],
        upperarm_l: [-42.0, 18.0, 20.0],
        lowerarm_l: [-65.0, -15.0, -10.0],
        hand_l: [0.0, 0.0, 0.0],
        thigh_r: [24.0, -10.0, -8.0],
        calf_r: [28.0, 0.0, 0.0],
        foot_r: [-18.0, 0.0, 0.0],
        thigh_l: [-28.0, 10.0, 8.0],
        calf_l: [32.0, 0.0, 0.0],
        foot_l: [-8.0, 0.0, 0.0],
    }
}

fn stance_keys() -> [BoneFrame; 3] {
    let st0 = stance_pose(0.0);
    let mut st1 = stance_pose(0.5);
    st1.hip_offset.y = -0.085;
    st1.spine[0] = 13.0;
    st1.upperarm_r[0] = -40.0;
    st1.upperarm_l[0] = -46.0;
    [st0, st1, stance_pose(1.0)]
}

fn slash_keys() -> [BoneFrame; 5] {
    [
        stance_pose(0.0),
        BoneFrame {
            t: 0.24, // Deep wind-up coiled right
            hip_offset: Vec3::new(-0.08, -0.14, -0.05),
            pelvis: [12.0, -45.0, 0.0],
            spine: [16.0, -48.0, -8.0],
            head: [-10.0, 68.0, 0.0],
            upperarm_r: [-68.0, -55.0, -78.0],
            lowerarm_r: [-28.0, 0.0, 0.0],
            hand_r: [-18.0, -25.0, -20.0],
            upperarm_l: [-55.0, 32.0, 26.0],
            lowerarm_l: [-72.0, 0.0, 0.0],
            thigh_r: [32.0, -18.0, -12.0],
            calf_r: [46.0, 0.0, 0.0],
            thigh_l: [-38.0, 14.0, 10.0],
            calf_l: [42.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.44, // Mid-slash explosive horizontal sweep across front!
            hip_offset: Vec3::new(0.02, -0.11, 0.14),
            pelvis: [14.0, 18.0, 0.0],
            spine: [20.0, 32.0, 6.0],
            head: [-14.0, -30.0, 0.0],
            upperarm_r: [-88.0, 10.0, 15.0],
            lowerarm_r: [-12.0, 0.0, 0.0],
            hand_r: [-10.0, 12.0, 18.0],
            upperarm_l: [22.0, 25.0, 48.0],
            lowerarm_l: [-40.0, 0.0, 0.0],
            thigh_r: [35.0, 0.0, -10.0],
            calf_r: [30.0, 0.0, 0.0],
            thigh_l: [-48.0, 8.0, 8.0],
            calf_l: [44.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.64, // Full follow-through twisted far left
            hip_offset: Vec3::new(0.06, -0.10, 0.16),
            pelvis: [10.0, 46.0, 0.0],
            spine: [16.0, 58.0, 10.0],
            head: [-10.0, -76.0, 0.0],
            upperarm_r: [-76.0, 58.0, 66.0],
            lowerarm_r: [-35.0, 0.0, 0.0],
            hand_r: [-12.0, 25.0, 28.0],
            upperarm_l: [36.0, 10.0, 52.0],
            lowerarm_l: [-38.0, 0.0, 0.0],
            thigh_r: [36.0, 12.0, -8.0],
            calf_r: [28.0, 0.0, 0.0],
            thigh_l: [-42.0, 16.0, 10.0],
            calf_l: [42.0, 0.0, 0.0],
            ..Default::default()
        },
        stance_pose(1.0),
    ]
}

fn dash_keys() -> [BoneFrame; 5] {
    [
        stance_pose(0.0),
        BoneFrame {
            t: 0.22, // Athletic lightning-sprint coil
            hip_offset: Vec3::new(0.0, -0.12, -0.04),
            pelvis: [14.0, -22.0, 0.0],
            spine: [18.0, -18.0, 0.0],
            head: [-22.0, 26.0, 0.0],
            upperarm_r: [30.0, -24.0, -34.0],
            lowerarm_r: [-30.0, 0.0, 0.0],
            hand_r: [-20.0, 0.0, 0.0],
            upperarm_l: [-58.0, 16.0, 18.0],
            lowerarm_l: [-72.0, 0.0, 0.0],
            thigh_r: [32.0, -10.0, -8.0],
            calf_r: [54.0, 0.0, 0.0],
            thigh_l: [-44.0, 10.0, 8.0],
            calf_l: [58.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.48, // Explosive dash forward lunge, blade trailing low-back
            hip_offset: Vec3::new(0.0, -0.10, 0.16),
            pelvis: [16.0, -14.0, 0.0],
            spine: [18.0, -12.0, 0.0],
            head: [-24.0, 18.0, 0.0],
            upperarm_r: [44.0, -18.0, -40.0],
            lowerarm_r: [-18.0, 0.0, 0.0],
            hand_r: [-22.0, 0.0, 0.0],
            upperarm_l: [-68.0, 10.0, 18.0],
            lowerarm_l: [-55.0, 0.0, 0.0],
            thigh_r: [42.0, 0.0, -6.0],
            calf_r: [30.0, 0.0, 0.0],
            thigh_l: [-44.0, 0.0, 6.0],
            calf_l: [40.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.72, // Rising diagonal volt slash skyward!
            hip_offset: Vec3::new(0.0, 0.08, 0.12),
            pelvis: [-8.0, 36.0, 0.0],
            spine: [-14.0, 40.0, 10.0],
            head: [8.0, -55.0, 0.0],
            upperarm_r: [-148.0, 26.0, 28.0],
            lowerarm_r: [-16.0, 0.0, 0.0],
            hand_r: [-15.0, 10.0, 0.0],
            upperarm_l: [32.0, 12.0, 44.0],
            lowerarm_l: [-42.0, 0.0, 0.0],
            thigh_r: [18.0, 0.0, -8.0],
            calf_r: [18.0, 0.0, 0.0],
            thigh_l: [-24.0, 0.0, 8.0],
            calf_l: [22.0, 0.0, 0.0],
            ..Default::default()
        },
        stance_pose(1.0),
    ]
}

fn charge_keys() -> [BoneFrame; 4] {
    [
        stance_pose(0.0),
        BoneFrame {
            t: 0.35,
            hip_offset: Vec3::new(0.0, -0.10, 0.0),
            pelvis: [4.0, 0.0, 0.0],
            spine: [-12.0, 0.0, 0.0],
            head: [-16.0, 0.0, 0.0],
            upperarm_r: [-158.0, -8.0, -14.0],
            lowerarm_r: [-18.0, 0.0, 0.0],
            hand_r: [-35.0, 0.0, 0.0],
            upperarm_l: [-135.0, 15.0, 28.0],
            lowerarm_l: [-32.0, 0.0, 0.0],
            thigh_r: [-12.0, -14.0, -16.0],
            calf_r: [24.0, 0.0, 0.0],
            thigh_l: [-12.0, 14.0, 16.0],
            calf_l: [24.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.85,
            hip_offset: Vec3::new(0.0, -0.13, 0.0),
            pelvis: [6.0, 0.0, 0.0],
            spine: [-18.0, 0.0, 0.0],
            head: [-22.0, 0.0, 0.0],
            upperarm_r: [-168.0, 0.0, -8.0],
            lowerarm_r: [-12.0, 0.0, 0.0],
            hand_r: [-42.0, 0.0, 0.0],
            upperarm_l: [-148.0, 12.0, 34.0],
            lowerarm_l: [-22.0, 0.0, 0.0],
            thigh_r: [-16.0, -16.0, -18.0],
            calf_r: [32.0, 0.0, 0.0],
            thigh_l: [-16.0, 16.0, 18.0],
            calf_l: [32.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 1.0,
            hip_offset: Vec3::new(0.0, -0.16, 0.0),
            pelvis: [8.0, 0.0, 0.0],
            spine: [-16.0, 0.0, 0.0],
            head: [-18.0, 0.0, 0.0],
            upperarm_r: [-170.0, 0.0, -6.0],
            lowerarm_r: [-14.0, 0.0, 0.0],
            hand_r: [-40.0, 0.0, 0.0],
            upperarm_l: [-145.0, 10.0, 30.0],
            lowerarm_l: [-28.0, 0.0, 0.0],
            thigh_r: [-20.0, -14.0, -16.0],
            calf_r: [42.0, 0.0, 0.0],
            thigh_l: [-20.0, 14.0, 16.0],
            calf_l: [42.0, 0.0, 0.0],
            ..Default::default()
        },
    ]
}

fn slam_keys() -> [BoneFrame; 5] {
    [
        BoneFrame {
            t: 0.0,
            hip_offset: Vec3::new(0.0, -0.16, 0.0),
            pelvis: [10.0, 0.0, 0.0],
            spine: [-14.0, 0.0, 0.0],
            upperarm_r: [-168.0, 0.0, -8.0],
            lowerarm_r: [-18.0, 0.0, 0.0],
            hand_r: [-35.0, 0.0, 0.0],
            upperarm_l: [-142.0, 10.0, 26.0],
            lowerarm_l: [-30.0, 0.0, 0.0],
            thigh_r: [-22.0, 0.0, -14.0],
            calf_r: [44.0, 0.0, 0.0],
            thigh_l: [-22.0, 0.0, 14.0],
            calf_l: [44.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.24, // Airborne apex! Blade cocked high behind head!
            hip_offset: Vec3::new(0.0, 0.72, 0.12),
            pelvis: [-12.0, 0.0, 0.0],
            spine: [-24.0, -12.0, 0.0],
            head: [16.0, 8.0, 0.0],
            upperarm_r: [-175.0, -10.0, -10.0],
            lowerarm_r: [-42.0, 0.0, 0.0],
            hand_r: [-22.0, 0.0, 0.0],
            upperarm_l: [-155.0, 15.0, 22.0],
            lowerarm_l: [-48.0, 0.0, 0.0],
            thigh_r: [-52.0, 0.0, -12.0],
            calf_r: [86.0, 0.0, 0.0],
            thigh_l: [-36.0, 0.0, 12.0],
            calf_l: [72.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.42, // IMPACT! Blade crashes straight down into the wet asphalt!
            hip_offset: Vec3::new(0.0, -0.22, 0.24),
            pelvis: [34.0, 10.0, 0.0],
            spine: [36.0, 12.0, 0.0],
            head: [-26.0, -12.0, 0.0],
            upperarm_r: [-46.0, 10.0, 8.0],
            lowerarm_r: [-10.0, 0.0, 0.0],
            hand_r: [48.0, 0.0, 0.0],
            upperarm_l: [32.0, 18.0, 44.0],
            lowerarm_l: [-34.0, 0.0, 0.0],
            thigh_r: [38.0, -8.0, -14.0],
            calf_r: [68.0, 0.0, 0.0],
            thigh_l: [-64.0, 8.0, 12.0],
            calf_l: [78.0, 0.0, 0.0],
            ..Default::default()
        },
        BoneFrame {
            t: 0.72, // Hold dramatic superhero impact crouch as shockwaves ripple outward
            hip_offset: Vec3::new(0.0, -0.20, 0.24),
            pelvis: [30.0, 8.0, 0.0],
            spine: [32.0, 10.0, 0.0],
            head: [-28.0, -10.0, 0.0],
            upperarm_r: [-44.0, 8.0, 6.0],
            lowerarm_r: [-12.0, 0.0, 0.0],
            hand_r: [44.0, 0.0, 0.0],
            upperarm_l: [28.0, 16.0, 38.0],
            lowerarm_l: [-36.0, 0.0, 0.0],
            thigh_r: [36.0, -8.0, -14.0],
            calf_r: [64.0, 0.0, 0.0],
            thigh_l: [-60.0, 8.0, 12.0],
            calf_l: [74.0, 0.0, 0.0],
            ..Default::default()
        },
        stance_pose(1.0),
    ]
}

fn spiral_keys() -> Vec<BoneFrame> {
    let steps = 12;
    (0..=steps)
        .map(|s| {
            let u = s as f32 / steps as f32;
            let spin_deg = u * 720.0; // Two full explosive 360° revolutions!
            let lift = (u * std::f32::consts::PI).sin() * 0.28;
            let arm_wave = (u * std::f32::consts::TAU * 2.0).sin() * 18.0;
            BoneFrame {
                t: u,
                hip_offset: Vec3::new(0.0, -0.06 + lift, 0.0),
                pelvis: [10.0, spin_deg, 0.0],
                spine: [14.0, 26.0, 8.0],
                head: [-10.0, -18.0, 0.0],
                upperarm_r: [-86.0 + arm_wave, 15.0, -42.0],
                lowerarm_r: [-14.0, 0.0, 0.0],
                hand_r: [-8.0, 0.0, 14.0],
                upperarm_l: [-76.0 - arm_wave, -15.0, 56.0],
                lowerarm_l: [-24.0, 0.0, 0.0],
                thigh_r: [-22.0, 0.0, -18.0],
                calf_r: [46.0, 0.0, 0.0],
                thigh_l: [18.0, 0.0, 18.0],
                calf_l: [38.0, 0.0, 0.0],
                ..Default::default()
            }
        })
        .collect()
}

fn guard_keys() -> [BoneFrame; 3] {
    [
        stance_pose(0.0),
        BoneFrame {
            t: 0.35,
            hip_offset: Vec3::new(0.0, -0.10, -0.04),
            pelvis: [12.0, 24.0, 0.0],
            spine: [14.0, 22.0, 0.0],
            head: [-10.0, -34.0, 0.0],
            upperarm_r: [-78.0, 32.0, 28.0],
            lowerarm_r: [-68.0, 15.0, 18.0],
            hand_r: [-18.0, 20.0, 35.0],
            upperarm_l: [-68.0, -24.0, -14.0],
            lowerarm_l: [-62.0, 0.0, 0.0],
            thigh_r: [28.0, 0.0, -10.0],
            calf_r: [42.0, 0.0, 0.0],
            thigh_l: [-38.0, 0.0, 10.0],
            calf_l: [48.0, 0.0, 0.0],
            ..Default::default()
        },
        stance_pose(1.0),
    ]
}

fn stagger_keys() -> [BoneFrame; 3] {
    [
        stance_pose(0.0),
        BoneFrame {
            t: 0.25,
            hip_offset: Vec3::new(0.0, -0.12, -0.25),
            pelvis: [-18.0, -14.0, 0.0],
            spine: [-26.0, -16.0, -10.0],
            head: [-18.0, 22.0, 0.0],
            upperarm_r: [-22.0, -38.0, -68.0],
            lowerarm_r: [-35.0, 0.0, 0.0],
            upperarm_l: [-30.0, 34.0, 62.0],
            lowerarm_l: [-42.0, 0.0, 0.0],
            thigh_r: [-28.0, 0.0, -12.0],
            calf_r: [36.0, 0.0, 0.0],
            thigh_l: [22.0, 0.0, 12.0],
            calf_l: [32.0, 0.0, 0.0],
            ..Default::default()
        },
        stance_pose(1.0),
    ]
}

pub(super) fn append_combat_clips(bank: &mut MotionBank) {
    // 1. Athletic Combat Stance (subtle breathing bob, looped)
    append_clip(bank, "combat_stance", true, 1.4, &stance_keys(), Vec2::ZERO);
    // 2. Skill 1: Blazing Horizon Slash (wind-up right -> 240° sweep left -> follow-through)
    append_clip(bank, "combat_slash", false, 1.75, &slash_keys(), Vec2::ZERO);
    // 3. Skill 2: Volt Dash-Blink & Rising Uppercut Slash
    append_clip(
        bank,
        "combat_dash",
        false,
        1.9,
        &dash_keys(),
        Vec2::new(0.0, 1.4),
    );
    // 4. Skill 3A: Arcane Nova Charge (feet planted wide, raising glowing blade & left palm skyward)
    append_clip(
        bank,
        "combat_charge",
        false,
        1.4,
        &charge_keys(),
        Vec2::ZERO,
    );
    // 5. Skill 3B: Airborne Leap & Overhead Orbital Ground Slam
    append_clip(bank, "combat_slam", false, 1.55, &slam_keys(), Vec2::ZERO);
    // 6. Skill 4: Twin-Spiral 360° Tornado Slash (2 full continuous pelvis revolutions)
    append_clip(
        bank,
        "combat_spiral",
        false,
        2.0,
        &spiral_keys(),
        Vec2::ZERO,
    );
    // 7. Rival Guard / Parry Stance
    append_clip(bank, "combat_guard", true, 1.5, &guard_keys(), Vec2::ZERO);
    // 8. Rival Impact Stagger / Knockback Recovery
    append_clip(
        bank,
        "combat_stagger",
        false,
        1.15,
        &stagger_keys(),
        Vec2::ZERO,
    );
}
