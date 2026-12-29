//! Hero Landmark: Overgrown Rusted Diving Bell (Hull, Porthole, Ladder, Walkway, Buried Hatch).

use super::MeshAcc;
use engine_sim::authoring::MeshAsset;
use glam::Vec3;
use std::f32::consts::TAU;

/// Lathe profile `(radius, height)` of the iconic bell-shaped rusted Diving Bell.
fn diving_bell_profile() -> &'static [(f32, f32)] {
    &[
        (3.45, 0.00), // Flared skirt rim
        (3.55, 0.28), // Bottom reinforcement flange
        (3.26, 0.52),
        (2.86, 1.30), // Lower conical skirt
        (2.58, 2.35), // Mid cylinder
        (2.50, 3.35), // Collar under walkway
        (2.74, 3.45), // Collar lip
        (2.42, 3.65), // Dome base
        (2.26, 4.35),
        (1.90, 5.05),
        (1.30, 5.58),
        (0.55, 5.86),
        (0.02, 5.95), // Crown apex
    ]
}

/// Outer rusted steel Diving Bell hull (with recessed breach on upper-left where tree erupts)
/// plus exterior steel ladder and upper circumferential guardrail walkway.
pub fn build_diving_bell_hull_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let prof = diving_bell_profile();
    let segs = 40u32;

    // 1. Lathe hull (with irregular rusted breach opening on upper-left flank `ang ~ 125..220 deg`)
    for ring in 0..prof.len() - 1 {
        let (r0, y0) = prof[ring];
        let (r1, y1) = prof[ring + 1];
        let v0 = ring as f32 / (prof.len() - 1) as f32;
        let v1 = (ring + 1) as f32 / (prof.len() - 1) as f32;
        let dr = r1 - r0;
        let dy = y1 - y0;
        let slope_len = (dr * dr + dy * dy).sqrt().max(1e-4);
        let nr = dy / slope_len;
        let ny = -dr / slope_len;

        for s in 0..segs {
            let u0 = s as f32 / segs as f32;
            let u1 = (s + 1) as f32 / segs as f32;
            let a0 = u0 * TAU;
            let a1 = u1 * TAU;
            let am = 0.5 * (a0 + a1);
            // Carve the iconic jagged upper-left breach where the overgrown tree erupts!
            let in_breach = y0 >= 3.55 && y1 <= 5.65 && am > 2.25 && am < 3.65;
            if in_breach {
                continue;
            }
            let p00 = Vec3::new(a0.cos() * r0, y0, a0.sin() * r0);
            let p10 = Vec3::new(a1.cos() * r0, y0, a1.sin() * r0);
            let p01 = Vec3::new(a0.cos() * r1, y1, a0.sin() * r1);
            let p11 = Vec3::new(a1.cos() * r1, y1, a1.sin() * r1);
            let n0 = Vec3::new(a0.cos() * nr, ny, a0.sin() * nr);
            let n1 = Vec3::new(a1.cos() * nr, ny, a1.sin() * nr);
            acc.push_tri(p00, p01, p10, n0, n0, n1, [u0, v0], [u0, v1], [u1, v0]);
            acc.push_tri(p10, p01, p11, n1, n0, n1, [u1, v0], [u0, v1], [u1, v1]);
        }
    }

    // 2. Heavy riveted reinforcement ribs wrapping the lower & mid hull
    for &(rib_r, rib_y, rib_h) in &[(3.22, 0.58, 0.16), (2.78, 1.85, 0.14), (2.58, 3.40, 0.18)] {
        for s in 0..segs {
            let a0 = (s as f32 / segs as f32) * TAU;
            let a1 = ((s + 1) as f32 / segs as f32) * TAU;
            let c0 = Vec3::new(a0.cos() * (rib_r + 0.08), rib_y, a0.sin() * (rib_r + 0.08));
            let c1 = Vec3::new(a1.cos() * (rib_r + 0.08), rib_y, a1.sin() * (rib_r + 0.08));
            acc.push_cylinder(c0, c1, rib_h * 0.45, rib_h * 0.45, 6);
        }
    }

    // 3. Upper circumferential steel catwalk walkway & curved guardrail (at y = 3.50..4.55)
    let walk_segs = 32u32;
    let r_in = 2.48_f32;
    let r_out = 3.06_f32;
    let y_walk = 3.52_f32;
    for s in 0..walk_segs {
        let a0 = (s as f32 / walk_segs as f32) * TAU;
        let a1 = ((s + 1) as f32 / walk_segs as f32) * TAU;
        let am = 0.5 * (a0 + a1);
        // Leave gap on the front ladder entrance (~angle 1.25..1.52 rad)
        if am > 1.22 && am < 1.54 {
            continue;
        }
        let i0 = Vec3::new(a0.cos() * r_in, y_walk, a0.sin() * r_in);
        let o0 = Vec3::new(a0.cos() * r_out, y_walk, a0.sin() * r_out);
        let o1 = Vec3::new(a1.cos() * r_out, y_walk, a1.sin() * r_out);
        let i1 = Vec3::new(a1.cos() * r_in, y_walk, a1.sin() * r_in);
        acc.push_quad(i0, i1, o1, o0, [0.0, 0.0], [1.0, 1.0]);
        let o0b = o0 - Vec3::Y * 0.14;
        let o1b = o1 - Vec3::Y * 0.14;
        acc.push_quad(o0b, o1b, o1, o0, [0.0, 0.0], [1.0, 1.0]);

        let sag0 = (a0 * 3.0).sin() * 0.06;
        let sag1 = (a1 * 3.0).sin() * 0.06;
        let top0 = Vec3::new(
            a0.cos() * (r_out + 0.04),
            y_walk + 0.96 + sag0,
            a0.sin() * (r_out + 0.04),
        );
        let top1 = Vec3::new(
            a1.cos() * (r_out + 0.04),
            y_walk + 0.96 + sag1,
            a1.sin() * (r_out + 0.04),
        );
        let mid0 = Vec3::new(
            a0.cos() * (r_out + 0.02),
            y_walk + 0.48 + sag0 * 0.6,
            a0.sin() * (r_out + 0.02),
        );
        let mid1 = Vec3::new(
            a1.cos() * (r_out + 0.02),
            y_walk + 0.48 + sag1 * 0.6,
            a1.sin() * (r_out + 0.02),
        );
        acc.push_cylinder(top0, top1, 0.042, 0.042, 6);
        acc.push_cylinder(mid0, mid1, 0.032, 0.032, 6);

        if s % 2 == 0 {
            acc.push_cylinder(o0, top0, 0.038, 0.035, 6);
            let bracket_base = Vec3::new(
                a0.cos() * (r_in - 0.08),
                y_walk - 0.55,
                a0.sin() * (r_in - 0.08),
            );
            acc.push_cylinder(bracket_base, o0b, 0.04, 0.04, 5);
        }
    }

    // 4. Iconic curved exterior steel ladder climbing right-front face (`angle ~ 1.36 rad`, facing +Z/+X)
    let lad_ang = 1.34_f32;
    let lad_dir = Vec3::new(lad_ang.cos(), 0.0, lad_ang.sin());
    let lad_tan = Vec3::new(-lad_ang.sin(), 0.0, lad_ang.cos());
    let lad_half_w = 0.34_f32;
    let ladder_pt = |h: f32| -> Vec3 {
        let mut r = 3.45_f32;
        for w in prof.windows(2) {
            if h >= w[0].1 && h <= w[1].1 {
                let t = (h - w[0].1) / (w[1].1 - w[0].1).max(1e-4);
                r = w[0].0 + (w[1].0 - w[0].0) * t;
                break;
            }
        }
        lad_dir * (r + 0.24) + Vec3::Y * h
    };
    let lad_steps = 15u32;
    for i in 0..lad_steps {
        let h0 = 0.10 + (i as f32 / lad_steps as f32) * 5.25;
        let h1 = 0.10 + ((i + 1) as f32 / lad_steps as f32) * 5.25;
        let c0 = ladder_pt(h0);
        let c1 = ladder_pt(h1);
        acc.push_cylinder(
            c0 - lad_tan * lad_half_w,
            c1 - lad_tan * lad_half_w,
            0.045,
            0.045,
            6,
        );
        acc.push_cylinder(
            c0 + lad_tan * lad_half_w,
            c1 + lad_tan * lad_half_w,
            0.045,
            0.045,
            6,
        );
        acc.push_cylinder(
            c0 - lad_tan * lad_half_w,
            c0 + lad_tan * lad_half_w,
            0.032,
            0.032,
            6,
        );
    }

    // 5. Heavy circular Porthole Frame & 8 radial spokes on left-front flank (`angle ~ 2.15 rad`)
    let ph_ang = 2.15_f32;
    let ph_n = Vec3::new(ph_ang.cos(), 0.08, ph_ang.sin()).normalize();
    let ph_right = Vec3::Y.cross(ph_n).normalize();
    let ph_up = ph_n.cross(ph_right).normalize();
    let ph_center = Vec3::new(ph_ang.cos() * 2.66, 2.38, ph_ang.sin() * 2.66);
    let ph_rad = 0.92_f32;
    let ph_segs = 24u32;
    for s in 0..ph_segs {
        let a0 = (s as f32 / ph_segs as f32) * TAU;
        let a1 = ((s + 1) as f32 / ph_segs as f32) * TAU;
        let r0 = ph_center + (ph_right * a0.cos() + ph_up * a0.sin()) * ph_rad + ph_n * 0.14;
        let r1 = ph_center + (ph_right * a1.cos() + ph_up * a1.sin()) * ph_rad + ph_n * 0.14;
        acc.push_cylinder(r0, r1, 0.11, 0.11, 8);
    }
    for spoke in 0..8 {
        let a = (spoke as f32 / 8.0) * TAU;
        let p_out =
            ph_center + (ph_right * a.cos() + ph_up * a.sin()) * (ph_rad - 0.04) + ph_n * 0.12;
        acc.push_cylinder(ph_center + ph_n * 0.14, p_out, 0.035, 0.035, 6);
    }
    acc.push_sphere(ph_center + ph_n * 0.15, Vec3::splat(0.18), 6, 10);

    acc.finish("Meadow_DivingBell_Hull")
}

/// Dark shadowed interior cavity & subtly reflective teal-slate porthole glass disk.
pub(crate) fn build_diving_bell_glass_and_cavity_mesh() -> (MeshAsset, MeshAsset) {
    let mut cav = MeshAcc::default();
    cav.push_sphere(
        Vec3::new(-0.35, 3.95, 0.15),
        Vec3::new(1.85, 1.55, 1.85),
        10,
        16,
    );

    let mut glass = MeshAcc::default();
    let ph_ang = 2.15_f32;
    let ph_n = Vec3::new(ph_ang.cos(), 0.08, ph_ang.sin()).normalize();
    let ph_right = Vec3::Y.cross(ph_n).normalize();
    let ph_up = ph_n.cross(ph_right).normalize();
    let ph_center = Vec3::new(ph_ang.cos() * 2.66, 2.38, ph_ang.sin() * 2.66) + ph_n * 0.07;
    let ph_rad = 0.88_f32;
    let segs = 24u32;
    for s in 0..segs {
        let a0 = (s as f32 / segs as f32) * TAU;
        let a1 = ((s + 1) as f32 / segs as f32) * TAU;
        let p0 = ph_center + (ph_right * a0.cos() + ph_up * a0.sin()) * ph_rad;
        let p1 = ph_center + (ph_right * a1.cos() + ph_up * a1.sin()) * ph_rad;
        glass.push_tri(
            ph_center,
            p0,
            p1,
            ph_n,
            ph_n,
            ph_n,
            [0.5, 0.5],
            [0.5 + 0.5 * a0.cos(), 0.5 + 0.5 * a0.sin()],
            [0.5 + 0.5 * a1.cos(), 0.5 + 0.5 * a1.sin()],
        );
    }
    (
        cav.finish("Meadow_DivingBell_Cavity"),
        glass.finish("Meadow_DivingBell_PortholeGlass"),
    )
}

/// Secondary half-buried rusted hull hatch peeking out of the foreground-right hill!
pub(crate) fn build_buried_hatch_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    acc.push_sphere(
        Vec3::new(0.0, -0.35, 0.0),
        Vec3::new(2.25, 1.75, 2.25),
        14,
        24,
    );
    for s in 0..24 {
        let a0 = (s as f32 / 24.0) * TAU;
        let a1 = ((s + 1) as f32 / 24.0) * TAU;
        let p0 = Vec3::new(a0.cos() * 2.08, 0.28, a0.sin() * 2.08);
        let p1 = Vec3::new(a1.cos() * 2.08, 0.28, a1.sin() * 2.08);
        acc.push_cylinder(p0, p1, 0.14, 0.14, 6);
    }
    acc.finish("Meadow_BuriedHatch")
}
