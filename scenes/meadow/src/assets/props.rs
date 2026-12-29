//! Narrative storytelling props: clothesline, garments, signs, fences, boulders, snowman, and gun case.

use super::MeshAcc;
use crate::det_rand;
use engine_sim::authoring::{MeshAsset, MeshFlags};
use glam::Vec3;
use std::f32::consts::{PI, TAU};

pub(crate) fn clothesline_point(pole_top: Vec3, anchor: Vec3, t: f32) -> Vec3 {
    let sag = 4.0 * t * (1.0 - t) * 0.42;
    pole_top.lerp(anchor, t) - Vec3::Y * sag
}

/// Tilted wooden clothesline pole + catenary rope connecting left meadow to Diving Bell collar.
pub fn build_clothesline_pole_and_rope_mesh(pole_top: Vec3, anchor: Vec3) -> MeshAsset {
    let mut acc = MeshAcc::default();
    acc.push_cylinder(Vec3::new(0.0, -0.3, 0.0), pole_top, 0.075, 0.055, 6);
    acc.push_cylinder(
        pole_top - Vec3::new(0.0, 0.14, 0.24),
        pole_top + Vec3::new(0.0, -0.10, 0.24),
        0.028,
        0.028,
        5,
    );
    let segs = 12u32;
    let rope_pt = |t| clothesline_point(pole_top, anchor, t);
    for i in 0..segs {
        let t0 = i as f32 / segs as f32;
        let t1 = (i + 1) as f32 / segs as f32;
        acc.push_cylinder(rope_pt(t0), rope_pt(t1), 0.018, 0.018, 5);
    }
    acc.finish("Meadow_Clothesline")
}

/// Hanging stylized T-shirt / garment mesh (origin at top shoulder clips so it pivots smoothly in wind!).
pub fn build_garment_mesh(is_pants: bool) -> MeshAsset {
    let mut acc = MeshAcc::default();
    if is_pants {
        acc.push_box(Vec3::new(-0.22, -0.30, -0.03), Vec3::new(0.22, 0.0, 0.03));
        acc.push_box(
            Vec3::new(-0.21, -0.82, -0.025),
            Vec3::new(-0.03, -0.28, 0.025),
        );
        acc.push_box(
            Vec3::new(0.03, -0.82, -0.025),
            Vec3::new(0.21, -0.28, 0.025),
        );
    } else {
        acc.push_box(Vec3::new(-0.24, -0.68, -0.03), Vec3::new(0.24, 0.0, 0.03));
        acc.push_box(
            Vec3::new(-0.46, -0.26, -0.025),
            Vec3::new(-0.22, -0.02, 0.025),
        );
        acc.push_box(
            Vec3::new(0.22, -0.26, -0.025),
            Vec3::new(0.46, -0.02, 0.025),
        );
    }
    acc.finish(if is_pants {
        "Meadow_Garment_Pants"
    } else {
        "Meadow_Garment_Shirt"
    })
}

/// Flat double-sided sign plate (used for both the yellow `!` warning triangle & red circle sign).
pub fn build_sign_plate_mesh(size: f32) -> MeshAsset {
    let mut acc = MeshAcc::default();
    let h = size * 0.5;
    acc.push_quad(
        Vec3::new(-h, -h, 0.015),
        Vec3::new(h, -h, 0.015),
        Vec3::new(h, h, 0.015),
        Vec3::new(-h, h, 0.015),
        [0.0, 1.0],
        [1.0, 0.0],
    );
    acc.push_quad(
        Vec3::new(h, -h, -0.015),
        Vec3::new(-h, -h, -0.015),
        Vec3::new(-h, h, -0.015),
        Vec3::new(h, h, -0.015),
        [0.0, 1.0],
        [1.0, 0.0],
    );
    acc.finish("Meadow_SignPlate")
}

/// Tilted weathered steel signpost mounting both foreground warning signs.
pub fn build_sign_post_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    acc.push_cylinder(
        Vec3::new(0.0, -0.4, 0.0),
        Vec3::new(0.0, 2.35, 0.0),
        0.048,
        0.042,
        8,
    );
    acc.finish("Meadow_SignPost")
}

/// Bent weathered chain-link wire fence segment (separate pipe frame + alpha-cutout wire mesh).
pub fn build_fence_segment_meshes(width: f32, height: f32) -> (MeshAsset, MeshAsset) {
    let mut frame = MeshAcc::default();
    let hw = width * 0.5;
    frame.push_cylinder(
        Vec3::new(-hw, -0.35, 0.0),
        Vec3::new(-hw, height, 0.0),
        0.042,
        0.038,
        6,
    );
    frame.push_cylinder(
        Vec3::new(0.0, -0.35, 0.0),
        Vec3::new(0.0, height - 0.06, 0.05),
        0.036,
        0.034,
        6,
    );
    frame.push_cylinder(
        Vec3::new(hw, -0.35, 0.0),
        Vec3::new(hw, height - 0.14, 0.0),
        0.042,
        0.038,
        6,
    );
    frame.push_cylinder(
        Vec3::new(-hw, height - 0.04, 0.0),
        Vec3::new(0.0, height - 0.10, 0.05),
        0.032,
        0.032,
        6,
    );
    frame.push_cylinder(
        Vec3::new(0.0, height - 0.10, 0.05),
        Vec3::new(hw, height - 0.18, 0.0),
        0.032,
        0.032,
        6,
    );
    frame.push_cylinder(
        Vec3::new(-hw, 0.12, 0.0),
        Vec3::new(hw, 0.08, 0.0),
        0.028,
        0.028,
        6,
    );

    let mut wire = MeshAcc::default();
    wire.push_quad(
        Vec3::new(-hw, 0.10, 0.0),
        Vec3::new(0.0, 0.09, 0.04),
        Vec3::new(0.0, height - 0.10, 0.05),
        Vec3::new(-hw, height - 0.04, 0.0),
        [0.0, 0.0],
        [width * 0.55, height * 0.9],
    );
    wire.push_quad(
        Vec3::new(0.0, 0.09, 0.04),
        Vec3::new(hw, 0.08, 0.0),
        Vec3::new(hw, height - 0.18, 0.0),
        Vec3::new(0.0, height - 0.10, 0.05),
        [0.0, 0.0],
        [width * 0.55, height * 0.9],
    );
    (
        frame.finish("Meadow_FenceFrame"),
        wire.finish("Meadow_FenceWire"),
    )
}

/// Watertight smooth-normal stylized boulder (`DAG_ELIGIBLE`) built for crack-free
/// UE6 Nanite Tessellation (Phong/PN silhouette smoothing + heightmap micro-relief displacement).
pub(crate) fn build_stylized_boulder_mesh(seed_in: u32) -> MeshAsset {
    let rings = 6u32;
    let segs = 10u32;
    let stride = segs + 1;
    let vert_count = ((rings + 1) * stride) as usize;
    let mut grid = vec![Vec3::ZERO; vert_count];

    for r in 0..=rings {
        let vr = r as f32 / rings as f32;
        let phi = vr * PI;
        let sp = phi.sin();
        let cp = phi.cos();
        for s in 0..=segs {
            let s_wrap = s % segs;
            let key_s = if r == 0 || r == rings { 0 } else { s_wrap };
            let th = s_wrap as f32 / segs as f32 * TAU;
            let mut local_seed = seed_in ^ (r * 73856093) ^ (key_s * 19349663);
            let jitter = 0.74 + det_rand(&mut local_seed) * 0.50;
            let mut p = Vec3::new(sp * th.cos(), cp * 0.85, sp * th.sin()) * jitter;
            if p.y < -0.25 {
                p.y = -0.25 + (p.y + 0.25) * 0.3;
            }
            p.x *= 1.15;
            p.z *= 0.92;
            grid[(r * stride + s) as usize] = p;
        }
    }

    let mut indices = Vec::with_capacity((rings * segs * 6) as usize);
    let mut welded_nrm = vec![Vec3::ZERO; ((rings + 1) * segs) as usize];
    let mut pole_top_n = Vec3::ZERO;
    let mut pole_bot_n = Vec3::ZERO;

    let mut accum_tri = |ia: u32, ib: u32, ic: u32| {
        let pa = grid[ia as usize];
        let pb = grid[ib as usize];
        let pc = grid[ic as usize];
        let fnrm = (pb - pa).cross(pc - pa);
        if fnrm.length_squared() < 1e-10 {
            return;
        }
        indices.extend_from_slice(&[ia, ib, ic]);
        for idx in [ia, ib, ic] {
            let r = idx / stride;
            let s = (idx % stride) % segs;
            if r == 0 {
                pole_top_n += fnrm;
            } else if r == rings {
                pole_bot_n += fnrm;
            } else {
                welded_nrm[(r * segs + s) as usize] += fnrm;
            }
        }
    };

    for r in 0..rings {
        for s in 0..segs {
            let a = r * stride + s;
            let b = a + 1;
            let c = (r + 1) * stride + s;
            let d = c + 1;
            if r > 0 {
                accum_tri(a, b, c);
            }
            if r + 1 < rings {
                accum_tri(b, d, c);
            }
        }
    }

    let top_n = pole_top_n.normalize_or(Vec3::Y);
    let bot_n = pole_bot_n.normalize_or(Vec3::NEG_Y);
    let mut positions = Vec::with_capacity(vert_count);
    let mut normals = Vec::with_capacity(vert_count);
    let mut uvs = Vec::with_capacity(vert_count);

    for r in 0..=rings {
        let vr = r as f32 / rings as f32;
        for s in 0..=segs {
            let vs = s as f32 / segs as f32;
            let idx = (r * stride + s) as usize;
            positions.push(grid[idx].to_array());
            let n = if r == 0 {
                top_n
            } else if r == rings {
                bot_n
            } else {
                welded_nrm[(r * segs + (s % segs)) as usize].normalize_or(Vec3::Y)
            };
            normals.push(n.to_array());
            uvs.push([vs, vr]);
        }
    }

    let mut mesh = MeshAsset {
        name: format!("Meadow_StylizedBoulder_{seed_in}"),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 1.5,
        flags: MeshFlags::DAG_ELIGIBLE,
        bake_surface: None,
    };
    mesh.compute_bounds();
    mesh
}

/// Cute Winter-only Snowman (snow body + crimson scarf + carrot nose/twig arms) & Traveler Backpack!
pub fn build_winter_snowman_and_backpack_meshes() -> (MeshAsset, MeshAsset, MeshAsset) {
    let mut body = MeshAcc::default();
    body.push_sphere(
        Vec3::new(0.0, 0.34, 0.0),
        Vec3::new(0.38, 0.34, 0.38),
        10,
        14,
    );
    body.push_sphere(
        Vec3::new(0.0, 0.84, 0.0),
        Vec3::new(0.25, 0.24, 0.25),
        10,
        14,
    );

    let mut scarf = MeshAcc::default();
    for s in 0..14 {
        let a0 = (s as f32 / 14.0) * TAU;
        let a1 = ((s + 1) as f32 / 14.0) * TAU;
        scarf.push_cylinder(
            Vec3::new(a0.cos() * 0.23, 0.63, a0.sin() * 0.23),
            Vec3::new(a1.cos() * 0.23, 0.63, a1.sin() * 0.23),
            0.055,
            0.055,
            6,
        );
    }
    scarf.push_box(Vec3::new(0.14, 0.36, 0.16), Vec3::new(0.24, 0.64, 0.24));
    scarf.push_cylinder(
        Vec3::new(0.0, 0.86, 0.22),
        Vec3::new(0.0, 0.84, 0.42),
        0.042,
        0.008,
        6,
    );

    let mut pack = MeshAcc::default();
    pack.push_box(Vec3::new(-0.26, 0.0, -0.18), Vec3::new(0.26, 0.64, 0.18));
    pack.push_box(Vec3::new(-0.28, 0.48, -0.20), Vec3::new(0.28, 0.68, 0.20));
    pack.push_box(Vec3::new(-0.18, 0.10, 0.16), Vec3::new(0.18, 0.38, 0.24));

    (
        body.finish("Meadow_Snowman_Body"),
        scarf.finish("Meadow_Snowman_Scarf"),
        pack.finish("Meadow_Traveler_Backpack"),
    )
}

/// Stylized dark tactical rifle/gun-case worn diagonally across the runner's back.
pub fn build_character_guncase_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    acc.push_box(Vec3::new(-0.13, -0.58, -0.07), Vec3::new(0.13, 0.56, 0.07));
    acc.push_box(Vec3::new(-0.15, 0.38, -0.08), Vec3::new(0.15, 0.45, 0.08));
    acc.push_box(Vec3::new(-0.15, -0.32, -0.08), Vec3::new(0.15, -0.25, 0.08));
    acc.finish("Meadow_Character_GunCase")
}
