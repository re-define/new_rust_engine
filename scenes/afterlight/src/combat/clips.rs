//! Procedural glowing plasma greatsword meshes and 30-fps 15-bone keyframe combat clips.

use engine_assets::{MeshAsset, MeshFlags};
use engine_uaf::{MotionBank, MotionPose};
use glam::{Quat, Vec2, Vec3};
// =============================================================================

#[derive(Default)]
struct MeshBuilder {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    idx: Vec<u32>,
}

impl MeshBuilder {
    fn push_quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3) {
        let n = (b - a).cross(c - a).normalize_or(Vec3::Y);
        let base = self.pos.len() as u32;
        for (i, p) in [a, b, c, d].into_iter().enumerate() {
            self.pos.push(p.to_array());
            self.nrm.push(n.to_array());
            self.uvs.push(match i {
                0 => [0.0, 0.0],
                1 => [1.0, 0.0],
                2 => [1.0, 1.0],
                _ => [0.0, 1.0],
            });
        }
        self.idx
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    fn push_box(&mut self, min: Vec3, max: Vec3) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        let v = Vec3::new;
        self.push_quad(v(x0, y0, z1), v(x1, y0, z1), v(x1, y1, z1), v(x0, y1, z1));
        self.push_quad(v(x1, y0, z0), v(x0, y0, z0), v(x0, y1, z0), v(x1, y1, z0));
        self.push_quad(v(x1, y0, z1), v(x1, y0, z0), v(x1, y1, z0), v(x1, y1, z1));
        self.push_quad(v(x0, y0, z0), v(x0, y0, z1), v(x0, y1, z1), v(x0, y1, z0));
        self.push_quad(v(x0, y1, z1), v(x1, y1, z1), v(x1, y1, z0), v(x0, y1, z0));
        self.push_quad(v(x0, y0, z0), v(x1, y0, z0), v(x1, y0, z1), v(x0, y0, z1));
    }

    fn finish(self, name: &str, bounds_radius: f32) -> MeshAsset {
        let mut mesh = MeshAsset {
            name: name.into(),
            positions: self.pos,
            normals: self.nrm,
            uvs: self.uvs,
            joints: Vec::new(),
            weights: Vec::new(),
            indices: self.idx,
            bounds_center: [0.0; 3],
            bounds_radius,
            flags: MeshFlags::DAG_ELIGIBLE,
            bake_surface: None,
        };
        mesh.compute_bounds();
        mesh.set_cpu_retention(engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload);
        mesh
    }
}

pub(super) fn build_sword_hilt_mesh() -> MeshAsset {
    let mut mb = MeshBuilder::default();
    // Grip handle along Z (-0.24 .. +0.06)
    mb.push_box(Vec3::new(-0.022, -0.022, -0.24), Vec3::new(0.022, 0.022, 0.06));
    // Pommel cap
    mb.push_box(Vec3::new(-0.032, -0.032, -0.28), Vec3::new(0.032, 0.032, -0.23));
    // Angular cyber crossguard
    mb.push_box(Vec3::new(-0.032, -0.13, 0.05), Vec3::new(0.032, 0.13, 0.12));
    // Dark metallic spine running partway up the blade
    mb.push_box(Vec3::new(-0.015, -0.028, 0.11), Vec3::new(0.015, 0.028, 0.95));
    mb.finish("CyberBlade_Hilt", 1.0)
}

pub(super) fn build_sword_blade_mesh(length: f32) -> MeshAsset {
    // Sleek diamond-section glowing plasma blade extending along +Z (0.11 .. length)
    let mut mb = MeshBuilder::default();
    let z0 = 0.11;
    let z_mid = length * 0.82;
    let z_tip = length;
    let hw = 0.020; // half thickness X
    let hh = 0.056; // half blade width Y
    let hh_mid = 0.044;

    let r0 = [
        Vec3::new(0.0, hh, z0),
        Vec3::new(hw, 0.0, z0),
        Vec3::new(0.0, -hh, z0),
        Vec3::new(-hw, 0.0, z0),
    ];
    let r1 = [
        Vec3::new(0.0, hh_mid, z_mid),
        Vec3::new(hw * 0.85, 0.0, z_mid),
        Vec3::new(0.0, -hh_mid, z_mid),
        Vec3::new(-hw * 0.85, 0.0, z_mid),
    ];
    let tip = Vec3::new(0.0, 0.012, z_tip);
    for i in 0..4 {
        let j = (i + 1) % 4;
        mb.push_quad(r0[i], r0[j], r1[j], r1[i]);
        // Tapered diamond tip triangle
        let a = r1[i];
        let b = r1[j];
        let n = (b - a).cross(tip - a).normalize_or(Vec3::Y);
        let base = mb.pos.len() as u32;
        for p in [a, b, tip] {
            mb.pos.push(p.to_array());
            mb.nrm.push(n.to_array());
            mb.uvs.push([0.5, 1.0]);
        }
        mb.idx.extend_from_slice(&[base, base + 1, base + 2]);
    }
    mb.finish("CyberBlade_Plasma", length)
}

// =============================================================================
// 2. Procedural 30-FPS 15-Bone Multi-Keyframe Combat Animation Synthesizer
// =============================================================================

#[derive(Clone, Copy)]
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

impl Default for BoneFrame {
    fn default() -> Self {
        Self {
            t: 0.0,
            hip_offset: Vec3::ZERO,
            pelvis: [0.0; 3],
            spine: [0.0; 3],
            head: [0.0; 3],
            upperarm_r: [0.0; 3],
            lowerarm_r: [0.0; 3],
            hand_r: [0.0; 3],
            upperarm_l: [0.0; 3],
            lowerarm_l: [0.0; 3],
            hand_l: [0.0; 3],
            thigh_r: [0.0; 3],
            calf_r: [0.0; 3],
            foot_r: [0.0; 3],
            thigh_l: [0.0; 3],
            calf_l: [0.0; 3],
            foot_l: [0.0; 3],
        }
    }
}

fn deg_quat([x, y, z]: [f32; 3]) -> Quat {
    // Yaw -> Pitch -> Roll in Pico's identity-aligned bone space (+Y up, +Z forward, +X left).
    Quat::from_rotation_y(y.to_radians())
        * Quat::from_rotation_x(x.to_radians())
        * Quat::from_rotation_z(z.to_radians())
}

fn smoothstep(t: f32) -> f32 {
    let u = t.clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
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
    let base_hip = bank.poses.first().map_or(Vec3::new(0.0, 0.65, 0.0), |p| p.hip);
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

pub(super) fn append_combat_clips(bank: &mut MotionBank) {
    // 1. Athletic Combat Stance (subtle breathing bob, looped)
    let st0 = stance_pose(0.0);
    let mut st1 = stance_pose(0.5);
    st1.hip_offset.y = -0.085;
    st1.spine[0] = 13.0;
    st1.upperarm_r[0] = -40.0;
    st1.upperarm_l[0] = -46.0;
    let st2 = stance_pose(1.0);
    let (poses, rots) = bake_combat_clip(bank, 1.4, &[st0, st1, st2], Vec2::ZERO);
    bank.append_procedural_clip("combat_stance", true, poses, &rots);

    // 2. Skill 1: Blazing Horizon Slash (wind-up right -> explosive 240° sweep left -> follow-through)
    let slash_keys = [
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
    ];
    let (poses, rots) = bake_combat_clip(bank, 1.75, &slash_keys, Vec2::ZERO);
    bank.append_procedural_clip("combat_slash", false, poses, &rots);

    // 3. Skill 2: Volt Dash-Blink & Rising Uppercut Slash
    let dash_keys = [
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
    ];
    let (poses, rots) = bake_combat_clip(bank, 1.9, &dash_keys, Vec2::new(0.0, 1.4));
    bank.append_procedural_clip("combat_dash", false, poses, &rots);

    // 4. Skill 3A: Arcane Nova Charge (feet planted wide, raising glowing blade & left palm skyward)
    let charge_keys = [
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
    ];
    let (poses, rots) = bake_combat_clip(bank, 1.4, &charge_keys, Vec2::ZERO);
    bank.append_procedural_clip("combat_charge", false, poses, &rots);

    // 5. Skill 3B: Airborne Leap & Overhead Orbital Ground Slam!
    let slam_keys = [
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
    ];
    let (poses, rots) = bake_combat_clip(bank, 1.55, &slam_keys, Vec2::ZERO);
    bank.append_procedural_clip("combat_slam", false, poses, &rots);

    // 6. Skill 4: Twin-Spiral 360° Tornado Slash (2 full continuous pelvis revolutions!)
    let mut spiral_keys = Vec::new();
    let steps = 12;
    for s in 0..=steps {
        let u = s as f32 / steps as f32;
        let spin_deg = u * 720.0; // Two full explosive 360° revolutions!
        let lift = (u * std::f32::consts::PI).sin() * 0.28;
        let arm_wave = (u * std::f32::consts::TAU * 2.0).sin() * 18.0;
        spiral_keys.push(BoneFrame {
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
        });
    }
    let (poses, rots) = bake_combat_clip(bank, 2.0, &spiral_keys, Vec2::ZERO);
    bank.append_procedural_clip("combat_spiral", false, poses, &rots);

    // 7. Rival Guard / Parry Stance
    let guard_keys = [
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
    ];
    let (poses, rots) = bake_combat_clip(bank, 1.5, &guard_keys, Vec2::ZERO);
    bank.append_procedural_clip("combat_guard", true, poses, &rots);

    // 8. Rival Impact Stagger / Knockback Recovery
    let stagger_keys = [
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
    ];
    let (poses, rots) = bake_combat_clip(bank, 1.15, &stagger_keys, Vec2::ZERO);
    bank.append_procedural_clip("combat_stagger", false, poses, &rots);
}

// =============================================================================
// 3. Choreographed Hero & Rival Agent Behaviors + Niagara VFX Director System
// =============================================================================
