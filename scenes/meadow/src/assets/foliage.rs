//! Overgrown tree canopy (bare branches + 3-stage unified-normal leaf clusters),
//! unified-normal bushes, painterly multi-blade grass tufts, and wildflowers.

use super::MeshAcc;
use crate::det_rand;
use engine_sim::authoring::MeshAsset;
use glam::{Quat, Vec3};
use std::f32::consts::{FRAC_PI_2, TAU};

#[derive(Clone, Copy)]
struct LeafScatterSpec {
    u_scale: f32,
    u_bias: f32,
    rad_min: f32,
    rad_span: f32,
    y_squash: f32,
    card_min: f32,
    card_span: f32,
    tilt_span: f32,
}

fn sample_dome_leaf_cluster(
    seed: &mut u32,
    dome_center: Vec3,
    dome_radius: f32,
    spec: LeafScatterSpec,
) -> (Vec3, f32, Quat) {
    let u = det_rand(seed) * spec.u_scale + spec.u_bias;
    let th = det_rand(seed) * TAU;
    let sr = (1.0 - u * u).max(0.0).sqrt();
    let dir = Vec3::new(sr * th.cos(), u, sr * th.sin());
    let rad = dome_radius * (spec.rad_min + spec.rad_span * det_rand(seed).cbrt());
    let pos = dome_center + dir * Vec3::new(rad, rad * spec.y_squash, rad);
    let card_sz = spec.card_min + det_rand(seed) * spec.card_span;
    let rot = Quat::from_euler(
        glam::EulerRot::YXZ,
        det_rand(seed) * TAU,
        (det_rand(seed) - 0.5) * spec.tilt_span,
        (det_rand(seed) - 0.5) * spec.tilt_span,
    );
    (pos, card_sz, rot)
}

/// Twisted wooden branches erupting up and left out of the Diving Bell's upper breach.
/// Stays visible across all seasons — reads as dramatic snow-dusted bare branches in Winter!
pub fn build_canopy_branches_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let mut seed = 0x517C_C1B7_u32;

    let trunks = [
        (
            Vec3::new(-1.0, 3.7, 0.1),
            Vec3::new(-3.2, 6.2, -0.4),
            0.22,
            0.06,
        ),
        (
            Vec3::new(-1.2, 3.8, 0.4),
            Vec3::new(-4.1, 5.5, 0.8),
            0.19,
            0.05,
        ),
        (
            Vec3::new(-0.7, 4.1, -0.3),
            Vec3::new(-2.4, 7.6, -0.9),
            0.20,
            0.045,
        ),
        (
            Vec3::new(-0.4, 4.2, 0.2),
            Vec3::new(-1.5, 7.2, 0.6),
            0.17,
            0.04,
        ),
        (
            Vec3::new(-1.4, 3.6, -0.2),
            Vec3::new(-3.8, 4.6, -1.3),
            0.16,
            0.04,
        ),
        (
            Vec3::new(-0.9, 4.0, 0.5),
            Vec3::new(-2.8, 6.8, 1.2),
            0.16,
            0.04,
        ),
        (
            Vec3::new(-0.2, 4.3, 0.0),
            Vec3::new(-0.5, 6.5, -0.2),
            0.14,
            0.035,
        ),
    ];

    for (p0, p2, r0, r2) in trunks {
        let mid = p0.lerp(p2, 0.5) + Vec3::new(-0.35, 0.35, (det_rand(&mut seed) - 0.5) * 0.4);
        let r1 = (r0 + r2) * 0.52;
        acc.push_cylinder(p0, mid, r0, r1, 6);
        acc.push_cylinder(mid, p2, r1, r2, 6);

        for k in 0..4 {
            let t = 0.42 + (k as f32) * 0.18;
            let start = if t < 0.5 {
                p0.lerp(mid, t * 2.0)
            } else {
                mid.lerp(p2, (t - 0.5) * 2.0)
            };
            let ang = det_rand(&mut seed) * TAU;
            let len = 0.95 + det_rand(&mut seed) * 1.15;
            let twig_dir = Vec3::new(
                ang.cos() * 0.65 - 0.45,
                0.55 + det_rand(&mut seed) * 0.45,
                ang.sin() * 0.65,
            )
            .normalize();
            let end = start + twig_dir * len;
            acc.push_cylinder(start, end, r1 * 0.55, 0.015, 5);
            let sub_start = start.lerp(end, 0.55);
            let sub_end = sub_start
                + (twig_dir + Vec3::new(-0.3, 0.4, (det_rand(&mut seed) - 0.5) * 0.8)).normalize()
                    * (len * 0.52);
            acc.push_cylinder(sub_start, sub_end, 0.032, 0.010, 4);
        }
    }
    acc.finish("Meadow_Canopy_Branches")
}

/// Push a stylized crossed-quad painterly leaf cluster card whose vertex normals are
/// **analytically transferred from its enclosing smooth dome proxy** (`normalize(pos - dome_center)`),
/// with full `[0..1, 0..1]` UVs driving our organic scalloped leaf-cluster SDF alpha cutout!
fn push_unified_normal_leaf_cluster(
    acc: &mut MeshAcc,
    center: Vec3,
    dome_center: Vec3,
    card_size: f32,
    rot: Quat,
) {
    for plane in 0..2 {
        let local_rot = rot * Quat::from_rotation_y(plane as f32 * FRAC_PI_2 + 0.35);
        let rx = local_rot * Vec3::X * card_size;
        let ry = local_rot * Vec3::Y * (card_size * 0.94);
        let pts = [
            center - rx - ry,
            center + rx - ry,
            center + rx + ry,
            center - rx + ry,
        ];
        let norms = pts.map(|p| {
            let rel = p - dome_center;
            (rel / rel.length().max(0.05) + Vec3::new(0.0, 0.22, 0.0)).normalize()
        });
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        acc.push_tri(
            [pts[0], pts[1], pts[2]],
            [norms[0], norms[1], norms[2]],
            [uvs[0], uvs[1], uvs[2]],
        );
        acc.push_tri(
            [pts[0], pts[2], pts[3]],
            [norms[0], norms[2], norms[3]],
            [uvs[0], uvs[2], uvs[3]],
        );
    }
}

/// Build the 3 progressive seasonal leaf-shedding stages (`[Stage0_Core, Stage1_Mid, Stage2_Outer]`)
/// for the Diving Bell's overgrown crown canopy.
pub fn build_canopy_leaf_stages() -> [MeshAsset; 3] {
    const CANOPY_SPEC: LeafScatterSpec = LeafScatterSpec {
        u_scale: 2.0,
        u_bias: -1.0,
        rad_min: 0.35,
        rad_span: 0.65,
        y_squash: 0.88,
        card_min: 0.52,
        card_span: 0.32,
        tilt_span: 1.4,
    };

    let mut stages = [MeshAcc::default(), MeshAcc::default(), MeshAcc::default()];
    let mut seed = 0xA1B2_C3D4_u32;

    let domes: [(Vec3, f32, usize); 7] = [
        (Vec3::new(-2.1, 5.2, 0.1), 1.65, 95),
        (Vec3::new(-3.2, 6.2, -0.3), 1.55, 90),
        (Vec3::new(-3.9, 5.1, 0.5), 1.35, 75),
        (Vec3::new(-2.4, 7.3, -0.7), 1.40, 80),
        (Vec3::new(-1.3, 6.4, 0.4), 1.30, 72),
        (Vec3::new(-3.4, 4.4, -1.0), 1.25, 65),
        (Vec3::new(-0.9, 4.9, 0.8), 1.15, 58),
    ];

    for (dome_c, dome_r, count) in domes {
        for i in 0..count {
            let (pos, card_sz, rot) =
                sample_dome_leaf_cluster(&mut seed, dome_c, dome_r, CANOPY_SPEC);
            let stage_idx = match i % 10 {
                0..=2 => 0,
                3..=5 => 1,
                _ => 2,
            };
            push_unified_normal_leaf_cluster(&mut stages[stage_idx], pos, dome_c, card_sz, rot);
        }
    }

    let [s0, s1, s2] = stages;
    [
        s0.finish("Meadow_CanopyLeaves_Stage0"),
        s1.finish("Meadow_CanopyLeaves_Stage1"),
        s2.finish("Meadow_CanopyLeaves_Stage2"),
    ]
}

/// Fluffy unified-normal stylized meadow bush (2 seasonal leaf stages + bare winter twigs).
pub fn build_stylized_bush_meshes() -> (MeshAsset, MeshAsset, MeshAsset) {
    const BUSH_SPEC: LeafScatterSpec = LeafScatterSpec {
        u_scale: 1.4,
        u_bias: -0.4,
        rad_min: 0.38,
        rad_span: 0.62,
        y_squash: 0.80,
        card_min: 0.38,
        card_span: 0.22,
        tilt_span: 1.3,
    };

    let mut twigs = MeshAcc::default();
    let mut stage0 = MeshAcc::default();
    let mut stage1 = MeshAcc::default();
    let mut seed = 0x7733_9911_u32;

    for i in 0..9 {
        let a = (i as f32 / 9.0) * TAU + det_rand(&mut seed) * 0.4;
        let p0 = Vec3::new(a.cos() * 0.12, 0.0, a.sin() * 0.12);
        let p1 = Vec3::new(
            a.cos() * (0.65 + det_rand(&mut seed) * 0.35),
            0.72 + det_rand(&mut seed) * 0.45,
            a.sin() * (0.65 + det_rand(&mut seed) * 0.35),
        );
        twigs.push_cylinder(p0, p1, 0.035, 0.012, 4);
    }

    let lobes: [(Vec3, f32, usize); 3] = [
        (Vec3::new(0.0, 0.65, 0.0), 0.92, 48),
        (Vec3::new(0.55, 0.50, 0.25), 0.68, 32),
        (Vec3::new(-0.52, 0.52, -0.22), 0.72, 32),
    ];
    for (c, r, cnt) in lobes {
        for i in 0..cnt {
            let (pos, card_sz, rot) = sample_dome_leaf_cluster(&mut seed, c, r, BUSH_SPEC);
            let dst = if i.is_multiple_of(2) {
                &mut stage0
            } else {
                &mut stage1
            };
            push_unified_normal_leaf_cluster(dst, pos, c, card_sz, rot);
        }
    }

    (
        twigs.finish("Meadow_Bush_Twigs"),
        stage0.finish("Meadow_Bush_Stage0"),
        stage1.finish("Meadow_Bush_Stage1"),
    )
}

/// Graceful arched multi-blade velvety painterly grass tuft (`9` fine tapered blades per tuft)
/// with upward-blended smooth normals so grass melts into rolling terrain lighting seamlessly!
pub fn build_grass_tuft_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let mut seed = 0x2026_1225_u32;

    for i in 0..9 {
        let ang = (i as f32 / 9.0) * TAU + (det_rand(&mut seed) - 0.5) * 0.5;
        let radial = Vec3::new(ang.cos(), 0.0, ang.sin());
        let side = Vec3::new(-ang.sin(), 0.0, ang.cos());
        let offset = radial * (0.04 + det_rand(&mut seed) * 0.22);
        let h = 0.22 + det_rand(&mut seed) * 0.18;
        let bend = 0.09 + det_rand(&mut seed) * 0.12;
        let hw = 0.036 + det_rand(&mut seed) * 0.018;

        let p0l = offset - side * hw;
        let p0r = offset + side * hw;
        let p1l = offset + radial * (bend * 0.38) + Vec3::Y * (h * 0.52) - side * (hw * 0.68);
        let p1r = offset + radial * (bend * 0.38) + Vec3::Y * (h * 0.52) + side * (hw * 0.68);
        let tip = offset + radial * bend + Vec3::Y * h;

        let n_base = (Vec3::Y + radial * 0.10).normalize();
        let n_mid = (Vec3::Y + radial * 0.18).normalize();
        let n_tip = (Vec3::Y + radial * 0.25).normalize();

        acc.push_tri(
            [p0l, p0r, p1r],
            [n_base, n_base, n_mid],
            [[0.58, 0.0], [0.58, 0.0], [0.84, 0.55]],
        );
        acc.push_tri(
            [p0l, p1r, p1l],
            [n_base, n_mid, n_mid],
            [[0.58, 0.0], [0.84, 0.55], [0.84, 0.55]],
        );
        acc.push_tri(
            [p1l, p1r, tip],
            [n_mid, n_mid, n_tip],
            [[0.84, 0.55], [0.84, 0.55], [1.0, 1.0]],
        );
    }
    acc.finish("Meadow_GrassTuft")
}

/// Delicate tiny wildflower cluster (3 small blossoms per tuft for blue & yellow summer flowers).
pub fn build_wildflower_cluster_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let offsets = [
        (Vec3::new(0.0, 0.30, 0.0), 0.055),
        (Vec3::new(0.14, 0.24, 0.09), 0.045),
        (Vec3::new(-0.11, 0.27, -0.08), 0.048),
    ];
    for (c, r) in offsets {
        for p in 0..4 {
            let a = (p as f32 / 4.0) * TAU + 0.3;
            let d = Vec3::new(a.cos(), 0.2, a.sin()).normalize();
            let s = Vec3::new(-a.sin(), 0.0, a.cos()) * (r * 0.55);
            let tip = c + d * r;
            acc.push_tri(
                [c - s, c + s, tip],
                [Vec3::Y; 3],
                [[1.0, 0.9], [1.0, 0.9], [1.0, 1.0]],
            );
        }
    }
    acc.finish("Meadow_WildflowerCluster")
}
