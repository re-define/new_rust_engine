//! Hero Combat Animation & UE6 Niagara Skill VFX Showcase (`--scene combat`).
//!
//! Demonstrates:
//! - Procedural 30-fps 15-bone keyframe combat animations appended directly into a real UAF `MotionBank`
//!   (evaluated by `UafInstance` + `InertializationTrait` + `FullBodyRig` + `BoneSocketAttachment`).
//! - Procedural glowing Plasma Greatswords attached to `hand_r` via `BoneSocketAttachment`.
//! - UE6 Niagara `VfxWorld` + `VfxDataChannel` driving 4 distinct multi-emitter combat skills:
//!   1. Blazing Horizon Slash (Fire blade ribbon + flying crescent wave + bouncing sparks + orange light)
//!   2. Volt Dash-Blink & Lightning Chain (Mover dash + cyan ribbon + crackling multi-branch lightning)
//!   3. Arcane Nova Charge & Orbital Ground Slam (Rotating 5.4m ground sigil + Vortex/Attractor motes +
//!      airborne leap slam + triple shockwaves + vertical pillar + 420 bouncing sparks + volumetric dust)
//!   4. Twin-Spiral Ultimate Finisher (360° dual-helix fire + plasma ribbons + rising GPU vortex spiral).

use super::{Inventory, library};
use anyhow::{Context, Result};
use engine_assets::{MaterialAsset, MeshAsset, MeshFlags, ShadingModel};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags as T};
use engine_mover::{MoverComponent, MoverInputCmd};
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::{
    AgentPart, NpcAgent,
    runtime::{AgentBehavior, AgentMotion, AgentUpdate},
    scene::SceneBuilder,
};
use engine_uaf::{MotionBank, MotionPose, TraitStack, UafInstance};
use engine_vfx::{
    VfxAttachedRibbon, VfxBurstEvent, VfxLightningEvent, VfxRibbonStyle, VfxSystemId, VfxWorld,
    presets,
};
use engine_world::{BoneSocketAttachment, DrawDistance, EntitySpawnDesc, Phase, SkinComponent};
use glam::{DVec3, Quat, Vec2, Vec3};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Arena center on Port Meridian's rain-slicked asphalt avenue directly in front of `东岸商会 SAFFRON`.
pub(super) const ARENA_CENTER: DVec3 = DVec3::new(0.5, 0.0, -70.0);
const HERO_START: DVec3 = DVec3::new(0.5, 0.0, -71.8);
const RIVAL_START: DVec3 = DVec3::new(0.5, 0.0, -67.8);
const CYCLE_SECONDS: f64 = 12.0;

// =============================================================================
// 1. Procedural Glowing Cyber-Katana / Plasma Greatsword Meshes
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
            flags: MeshFlags::NONE,
            bake_surface: None,
        };
        mesh.compute_bounds();
        mesh.set_cpu_retention(engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload);
        mesh
    }
}

fn build_sword_hilt_mesh() -> MeshAsset {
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

fn build_sword_blade_mesh(length: f32) -> MeshAsset {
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

fn append_combat_clips(bank: &mut MotionBank) {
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

struct SharedClock {
    start_s: AtomicU64,
}

impl SharedClock {
    fn new() -> Self {
        Self {
            start_s: AtomicU64::new(u64::MAX),
        }
    }

    fn cycle_time(&self, game_s: f64) -> (f64, u32) {
        let bits = game_s.to_bits();
        let _ = self.start_s.compare_exchange(
            u64::MAX,
            bits,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        let t0 = f64::from_bits(self.start_s.load(Ordering::Acquire));
        let elapsed = (game_s - t0).max(0.0);
        let cycle = (elapsed / CYCLE_SECONDS).floor() as u32;
        (elapsed % CYCLE_SECONDS, cycle)
    }
}

struct CombatHeroBehavior {
    clock: Arc<SharedClock>,
    home: DVec3,
    rival_pos: DVec3,
}

impl AgentBehavior for CombatHeroBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let (t, _) = self.clock.cycle_time(agent.time.game_end_s);
        let pos = agent.mover.state.position;
        let to_rival = (self.rival_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let face_dir = to_rival.normalize_or(Vec3::Z);

        // Compute desired clip & arena movement across the 4 choreographed combat acts!
        let (clip, desired_pos, speed) = if t < 0.45 {
            ("combat_stance", self.home, 2.5)
        } else if t < 2.25 {
            // Act 1: Blazing Horizon Slash (step forward slightly on slash)
            let target = if t > 0.85 {
                self.home + DVec3::new(0.0, 0.0, 0.55)
            } else {
                self.home
            };
            ("combat_slash", target, 2.8)
        } else if t < 2.80 {
            ("combat_stance", self.home + DVec3::new(0.0, 0.0, 0.35), 2.5)
        } else if t < 4.75 {
            // Act 2: Volt Dash-Blink forward!
            let target = if t >= 3.45 {
                self.home + DVec3::new(0.0, 0.0, 2.25)
            } else {
                self.home
            };
            ("combat_dash", target, 6.8)
        } else if t < 5.60 {
            // Reposition cleanly to center for Arcane Nova!
            ("combat_stance", ARENA_CENTER + DVec3::new(0.0, 0.0, -0.4), 3.6)
        } else if t < 7.05 {
            // Act 3A: Arcane Nova Charge
            ("combat_charge", ARENA_CENTER + DVec3::new(0.0, 0.0, -0.4), 2.5)
        } else if t < 8.65 {
            // Act 3B: Airborne Leap & Ground Slam forward!
            let target = if t >= 7.25 {
                ARENA_CENTER + DVec3::new(0.0, 0.0, 0.35)
            } else {
                ARENA_CENTER + DVec3::new(0.0, 0.0, -0.4)
            };
            ("combat_slam", target, 3.8)
        } else if t < 8.85 {
            ("combat_stance", ARENA_CENTER, 3.0)
        } else if t < 10.90 {
            // Act 4: Twin-Spiral 360° Ultimate Finisher!
            ("combat_spiral", ARENA_CENTER, 3.0)
        } else {
            // Heroic recovery & reset cleanly toward start
            ("combat_stance", self.home, 2.6)
        };

        let delta = (desired_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let dist = delta.length();
        let move_intent = if dist > 0.12 {
            delta / dist * (dist / 0.45).clamp(0.25, 1.0)
        } else {
            Vec3::ZERO
        };

        AgentMotion {
            input: MoverInputCmd {
                move_intent,
                look_dir: face_dir,
                ..Default::default()
            },
            speeds: Some((speed, speed)),
            // Natural speed 0.0 keeps UAF playback at exact 1:1 authored timing!
            clip: Some((clip, 0.0)),
            ..Default::default()
        }
    }
}

struct CombatRivalBehavior {
    clock: Arc<SharedClock>,
    home: DVec3,
    hero_home: DVec3,
}

impl AgentBehavior for CombatRivalBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let (t, _) = self.clock.cycle_time(agent.time.game_end_s);
        let pos = agent.mover.state.position;
        let to_hero = (self.hero_home - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let face_dir = to_hero.normalize_or(Vec3::NEG_Z);

        let (clip, desired_pos, speed) = if (1.05..2.05).contains(&t) {
            ("combat_guard", self.home + DVec3::new(0.0, 0.0, 0.25), 2.5)
        } else if (4.00..5.10).contains(&t) {
            ("combat_stagger", self.home + DVec3::new(0.0, 0.0, 0.85), 3.4)
        } else if (7.52..8.65).contains(&t) {
            ("combat_stagger", self.home + DVec3::new(0.0, 0.0, 1.15), 4.0)
        } else if (9.30..10.60).contains(&t) {
            ("combat_guard", self.home + DVec3::new(0.0, 0.0, 0.55), 2.6)
        } else {
            ("combat_guard", self.home, 2.4)
        };

        let delta = (desired_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let dist = delta.length();
        let move_intent = if dist > 0.14 {
            delta / dist * (dist / 0.45).clamp(0.25, 1.0)
        } else {
            Vec3::ZERO
        };

        AgentMotion {
            input: MoverInputCmd {
                move_intent,
                look_dir: face_dir,
                ..Default::default()
            },
            speeds: Some((speed, speed)),
            clip: Some((clip, 0.0)),
            ..Default::default()
        }
    }
}

/// ECS Director System driving UE6 Niagara `VfxDataChannel` bursts, weapon blade ribbons,
/// crackling lightning chains, and orbiting hero combat presentation!
struct CombatVfxDirector {
    clock: Arc<SharedClock>,
    hero_entity: EntityId,
    rival_entity: EntityId,
    hero_sword_entity: EntityId,
    rival_sword_entity: EntityId,
    vfx_slash: VfxSystemId,
    vfx_volt: VfxSystemId,
    vfx_charge: VfxSystemId,
    vfx_slam: VfxSystemId,
    vfx_spiral: VfxSystemId,
    last_cycle: u32,
    fired_mask: u32,
    last_lightning_t: f64,
    was_hero_ribbon_active: bool,
    was_spiral_ribbon_active: bool,
}

impl CombatVfxDirector {
    fn tick(&mut self, world: &mut engine_world::World, game_s: f64) {
        let (t, cycle) = self.clock.cycle_time(game_s);
        if cycle != self.last_cycle {
            self.last_cycle = cycle;
            self.fired_mask = 0;
            self.last_lightning_t = -1.0;
        }

        let hero_pos = world.world_position(self.hero_entity).unwrap_or(HERO_START);
        let hero_rot = world
            .get_row(self.hero_entity)
            .map_or(Quat::IDENTITY, |r| r.transform.rot());
        let rival_pos = world
            .world_position(self.rival_entity)
            .unwrap_or(RIVAL_START);
        let hero_sword_pos = world
            .world_position(self.hero_sword_entity)
            .unwrap_or(hero_pos + DVec3::new(0.0, 1.1, 0.6));

        let Some(vfx) = world.resource_mut::<VfxWorld>() else {
            return;
        };

        let mut should_fire = |bit: u32, cond: bool| -> bool {
            if cond && (self.fired_mask & (1u32 << bit)) == 0 {
                self.fired_mask |= 1u32 << bit;
                true
            } else {
                false
            }
        };

        // ---- ACT 1 (0.45..2.25s): Blazing Horizon Slash ----
        if should_fire(0, t >= 1.02) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slash,
                position: hero_pos + DVec3::new(0.0, 0.05, 0.35),
                rotation: hero_rot,
                scale: 1.15,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(1, t >= 1.28) {
            // Parry spark burst on rival's guard!
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: rival_pos + DVec3::new(0.0, 0.25, -0.35),
                rotation: Quat::IDENTITY,
                scale: 0.72,
                color_tint: [1.2, 0.65, 0.25],
            });
        }

        // ---- ACT 2 (2.80..5.60s): Volt Dash-Blink & Lightning Chain ----
        if should_fire(2, t >= 3.50) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: hero_pos,
                rotation: hero_rot,
                scale: 1.05,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(3, t >= 4.02) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: hero_pos.lerp(rival_pos, 0.65),
                rotation: hero_rot,
                scale: 1.25,
                color_tint: [0.9, 1.05, 1.2],
            });
        }

        // Crackling lightning arcs during electric dash charge & impact!
        if (3.10..4.70).contains(&t) && (t - self.last_lightning_t >= 0.08 || self.last_lightning_t < 0.0) {
            self.last_lightning_t = t;
            let seed = ((t * 1000.0) as u32).wrapping_mul(2654435761);
            // Main hero-blade -> rival chain lightning
            vfx.channel.publish_lightning(VfxLightningEvent {
                start: hero_sword_pos + DVec3::new(0.0, 0.15, 0.0),
                end: rival_pos + DVec3::new(0.0, 1.05, 0.0),
                color_hdr: [4.0, 15.0, 28.0, 1.0],
                width: 0.20,
                jitter_m: 0.42,
                segments: 12,
                lifetime_s: 0.14,
                seed,
            });
            // Secondary fork to wet asphalt ground
            vfx.channel.publish_lightning(VfxLightningEvent {
                start: hero_pos + DVec3::new(0.0, 1.25, 0.0),
                end: hero_pos + DVec3::new(((seed & 255) as f64 / 128.0 - 1.0) * 2.2, 0.05, 1.4),
                color_hdr: [3.0, 11.0, 24.0, 1.0],
                width: 0.12,
                jitter_m: 0.28,
                segments: 8,
                lifetime_s: 0.12,
                seed: seed ^ 0x517cc1b7,
            });
        }

        // ---- ACT 3 (5.60..8.80s): Arcane Nova Charge & Orbital Ground Slam ----
        if should_fire(4, t >= 5.65) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_charge,
                position: DVec3::new(hero_pos.x, 0.0, hero_pos.z),
                rotation: Quat::IDENTITY,
                scale: 1.05,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(5, t >= 7.62) {
            let impact = DVec3::new(hero_pos.x, 0.0, hero_pos.z + 0.55);
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slam,
                position: impact,
                rotation: Quat::IDENTITY,
                scale: 1.12,
                color_tint: [1.0, 1.0, 1.0],
            });
            // 6 radial golden-cyan shockwave lightning arcs exploding outward across the wet plaza!
            for k in 0..6u32 {
                let ang = (k as f64 / 6.0) * std::f64::consts::TAU + 0.25;
                let end = impact + DVec3::new(ang.cos() * 4.4, 0.12, ang.sin() * 4.4);
                vfx.channel.publish_lightning(VfxLightningEvent {
                    start: impact + DVec3::new(0.0, 0.85, 0.0),
                    end,
                    color_hdr: [14.0, 16.0, 26.0, 1.0],
                    width: 0.18,
                    jitter_m: 0.36,
                    segments: 10,
                    lifetime_s: 0.26,
                    seed: 9001 + k * 97,
                });
            }
        }

        // ---- ACT 4 (8.80..12.0s): Twin-Spiral Ultimate Finisher ----
        if should_fire(6, t >= 8.90) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_spiral,
                position: DVec3::new(hero_pos.x, 0.0, hero_pos.z),
                rotation: Quat::IDENTITY,
                scale: 1.08,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(7, t >= 10.25) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slash,
                position: hero_pos + DVec3::new(0.0, 0.10, 0.45),
                rotation: hero_rot,
                scale: 1.25,
                color_tint: [1.1, 0.75, 1.15],
            });
            vfx.channel.publish_lightning(VfxLightningEvent {
                start: hero_pos + DVec3::new(0.0, 1.4, 0.0),
                end: rival_pos + DVec3::new(0.0, 1.1, 0.0),
                color_hdr: [20.0, 10.0, 4.0, 1.0],
                width: 0.22,
                jitter_m: 0.45,
                segments: 12,
                lifetime_s: 0.24,
                seed: 7777,
            });
        }

        // ---- Continuous Dual-Edge Weapon Blade Ribbons (zero-lag post-socket sampling!) ----
        let (hero_ribbon_active, hero_ribbon_col, hero_ribbon_age) = if (0.76..1.62).contains(&t) {
            (true, [11.0, 2.2, 0.16, 0.92], 0.34) // Act 1: Molten Crimson-Orange Fire Arc
        } else if (3.35..4.55).contains(&t) {
            (true, [0.35, 5.2, 16.0, 0.92], 0.32) // Act 2: Electric Sapphire-Cyan Volt Arc
        } else if (7.05..7.90).contains(&t) {
            (true, [11.0, 7.2, 1.0, 0.92], 0.34) // Act 3: Solar Gold Orbital Slam Arc
        } else if (8.85..10.95).contains(&t) {
            (true, [12.0, 2.0, 0.22, 0.92], 0.38) // Act 4: Blazing Fire Helix
        } else {
            (false, [0.0; 4], 0.25)
        };
        if hero_ribbon_active && !self.was_hero_ribbon_active {
            vfx.break_ribbon(101);
        }
        self.was_hero_ribbon_active = hero_ribbon_active;
        vfx.set_attached_ribbon(VfxAttachedRibbon {
            trail_id: 101,
            entity: self.hero_sword_entity,
            local_base: Vec3::new(0.0, 0.0, 0.45),
            local_tip: Vec3::new(0.0, 0.0, 1.88),
            color_hdr: hero_ribbon_col,
            max_age_s: hero_ribbon_age,
            style: VfxRibbonStyle::BladeSlash,
            noise_erosion: 0.68,
            core_boost: 1.35,
            active: hero_ribbon_active,
        });

        // Rival's crisp cyan-violet guard trail only during active parry motion
        let rival_ribbon_active = (1.18..1.65).contains(&t) || (9.45..10.25).contains(&t);
        vfx.set_attached_ribbon(VfxAttachedRibbon {
            trail_id: 102,
            entity: self.rival_sword_entity,
            local_base: Vec3::new(0.0, 0.0, 0.42),
            local_tip: Vec3::new(0.0, 0.0, 1.70),
            color_hdr: [0.6, 5.2, 15.0, 0.80],
            max_age_s: 0.24,
            style: VfxRibbonStyle::BladeSlash,
            noise_erosion: 0.65,
            core_boost: 1.25,
            active: rival_ribbon_active,
        });

        // Act 4 Counter-Orbiting Electric Violet-Cyan Dragon Energy Ribbon (paired with Hero's fire blade!)
        let spiral_active = (8.90..10.85).contains(&t);
        if spiral_active && !self.was_spiral_ribbon_active {
            vfx.break_ribbon(103);
        }
        self.was_spiral_ribbon_active = spiral_active;
        if spiral_active {
            let phase = (t - 8.90) as f32;
            let ang = -phase * 8.2; // Counter-rotates against hero's blade!
            let y_base = 0.45 + (phase * 1.1).sin().abs() * 0.9;
            let r_in = 1.25;
            let r_out = 2.15;
            let base = hero_pos + DVec3::new((ang.cos() * r_in) as f64, y_base as f64, (ang.sin() * r_in) as f64);
            let tip = hero_pos + DVec3::new((ang.cos() * r_out) as f64, (y_base + 0.55) as f64, (ang.sin() * r_out) as f64);
            vfx.push_ribbon_sample(
                103,
                base,
                tip,
                [2.4, 5.2, 16.0, 0.90],
                0.38,
                VfxRibbonStyle::BladeSlash,
                0.62,
                1.35,
            );
        }
    }
}

// =============================================================================
// 4. Scene Installer (Called by `afterlight-combat` builder)
// =============================================================================

struct WarriorSpec<'a> {
    name: &'a str,
    rig_id: AssetId,
    home: DVec3,
    yaw: Quat,
    scale: f32,
    armor_albedo: [f32; 4],
    blade_emissive: [f32; 3],
    blade_len: f32,
    hand_joint_idx: u16,
}

fn spawn_combat_warrior(
    builder: &mut SceneBuilder,
    model: &library::Model,
    spec: WarriorSpec<'_>,
    info: &mut Inventory,
) -> Result<(EntityId, EntityId)> {
    let WarriorSpec {
        name,
        rig_id,
        home,
        yaw,
        scale,
        armor_albedo,
        blade_emissive,
        blade_len,
        hand_joint_idx,
    } = spec;
    let assets = builder.assets();
    let draw = DrawDistance::new(160.0, 260.0).unwrap();

    // Clone & tint paintable armor material for distinct cyber-warrior look
    let mut owner = None;
    for part in &model.parts {
        let mat_id = if part.paintable {
            let base = assets
                .get(AssetHandle::<MaterialAsset>::new(part.material))
                .context("missing warrior base material")?;
            let mut m = (*base).clone();
            let mat_name = format!("{name}_Armor");
            m.name = mat_name.clone();
            m.base_color = armor_albedo;
            m.metallic = 0.78;
            m.roughness = 0.28;
            assets.insert_named(&mat_name, m).id
        } else {
            part.material
        };
        let row = EntitySpawnDesc {
            name: name.to_owned(),
            world_position: home,
            rotation: yaw,
            scale: Vec3::splat(scale),
            mesh: part.mesh,
            material: mat_id,
            skeleton: rig_id,
            tags: part.tags | T::MOVABLE | T::PERSISTENT,
            bounds_radius: 1.5 * scale,
            ..Default::default()
        };
        info.record(&row, part.triangles);
        let world = builder.world();
        let id = world.spawn(row)?;
        world.insert_component(id, draw);
        if let Some(parent) = owner {
            world.insert_bundle(
                id,
                (
                    AgentPart(parent),
                    SkinComponent {
                        pose_source: parent,
                    },
                ),
            );
        } else {
            owner = Some(id);
        }
    }
    let warrior = owner.context("empty warrior mesh")?;

    // Build & attach glowing Plasma Greatsword to `hand_r` via UE6-style `BoneSocketAttachment`!
    let hilt_mesh = assets.insert_named(&format!("{name}_HiltMesh"), build_sword_hilt_mesh());
    let blade_mesh = assets.insert_named(
        &format!("{name}_BladeMesh"),
        build_sword_blade_mesh(blade_len),
    );
    let hilt_mat = assets.insert_named(
        &format!("{name}_HiltMat"),
        MaterialAsset {
            name: format!("{name}_HiltMat"),
            shading: ShadingModel::PBR,
            base_color: [0.06, 0.07, 0.09, 1.0],
            metallic: 0.92,
            roughness: 0.24,
            ..Default::default()
        },
    );
    let blade_mat = assets.insert_named(
        &format!("{name}_BladeMat"),
        MaterialAsset {
            name: format!("{name}_BladeMat"),
            shading: ShadingModel::EMITTER,
            base_color: [1.0, 1.0, 1.0, 1.0],
            emissive: blade_emissive,
            roughness: 0.15,
            ..Default::default()
        },
    );

    let socket = BoneSocketAttachment {
        parent: warrior,
        bone_index: hand_joint_idx,
        local_transform: glam::Mat4::from_translation(Vec3::new(0.0, -0.04, 0.04)),
    };

    let world = builder.world();
    let sword_blade = world.spawn(EntitySpawnDesc {
        name: format!("{name}_PlasmaBlade"),
        world_position: home + DVec3::Y * 1.0,
        rotation: yaw,
        scale: Vec3::splat(scale),
        mesh: blade_mesh.id,
        material: blade_mat.id,
        tags: T::VISIBLE | T::TRADITIONAL_MESH | T::MOVABLE | T::PERSISTENT,
        bounds_radius: blade_len * scale,
        ..Default::default()
    })?;
    world.insert_component(sword_blade, draw);
    world.insert_component(sword_blade, socket);

    let sword_hilt = world.spawn(EntitySpawnDesc {
        name: format!("{name}_SwordHilt"),
        world_position: home + DVec3::Y * 1.0,
        rotation: yaw,
        scale: Vec3::splat(scale),
        mesh: hilt_mesh.id,
        material: hilt_mat.id,
        tags: T::VISIBLE | T::TRADITIONAL_MESH | T::CAST_SHADOW | T::MOVABLE | T::PERSISTENT,
        bounds_radius: 1.0 * scale,
        ..Default::default()
    })?;
    world.insert_component(sword_hilt, draw);
    world.insert_component(sword_hilt, socket);

    Ok((warrior, sword_blade))
}

pub(super) fn install(
    builder: &mut SceneBuilder,
    root: &Path,
    library: &library::Library,
    info: &mut Inventory,
) -> Result<()> {
    // Ground static collider across the entire avenue (`y = 0.0`) so Movers stay rock-solid.
    let ground_ent = builder.world().spawn(EntitySpawnDesc {
        name: "CombatArenaAsphalt".into(),
        world_position: DVec3::new(ARENA_CENTER.x, -0.25, ARENA_CENTER.z),
        tags: T::PERSISTENT | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity: ground_ent,
        position: DVec3::new(ARENA_CENTER.x, -0.25, ARENA_CENTER.z),
        rotation: Quat::IDENTITY,
        kind: BodyKind::Static,
        shape: engine_assets::ColliderShape::Box {
            half_extents: [120.0, 0.25, 120.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.85,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });

    let model = library.get("Pico").context("missing Pico model")?;
    let rig = model.rig.context("missing Pico armature")?;
    let mut bank = MotionBank::load_from_dir(&root.join("dispatch"))?;
    append_combat_clips(&mut bank);
    let hand_r_idx = builder
        .assets()
        .get(rig)
        .and_then(|sk| sk.joint_names.iter().position(|n| n == "hand_r"))
        .unwrap_or(8) as u16;
    let bank = Arc::new(bank);
    builder.set_locomotion_for_skeleton(rig, Arc::clone(&bank), TraitStack::default());

    let clock = Arc::new(SharedClock::new());

    // 1. Spawn Hero Cyber-Blademaster (Crimson-Gold Armor + Molten Gold/Orange Plasma Blade)
    let (hero_ent, hero_sword) = spawn_combat_warrior(
        builder,
        model,
        WarriorSpec {
            name: "HeroBlademaster",
            rig_id: rig.id,
            home: HERO_START,
            yaw: Quat::IDENTITY,
            scale: 1.22,
            armor_albedo: [0.72, 0.09, 0.14, 1.0],
            blade_emissive: [12.0, 3.0, 0.35],
            blade_len: 1.55,
            hand_joint_idx: hand_r_idx,
        },
        info,
    )?;
    let mut hero_mover = MoverComponent::new(hero_ent, HERO_START, Quat::IDENTITY);
    hero_mover.capsule_radius = 0.36;
    hero_mover.capsule_half_height = 0.50;
    builder.add_agent(NpcAgent {
        entity: hero_ent,
        mover: hero_mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(hero_ent, bank.bone_names.len(), 0.0, false),
        warp_targets: Vec::new(),
        behavior: Box::new(CombatHeroBehavior {
            clock: Arc::clone(&clock),
            home: HERO_START,
            rival_pos: RIVAL_START,
        }),
    });

    // 2. Spawn Rival Neon Guardian (Cobalt Armor + Electric Cyan Plasma Blade)
    let rival_yaw = Quat::from_rotation_y(std::f32::consts::PI);
    let (rival_ent, rival_sword) = spawn_combat_warrior(
        builder,
        model,
        WarriorSpec {
            name: "RivalGuardian",
            rig_id: rig.id,
            home: RIVAL_START,
            yaw: rival_yaw,
            scale: 1.20,
            armor_albedo: [0.08, 0.38, 0.82, 1.0],
            blade_emissive: [0.8, 6.8, 16.0],
            blade_len: 1.42,
            hand_joint_idx: hand_r_idx,
        },
        info,
    )?;
    let mut rival_mover = MoverComponent::new(rival_ent, RIVAL_START, rival_yaw);
    rival_mover.capsule_radius = 0.36;
    rival_mover.capsule_half_height = 0.50;
    builder.add_agent(NpcAgent {
        entity: rival_ent,
        mover: rival_mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(rival_ent, bank.bone_names.len(), 0.0, false),
        warp_targets: Vec::new(),
        behavior: Box::new(CombatRivalBehavior {
            clock: Arc::clone(&clock),
            home: RIVAL_START,
            hero_home: HERO_START,
        }),
    });

    // 3. Register UE6 Niagara VFX System presets in `VfxWorld` resource
    let mut vfx = VfxWorld::new();
    let vfx_slash = vfx.register_system(presets::blazing_slash_impact(0.0));
    let vfx_volt = vfx.register_system(presets::volt_dash_burst(0.0));
    let vfx_charge = vfx.register_system(presets::arcane_charge_aura());
    let vfx_slam = vfx.register_system(presets::arcane_nova_slam(0.0));
    let vfx_spiral = vfx.register_system(presets::twin_spiral_vortex(0.0));
    builder.world().insert_resource(vfx);

    // 4. Register Combat VFX Director in ECS `Phase::LateTransform` (right after `BoneSockets`,
    //    so post-socket blade world transforms are already live!)
    let mut director = CombatVfxDirector {
        clock,
        hero_entity: hero_ent,
        rival_entity: rival_ent,
        hero_sword_entity: hero_sword,
        rival_sword_entity: rival_sword,
        vfx_slash,
        vfx_volt,
        vfx_charge,
        vfx_slam,
        vfx_spiral,
        last_cycle: u32::MAX,
        fired_mask: 0,
        last_lightning_t: -1.0,
        was_hero_ribbon_active: false,
        was_spiral_ribbon_active: false,
    };
    let sys_id = builder.systems().add(move |world, ctx, _cmds| {
        director.tick(world, ctx.time.game_end_s);
    });
    builder.systems().set_name(sys_id, "CombatVfxDirector");
    builder.systems().set_phase(sys_id, Phase::LateTransform);

    Ok(())
}
