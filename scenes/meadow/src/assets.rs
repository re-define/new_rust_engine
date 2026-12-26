//! Procedural stylized 3D architecture, unified-normal foliage, meadow grass, and narrative props
//! faithfully recreating the Diving Bell Meadow scene from `BV1FHCczFEpZ`.

use crate::det_rand;
use engine_assets::{MeshAsset, MeshFlags};
use glam::{Quat, Vec3};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

#[derive(Default)]
struct MeshAcc {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    idx: Vec<u32>,
}

impl MeshAcc {
    #[allow(clippy::too_many_arguments)]
    fn push_tri(&mut self, a: Vec3, b: Vec3, c: Vec3, na: Vec3, nb: Vec3, nc: Vec3, uva: [f32; 2], uvb: [f32; 2], uvc: [f32; 2]) {
        let base = self.pos.len() as u32;
        for ((p, n), uv) in [(a, na), (b, nb), (c, nc)].into_iter().zip([uva, uvb, uvc]) {
            self.pos.push(p.to_array());
            self.nrm.push(n.normalize_or(Vec3::Y).to_array());
            self.uvs.push(uv);
        }
        self.idx.extend_from_slice(&[base, base + 1, base + 2]);
    }

    fn push_quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3, uv0: [f32; 2], uv1: [f32; 2]) {
        let n = (b - a).cross(c - a).normalize_or(Vec3::Y);
        let base = self.pos.len() as u32;
        let coords = [
            (a, [uv0[0], uv0[1]]),
            (b, [uv1[0], uv0[1]]),
            (c, [uv1[0], uv1[1]]),
            (d, [uv0[0], uv1[1]]),
        ];
        for (p, uv) in coords {
            self.pos.push(p.to_array());
            self.nrm.push(n.to_array());
            self.uvs.push(uv);
        }
        self.idx
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    fn push_box(&mut self, min: Vec3, max: Vec3) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        let v = Vec3::new;
        let u0 = [0.0, 0.0];
        let u1 = [1.0, 1.0];
        self.push_quad(v(x0, y0, z1), v(x1, y0, z1), v(x1, y1, z1), v(x0, y1, z1), u0, u1);
        self.push_quad(v(x1, y0, z0), v(x0, y0, z0), v(x0, y1, z0), v(x1, y1, z0), u0, u1);
        self.push_quad(v(x1, y0, z1), v(x1, y0, z0), v(x1, y1, z0), v(x1, y1, z1), u0, u1);
        self.push_quad(v(x0, y0, z0), v(x0, y0, z1), v(x0, y1, z1), v(x0, y1, z0), u0, u1);
        self.push_quad(v(x0, y1, z1), v(x1, y1, z1), v(x1, y1, z0), v(x0, y1, z0), u0, u1);
        self.push_quad(v(x0, y0, z0), v(x1, y0, z0), v(x1, y0, z1), v(x0, y0, z1), u0, u1);
    }

    fn push_cylinder(&mut self, p0: Vec3, p1: Vec3, r0: f32, r1: f32, segs: u32) {
        let axis = p1 - p0;
        let len = axis.length();
        if len < 1e-5 {
            return;
        }
        let dir = axis / len;
        let up = if dir.y.abs() > 0.92 { Vec3::X } else { Vec3::Y };
        let t1 = dir.cross(up).normalize();
        let t2 = dir.cross(t1).normalize();
        let base = self.pos.len() as u32;
        for i in 0..=segs {
            let u = i as f32 / segs as f32;
            let (s, c) = (u * TAU).sin_cos();
            let radial = t1 * c + t2 * s;
            let v0 = p0 + radial * r0;
            let v1 = p1 + radial * r1;
            self.pos.push(v0.to_array());
            self.nrm.push(radial.to_array());
            self.uvs.push([u, 0.0]);
            self.pos.push(v1.to_array());
            self.nrm.push(radial.to_array());
            self.uvs.push([u, 1.0]);
        }
        for i in 0..segs {
            let a = base + i * 2;
            let b = a + 1;
            let c = a + 2;
            let d = a + 3;
            self.idx.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }

    fn push_sphere(&mut self, center: Vec3, radius: Vec3, rings: u32, segs: u32) {
        let base = self.pos.len() as u32;
        for r in 0..=rings {
            let vr = r as f32 / rings as f32;
            let phi = vr * PI;
            let sp = phi.sin();
            let cp = phi.cos();
            for s in 0..=segs {
                let vs = s as f32 / segs as f32;
                let th = vs * TAU;
                let dir = Vec3::new(sp * th.cos(), cp, sp * th.sin());
                let p = center + dir * radius;
                let n = (dir / radius.max(Vec3::splat(1e-4))).normalize_or(Vec3::Y);
                self.pos.push(p.to_array());
                self.nrm.push(n.to_array());
                self.uvs.push([vs, 1.0 - vr]);
            }
        }
        let stride = segs + 1;
        for r in 0..rings {
            for s in 0..segs {
                let a = base + r * stride + s;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                self.idx.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
    }

    fn finish(self, name: &str) -> MeshAsset {
        let mut mesh = MeshAsset {
            name: name.into(),
            positions: self.pos,
            normals: self.nrm,
            uvs: self.uvs,
            joints: Vec::new(),
            weights: Vec::new(),
            indices: self.idx,
            bounds_center: [0.0; 3],
            bounds_radius: 1.0,
            flags: MeshFlags::DAG_ELIGIBLE,
            bake_surface: None,
        };
        mesh.compute_bounds();
        mesh.set_cpu_retention(engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload);
        mesh
    }
}

// =============================================================================
// 1. Hero Landmark: Overgrown Rusted Diving Bell (Hull, Porthole, Ladder, Walkway)
// =============================================================================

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
        // Outer toe-kick plate
        let o0b = o0 - Vec3::Y * 0.14;
        let o1b = o1 - Vec3::Y * 0.14;
        acc.push_quad(o0b, o1b, o1, o0, [0.0, 0.0], [1.0, 1.0]);

        // Slight organic sag/warp on weathered guardrail heights
        let sag0 = (a0 * 3.0).sin() * 0.06;
        let sag1 = (a1 * 3.0).sin() * 0.06;
        let top0 = Vec3::new(a0.cos() * (r_out + 0.04), y_walk + 0.96 + sag0, a0.sin() * (r_out + 0.04));
        let top1 = Vec3::new(a1.cos() * (r_out + 0.04), y_walk + 0.96 + sag1, a1.sin() * (r_out + 0.04));
        let mid0 = Vec3::new(a0.cos() * (r_out + 0.02), y_walk + 0.48 + sag0 * 0.6, a0.sin() * (r_out + 0.02));
        let mid1 = Vec3::new(a1.cos() * (r_out + 0.02), y_walk + 0.48 + sag1 * 0.6, a1.sin() * (r_out + 0.02));
        acc.push_cylinder(top0, top1, 0.042, 0.042, 6);
        acc.push_cylinder(mid0, mid1, 0.032, 0.032, 6);

        if s % 2 == 0 {
            acc.push_cylinder(o0, top0, 0.038, 0.035, 6);
            // Under-walkway support bracket strut
            let bracket_base = Vec3::new(a0.cos() * (r_in - 0.08), y_walk - 0.55, a0.sin() * (r_in - 0.08));
            acc.push_cylinder(bracket_base, o0b, 0.04, 0.04, 5);
        }
    }

    // 4. Iconic curved exterior steel ladder climbing right-front face (`angle ~ 1.36 rad`, facing +Z/+X)
    let lad_ang = 1.34_f32;
    let lad_dir = Vec3::new(lad_ang.cos(), 0.0, lad_ang.sin());
    let lad_tan = Vec3::new(-lad_ang.sin(), 0.0, lad_ang.cos());
    let lad_half_w = 0.34_f32;
    let ladder_pt = |h: f32| -> Vec3 {
        // Sample hull radius smoothly along height + 0.24 m clearance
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
        acc.push_cylinder(c0 - lad_tan * lad_half_w, c1 - lad_tan * lad_half_w, 0.045, 0.045, 6);
        acc.push_cylinder(c0 + lad_tan * lad_half_w, c1 + lad_tan * lad_half_w, 0.045, 0.045, 6);
        // Horizontal rung
        acc.push_cylinder(c0 - lad_tan * lad_half_w, c0 + lad_tan * lad_half_w, 0.032, 0.032, 6);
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
        let p_out = ph_center + (ph_right * a.cos() + ph_up * a.sin()) * (ph_rad - 0.04) + ph_n * 0.12;
        acc.push_cylinder(ph_center + ph_n * 0.14, p_out, 0.035, 0.035, 6);
    }
    acc.push_sphere(ph_center + ph_n * 0.15, Vec3::splat(0.18), 6, 10);

    acc.finish("Meadow_DivingBell_Hull")
}

/// Dark shadowed interior cavity & subtly reflective teal-slate porthole glass disk.
pub(crate) fn build_diving_bell_glass_and_cavity_mesh() -> (MeshAsset, MeshAsset) {
    // 1. Dark recessed interior sphere so the upper-left breach reads deep and hollow
    let mut cav = MeshAcc::default();
    cav.push_sphere(Vec3::new(-0.35, 3.95, 0.15), Vec3::new(1.85, 1.55, 1.85), 10, 16);

    // 2. Porthole circular glass pane behind the 8 radial spokes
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
        glass.push_tri(ph_center, p0, p1, ph_n, ph_n, ph_n, [0.5, 0.5], [0.5 + 0.5 * a0.cos(), 0.5 + 0.5 * a0.sin()], [0.5 + 0.5 * a1.cos(), 0.5 + 0.5 * a1.sin()]);
    }
    (cav.finish("Meadow_DivingBell_Cavity"), glass.finish("Meadow_DivingBell_PortholeGlass"))
}

/// Secondary half-buried rusted hull hatch peeking out of the foreground-right hill!
pub(crate) fn build_buried_hatch_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    acc.push_sphere(Vec3::new(0.0, -0.35, 0.0), Vec3::new(2.25, 1.75, 2.25), 14, 24);
    // Heavy collar ring wrapping the buried dome
    for s in 0..24 {
        let a0 = (s as f32 / 24.0) * TAU;
        let a1 = ((s + 1) as f32 / 24.0) * TAU;
        let p0 = Vec3::new(a0.cos() * 2.08, 0.28, a0.sin() * 2.08);
        let p1 = Vec3::new(a1.cos() * 2.08, 0.28, a1.sin() * 2.08);
        acc.push_cylinder(p0, p1, 0.14, 0.14, 6);
    }
    acc.finish("Meadow_BuriedHatch")
}

// =============================================================================
// 2. Overgrown Tree Canopy: Bare Branches + 3-Stage Unified-Normal Leaf Clusters
//    (`用顶点法线统一叶簇受光` + `秋季逐级减叶，入冬换成无叶模型`)
// =============================================================================

/// Twisted wooden branches erupting up and left out of the Diving Bell's upper breach.
/// Stays visible across all seasons — reads as dramatic snow-dusted bare branches in Winter!
pub fn build_canopy_branches_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let mut seed = 0x517C_C1B7_u32;

    // 7 main primary limbs fanning upward and toward the upper-left sky (`-X, +Y, -Z/+Z`)
    let trunks = [
        (Vec3::new(-1.0, 3.7, 0.1), Vec3::new(-3.2, 6.2, -0.4), 0.22, 0.06),
        (Vec3::new(-1.2, 3.8, 0.4), Vec3::new(-4.1, 5.5, 0.8), 0.19, 0.05),
        (Vec3::new(-0.7, 4.1, -0.3), Vec3::new(-2.4, 7.6, -0.9), 0.20, 0.045),
        (Vec3::new(-0.4, 4.2, 0.2), Vec3::new(-1.5, 7.2, 0.6), 0.17, 0.04),
        (Vec3::new(-1.4, 3.6, -0.2), Vec3::new(-3.8, 4.6, -1.3), 0.16, 0.04),
        (Vec3::new(-0.9, 4.0, 0.5), Vec3::new(-2.8, 6.8, 1.2), 0.16, 0.04),
        (Vec3::new(-0.2, 4.3, 0.0), Vec3::new(-0.5, 6.5, -0.2), 0.14, 0.035),
    ];

    for (p0, p2, r0, r2) in trunks {
        let mid = p0.lerp(p2, 0.5) + Vec3::new(-0.35, 0.35, (det_rand(&mut seed) - 0.5) * 0.4);
        let r1 = (r0 + r2) * 0.52;
        acc.push_cylinder(p0, mid, r0, r1, 6);
        acc.push_cylinder(mid, p2, r1, r2, 6);

        // 4 secondary fine twigs radiating off each main limb (crisp silhouette in Winter!)
        for k in 0..4 {
            let t = 0.42 + (k as f32) * 0.18;
            let start = if t < 0.5 { p0.lerp(mid, t * 2.0) } else { mid.lerp(p2, (t - 0.5) * 2.0) };
            let ang = det_rand(&mut seed) * TAU;
            let len = 0.95 + det_rand(&mut seed) * 1.15;
            let twig_dir = Vec3::new(ang.cos() * 0.65 - 0.45, 0.55 + det_rand(&mut seed) * 0.45, ang.sin() * 0.65).normalize();
            let end = start + twig_dir * len;
            acc.push_cylinder(start, end, r1 * 0.55, 0.015, 5);
            // Tertiary sub-twig
            let sub_start = start.lerp(end, 0.55);
            let sub_end = sub_start + (twig_dir + Vec3::new(-0.3, 0.4, (det_rand(&mut seed) - 0.5) * 0.8)).normalize() * (len * 0.52);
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
    // 2 intersecting painterly leaf rosette cards per cluster -> lush fluffy volume from every angle!
    for plane in 0..2 {
        let local_rot = rot * Quat::from_rotation_y(plane as f32 * FRAC_PI_2 + 0.35);
        let rx = local_rot * Vec3::X * card_size;
        let ry = local_rot * Vec3::Y * (card_size * 0.94);
        let pts = [
            center - rx - ry, // bottom-left
            center + rx - ry, // bottom-right
            center + rx + ry, // top-right
            center - rx + ry, // top-left
        ];
        // Transfer vertex normals from enclosing smooth sphere/dome proxy!
        let mut norms = [Vec3::Y; 4];
        for i in 0..4 {
            let rel = pts[i] - dome_center;
            let dist = rel.length();
            norms[i] = (rel / dist.max(0.05) + Vec3::new(0.0, 0.22, 0.0)).normalize();
        }
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        acc.push_tri(pts[0], pts[1], pts[2], norms[0], norms[1], norms[2], uvs[0], uvs[1], uvs[2]);
        acc.push_tri(pts[0], pts[2], pts[3], norms[0], norms[2], norms[3], uvs[0], uvs[2], uvs[3]);
    }
}

/// Build the 3 progressive seasonal leaf-shedding stages (`[Stage0_Core, Stage1_Mid, Stage2_Outer]`)
/// for the Diving Bell's overgrown crown canopy!
/// - Summer: all 3 stages active (fluffy lush emerald dome)
/// - Mid-Autumn: Stage 2 sheds (canopy thins ~35%)
/// - Late-Autumn: Stage 1 sheds (only sparse warm-rust core remains)
/// - Winter: Stage 0 sheds -> bare snow-dusted branches!
pub fn build_canopy_leaf_stages() -> [MeshAsset; 3] {
    let mut stages = [MeshAcc::default(), MeshAcc::default(), MeshAcc::default()];
    let mut seed = 0xA1B2_C3D4_u32;

    // 7 billowing sub-domes matching the sweeping upper-left silhouette in `step_51_shot_1.png`
    let domes = [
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
            let u = det_rand(&mut seed) * 2.0 - 1.0;
            let th = det_rand(&mut seed) * TAU;
            let sr = (1.0 - u * u).max(0.0).sqrt();
            let dir = Vec3::new(sr * th.cos(), u, sr * th.sin());
            let rad = dome_r * (0.35 + 0.65 * det_rand(&mut seed).cbrt());
            let pos = dome_c + dir * Vec3::new(rad, rad * 0.88, rad);
            let card_sz = 0.52 + det_rand(&mut seed) * 0.32;
            let rot = Quat::from_euler(
                glam::EulerRot::YXZ,
                det_rand(&mut seed) * TAU,
                (det_rand(&mut seed) - 0.5) * 1.4,
                (det_rand(&mut seed) - 0.5) * 1.4,
            );
            // Distribute deterministically into 3 progressive drop stages (30% / 35% / 35%)
            let stage_idx = match i % 10 {
                0..=2 => 0, // Late-autumn cling leaves
                3..=5 => 1, // Mid-autumn drop
                _ => 2,     // Early-autumn outer fullness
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
    let mut twigs = MeshAcc::default();
    let mut stage0 = MeshAcc::default();
    let mut stage1 = MeshAcc::default();
    let mut seed = 0x7733_9911_u32;

    // Bare twigs inside bush (visible in winter!)
    for i in 0..9 {
        let a = (i as f32 / 9.0) * TAU + det_rand(&mut seed) * 0.4;
        let p0 = Vec3::new(a.cos() * 0.12, 0.0, a.sin() * 0.12);
        let p1 = Vec3::new(a.cos() * (0.65 + det_rand(&mut seed) * 0.35), 0.72 + det_rand(&mut seed) * 0.45, a.sin() * (0.65 + det_rand(&mut seed) * 0.35));
        twigs.push_cylinder(p0, p1, 0.035, 0.012, 4);
    }

    // 3 overlapping fluffy dome sub-volumes with transferred dome normals
    let lobes = [
        (Vec3::new(0.0, 0.65, 0.0), 0.92, 48),
        (Vec3::new(0.55, 0.50, 0.25), 0.68, 32),
        (Vec3::new(-0.52, 0.52, -0.22), 0.72, 32),
    ];
    for (c, r, cnt) in lobes {
        for i in 0..cnt {
            let u = det_rand(&mut seed) * 1.4 - 0.4; // bias toward upper hemisphere
            let u = u.clamp(-0.6, 1.0);
            let th = det_rand(&mut seed) * TAU;
            let sr = (1.0 - u * u).max(0.0).sqrt();
            let dir = Vec3::new(sr * th.cos(), u, sr * th.sin());
            let rad = r * (0.38 + 0.62 * det_rand(&mut seed).cbrt());
            let pos = c + dir * Vec3::new(rad, rad * 0.80, rad);
            let card_sz = 0.38 + det_rand(&mut seed) * 0.22;
            let rot = Quat::from_euler(
                glam::EulerRot::YXZ,
                det_rand(&mut seed) * TAU,
                (det_rand(&mut seed) - 0.5) * 1.3,
                (det_rand(&mut seed) - 0.5) * 1.3,
            );
            let dst = if i % 2 == 0 { &mut stage0 } else { &mut stage1 };
            push_unified_normal_leaf_cluster(dst, pos, c, card_sz, rot);
        }
    }

    (
        twigs.finish("Meadow_Bush_Twigs"),
        stage0.finish("Meadow_Bush_Stage0"),
        stage1.finish("Meadow_Bush_Stage1"),
    )
}

// =============================================================================
// 3. Painterly Multi-Blade Grass Tuft & Tiny Wildflowers
// =============================================================================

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

        // Smooth upward-biased normals (`~90% +Y`) match terrain normal cleanly -> zero card harshness!
        let n_base = (Vec3::Y + radial * 0.10).normalize();
        let n_mid = (Vec3::Y + radial * 0.18).normalize();
        let n_tip = (Vec3::Y + radial * 0.25).normalize();

        // uv.x = base-to-tip ambient occlusion (darker roots 0.55 -> bright sunlit tips 1.0)
        // uv.y = height factor `0..1` for sunlit yellow-green tip highlight
        acc.push_tri(p0l, p0r, p1r, n_base, n_base, n_mid, [0.58, 0.0], [0.58, 0.0], [0.84, 0.55]);
        acc.push_tri(p0l, p1r, p1l, n_base, n_mid, n_mid, [0.58, 0.0], [0.84, 0.55], [0.84, 0.55]);
        acc.push_tri(p1l, p1r, tip, n_mid, n_mid, n_tip, [0.84, 0.55], [0.84, 0.55], [1.0, 1.0]);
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
            acc.push_tri(c - s, c + s, tip, Vec3::Y, Vec3::Y, Vec3::Y, [1.0, 0.9], [1.0, 0.9], [1.0, 1.0]);
        }
    }
    acc.finish("Meadow_WildflowerCluster")
}

// =============================================================================
// 4. Narrative Storytelling Props (Clothesline, Signs, Fence, Boulders, Snowman)
// =============================================================================

/// Tilted wooden clothesline pole + catenary rope connecting left meadow to Diving Bell collar.
pub fn build_clothesline_pole_and_rope_mesh(pole_top: Vec3, anchor: Vec3) -> MeshAsset {
    let mut acc = MeshAcc::default();
    // Weathered slightly crooked wooden post from local ground `(0, 0, 0)` to `pole_top`
    acc.push_cylinder(Vec3::new(0.0, -0.3, 0.0), pole_top, 0.075, 0.055, 6);
    // Cross-arm peg near top
    acc.push_cylinder(pole_top - Vec3::new(0.0, 0.14, 0.24), pole_top + Vec3::new(0.0, -0.10, 0.24), 0.028, 0.028, 5);
    // Sagging catenary rope segments from `pole_top` to `anchor`
    let segs = 12u32;
    let rope_pt = |t: f32| -> Vec3 {
        let sag = 4.0 * t * (1.0 - t) * 0.42;
        pole_top.lerp(anchor, t) - Vec3::Y * sag
    };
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
        // Hanging denim pants/trousers (waist at y = 0, two legs hanging down to y = -0.82)
        acc.push_box(Vec3::new(-0.22, -0.30, -0.03), Vec3::new(0.22, 0.0, 0.03));
        acc.push_box(Vec3::new(-0.21, -0.82, -0.025), Vec3::new(-0.03, -0.28, 0.025));
        acc.push_box(Vec3::new(0.03, -0.82, -0.025), Vec3::new(0.21, -0.28, 0.025));
    } else {
        // Stylized fluttering T-shirt (torso + flared short sleeves)
        acc.push_box(Vec3::new(-0.24, -0.68, -0.03), Vec3::new(0.24, 0.0, 0.03));
        acc.push_box(Vec3::new(-0.46, -0.26, -0.025), Vec3::new(-0.22, -0.02, 0.025));
        acc.push_box(Vec3::new(0.22, -0.26, -0.025), Vec3::new(0.46, -0.02, 0.025));
    }
    acc.finish(if is_pants { "Meadow_Garment_Pants" } else { "Meadow_Garment_Shirt" })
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
    acc.push_cylinder(Vec3::new(0.0, -0.4, 0.0), Vec3::new(0.0, 2.35, 0.0), 0.048, 0.042, 8);
    acc.finish("Meadow_SignPost")
}

/// Bent weathered chain-link wire fence segment (separate pipe frame + alpha-cutout wire mesh).
pub fn build_fence_segment_meshes(width: f32, height: f32) -> (MeshAsset, MeshAsset) {
    let mut frame = MeshAcc::default();
    let hw = width * 0.5;
    // Left, center, right vertical fence posts
    frame.push_cylinder(Vec3::new(-hw, -0.35, 0.0), Vec3::new(-hw, height, 0.0), 0.042, 0.038, 6);
    frame.push_cylinder(Vec3::new(0.0, -0.35, 0.0), Vec3::new(0.0, height - 0.06, 0.05), 0.036, 0.034, 6);
    frame.push_cylinder(Vec3::new(hw, -0.35, 0.0), Vec3::new(hw, height - 0.14, 0.0), 0.042, 0.038, 6);
    // Slightly bent top & bottom horizontal pipe rails
    frame.push_cylinder(Vec3::new(-hw, height - 0.04, 0.0), Vec3::new(0.0, height - 0.10, 0.05), 0.032, 0.032, 6);
    frame.push_cylinder(Vec3::new(0.0, height - 0.10, 0.05), Vec3::new(hw, height - 0.18, 0.0), 0.032, 0.032, 6);
    frame.push_cylinder(Vec3::new(-hw, 0.12, 0.0), Vec3::new(hw, 0.08, 0.0), 0.028, 0.028, 6);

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
    (frame.finish("Meadow_FenceFrame"), wire.finish("Meadow_FenceWire"))
}

/// Faceted angular stylized boulder / weathered concrete rubble cluster (takes snow caps cleanly!).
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
            // Poles share a single identical jittered position across all longitude slices!
            let key_s = if r == 0 || r == rings { 0 } else { s_wrap };
            let th = s_wrap as f32 / segs as f32 * TAU;
            let mut local_seed = seed_in ^ (r * 73856093) ^ (key_s * 19349663);
            let jitter = 0.74 + det_rand(&mut local_seed) * 0.50;
            let mut p = Vec3::new(sp * th.cos(), cp * 0.85, sp * th.sin()) * jitter;
            // Flatten underside slightly so boulders seat solidly on hillsides
            if p.y < -0.25 {
                p.y = -0.25 + (p.y + 0.25) * 0.3;
            }
            p.x *= 1.15;
            p.z *= 0.92;
            grid[(r * stride + s) as usize] = p;
        }
    }

    // Build indexed triangles and accumulate smooth welded normals across longitude seams & poles
    // so normal-aligned displacement is 100% watertight and crack-free!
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
            // Outward CCW winding matching `push_sphere`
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
    // 1. Snowman body (two plump snowy spheres)
    let mut body = MeshAcc::default();
    body.push_sphere(Vec3::new(0.0, 0.34, 0.0), Vec3::new(0.38, 0.34, 0.38), 10, 14);
    body.push_sphere(Vec3::new(0.0, 0.84, 0.0), Vec3::new(0.25, 0.24, 0.25), 10, 14);

    // 2. Crimson scarf + carrot nose + twig arms
    let mut scarf = MeshAcc::default();
    // Neck scarf ring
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
    // Hanging scarf tail & carrot nose
    scarf.push_box(Vec3::new(0.14, 0.36, 0.16), Vec3::new(0.24, 0.64, 0.24));
    scarf.push_cylinder(Vec3::new(0.0, 0.86, 0.22), Vec3::new(0.0, 0.84, 0.42), 0.042, 0.008, 6);

    // 3. Tan traveler's backpack sitting right beside the snowman (matching `step_73_shot_1.png`!)
    let mut pack = MeshAcc::default();
    pack.push_box(Vec3::new(-0.26, 0.0, -0.18), Vec3::new(0.26, 0.64, 0.18));
    pack.push_box(Vec3::new(-0.28, 0.48, -0.20), Vec3::new(0.28, 0.68, 0.20)); // Top flap
    pack.push_box(Vec3::new(-0.18, 0.10, 0.16), Vec3::new(0.18, 0.38, 0.24)); // Front pocket

    (
        body.finish("Meadow_Snowman_Body"),
        scarf.finish("Meadow_Snowman_Scarf"),
        pack.finish("Meadow_Traveler_Backpack"),
    )
}

/// Stylized dark tactical rifle/gun-case worn diagonally across the runner's back (matching the
/// *Girls' Frontline 2* character silhouette in `step_54_shot_4.png` & `step_73_shot_5.png`!).
pub fn build_character_guncase_mesh() -> MeshAsset {
    let mut acc = MeshAcc::default();
    acc.push_box(Vec3::new(-0.13, -0.58, -0.07), Vec3::new(0.13, 0.56, 0.07));
    acc.push_box(Vec3::new(-0.15, 0.38, -0.08), Vec3::new(0.15, 0.45, 0.08)); // Upper strap clasp
    acc.push_box(Vec3::new(-0.15, -0.32, -0.08), Vec3::new(0.15, -0.25, 0.08)); // Lower strap clasp
    acc.finish("Meadow_Character_GunCase")
}
