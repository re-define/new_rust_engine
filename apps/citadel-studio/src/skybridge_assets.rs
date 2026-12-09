//! High-precision procedural architectural & mechanical sculpted assets for the
//! "Skybridge Grand Concourse" showcase level.
//! Uses Citadel's 8-slot physical SurfacePalette integer UV.x convention:
//!   0=Gold, 1=Bronze, 2=Marble, 3=Basalt, 4=Jade, 5=Limestone, 6=Porphyry, 7=Sapphire.

use engine_assets::MeshAsset;
use glam::{Mat3, Mat4, Quat, Vec3};
use std::f32::consts::{PI, TAU};

pub const MAT_GOLD: f32 = 0.0;
pub const MAT_BRONZE: f32 = 1.0;
pub const MAT_MARBLE: f32 = 2.0;
pub const MAT_BASALT: f32 = 3.0;
pub const MAT_JADE: f32 = 4.0;
pub const MAT_LIMESTONE: f32 = 5.0;
pub const MAT_PORPHYRY: f32 = 6.0;
pub const MAT_SAPPHIRE: f32 = 7.0;

struct Sculptor {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

impl Sculptor {
    fn new(est_verts: usize) -> Self {
        Self {
            positions: Vec::with_capacity(est_verts),
            normals: Vec::with_capacity(est_verts),
            uvs: Vec::with_capacity(est_verts),
            indices: Vec::with_capacity(est_verts * 3),
        }
    }

    #[inline]
    fn push_v(&mut self, p: Vec3, n: Vec3, mat: f32, v: f32) -> u32 {
        let idx = self.positions.len() as u32;
        self.positions.push(p.to_array());
        self.normals.push(n.normalize_or_zero().to_array());
        self.uvs.push([mat, v]);
        idx
    }

    fn push_quad(&mut self, a: u32, b: u32, c: u32, d: u32) {
        self.indices.extend_from_slice(&[a, b, c, a, c, d]);
    }

    /// Push a flat-shaded low-poly triangle with guaranteed outward geometric face normal.
    fn push_faceted_tri(&mut self, p0: Vec3, p1: Vec3, p2: Vec3, outward_hint: Vec3, mat: f32) {
        let mut n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        let flip = n.dot(outward_hint) < 0.0;
        if flip {
            n = -n;
        }
        let a = self.push_v(p0, n, mat, 0.0);
        let b = self.push_v(p1, n, mat, 0.5);
        let c = self.push_v(p2, n, mat, 1.0);
        if flip {
            self.indices.extend_from_slice(&[a, c, b]);
        } else {
            self.indices.extend_from_slice(&[a, b, c]);
        }
    }

    /// Push a flat-shaded low-poly quad with guaranteed outward geometric face normal.
    fn push_faceted_quad(&mut self, p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, outward_hint: Vec3, mat: f32) {
        let mut n = (p3 - p0).cross(p1 - p0).normalize_or_zero();
        if n.length_squared() < 1e-6 {
            n = outward_hint.normalize_or_zero();
        }
        let flip = n.dot(outward_hint) < 0.0;
        if flip {
            n = -n;
        }
        let a = self.push_v(p0, n, mat, 0.0);
        let b = self.push_v(p1, n, mat, 0.0);
        let c = self.push_v(p2, n, mat, 1.0);
        let d = self.push_v(p3, n, mat, 1.0);
        if flip {
            self.push_quad(a, d, c, b);
        } else {
            self.push_quad(a, b, c, d);
        }
    }

    /// Add a faceted low-poly bipyramid / ellipsoid rock or foliage crown with true per-face outward normals
    /// so every facet responds distinctly to direct sunlight, shadows, sky IBL, and local point lights.
    fn add_faceted_crown(
        &mut self,
        center: Vec3,
        rx: f32,
        ry: f32,
        rz: f32,
        segs: u32,
        mat: f32,
        phase: f32,
    ) {
        let top = center + Vec3::new(0.0, ry, 0.0);
        let bot = center - Vec3::new(0.0, ry * 0.72, 0.0);
        let mut upper = Vec::with_capacity(segs as usize);
        let mut lower = Vec::with_capacity(segs as usize);
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * TAU + phase;
            let a1 = ((i as f32 + 0.5) / segs as f32) * TAU + phase;
            let j0 = 1.0 + 0.12 * (a0 * 3.0 + phase).sin();
            let j1 = 1.0 + 0.12 * (a1 * 3.0 - phase).cos();
            upper.push(center + Vec3::new(a0.cos() * rx * 0.78 * j0, ry * 0.42, a0.sin() * rz * 0.78 * j0));
            lower.push(center + Vec3::new(a1.cos() * rx * j1, -ry * 0.16, a1.sin() * rz * j1));
        }
        for i in 0..segs as usize {
            let ni = (i + 1) % segs as usize;
            let pi = (i + segs as usize - 1) % segs as usize;
            // Top cap facets
            let mid_t = (top + upper[i] + upper[ni]) / 3.0 - center;
            self.push_faceted_tri(top, upper[ni], upper[i], mid_t, mat);
            // Equatorial diamond facets (catch strong side sunlight & local lights!)
            let mid_m1 = (upper[i] + upper[ni] + lower[i]) / 3.0 - center;
            self.push_faceted_tri(upper[i], upper[ni], lower[i], mid_m1, mat);
            let mid_m2 = (upper[i] + lower[i] + lower[pi]) / 3.0 - center;
            self.push_faceted_tri(upper[i], lower[i], lower[pi], mid_m2, mat);
            // Underside facets (catch upward beacon bounce & foliage translucency)
            let mid_b = (bot + lower[i] + lower[ni]) / 3.0 - center;
            self.push_faceted_tri(bot, lower[i], lower[ni], mid_b, mat);
        }
    }

    /// Add an oriented beveled box with crisp flat face normals.
    fn add_box(&mut self, xf: Mat4, half: Vec3, mat: f32) {
        let nmat = Mat3::from_mat4(xf).inverse().transpose();
        let faces: [(Vec3, [Vec3; 4]); 6] = [
            (
                Vec3::Z,
                [
                    Vec3::new(-half.x, -half.y, half.z),
                    Vec3::new(half.x, -half.y, half.z),
                    Vec3::new(half.x, half.y, half.z),
                    Vec3::new(-half.x, half.y, half.z),
                ],
            ),
            (
                Vec3::NEG_Z,
                [
                    Vec3::new(half.x, -half.y, -half.z),
                    Vec3::new(-half.x, -half.y, -half.z),
                    Vec3::new(-half.x, half.y, -half.z),
                    Vec3::new(half.x, half.y, -half.z),
                ],
            ),
            (
                Vec3::X,
                [
                    Vec3::new(half.x, -half.y, half.z),
                    Vec3::new(half.x, -half.y, -half.z),
                    Vec3::new(half.x, half.y, -half.z),
                    Vec3::new(half.x, half.y, half.z),
                ],
            ),
            (
                Vec3::NEG_X,
                [
                    Vec3::new(-half.x, -half.y, -half.z),
                    Vec3::new(-half.x, -half.y, half.z),
                    Vec3::new(-half.x, half.y, half.z),
                    Vec3::new(-half.x, half.y, -half.z),
                ],
            ),
            (
                Vec3::Y,
                [
                    Vec3::new(-half.x, half.y, half.z),
                    Vec3::new(half.x, half.y, half.z),
                    Vec3::new(half.x, half.y, -half.z),
                    Vec3::new(-half.x, half.y, -half.z),
                ],
            ),
            (
                Vec3::NEG_Y,
                [
                    Vec3::new(-half.x, -half.y, -half.z),
                    Vec3::new(half.x, -half.y, -half.z),
                    Vec3::new(half.x, -half.y, half.z),
                    Vec3::new(-half.x, -half.y, half.z),
                ],
            ),
        ];
        for (n, corners) in faces {
            let wn = (nmat * n).normalize_or_zero();
            let a = self.push_v(xf.transform_point3(corners[0]), wn, mat, 0.0);
            let b = self.push_v(xf.transform_point3(corners[1]), wn, mat, 0.0);
            let c = self.push_v(xf.transform_point3(corners[2]), wn, mat, 1.0);
            let d = self.push_v(xf.transform_point3(corners[3]), wn, mat, 1.0);
            self.push_quad(a, b, c, d);
        }
    }

    /// Add a tapered fluted column / lathe surface around local Y axis with caps.
    fn add_lathe(
        &mut self,
        xf: Mat4,
        profile: &[(f32, f32)], // (radius, y)
        radial_segs: u32,
        flutes: u32,
        flute_amp: f32,
        mat: f32,
    ) {
        if profile.len() < 2 {
            return;
        }
        let nmat = Mat3::from_mat4(xf).inverse().transpose();
        let rows = profile.len();
        let base = self.positions.len() as u32;
        for (ri, &(r_base, y)) in profile.iter().enumerate() {
            let prev = profile[ri.saturating_sub(1)];
            let next = profile[(ri + 1).min(rows - 1)];
            let dr = next.0 - prev.0;
            let dy = (next.1 - prev.1).max(1e-4);
            for ci in 0..radial_segs {
                let u = ci as f32 / radial_segs as f32;
                let ang = u * TAU;
                let (s, c) = ang.sin_cos();
                let flute = if flutes > 0 {
                    (ang * flutes as f32).cos() * flute_amp
                } else {
                    0.0
                };
                let r = (r_base + flute).max(0.001);
                let lp = Vec3::new(c * r, y, s * r);
                let ln = Vec3::new(c * dy, -dr, s * dy).normalize_or_zero();
                self.push_v(xf.transform_point3(lp), nmat * ln, mat, y);
            }
        }
        for ri in 0..(rows - 1) as u32 {
            for ci in 0..radial_segs {
                let nc = (ci + 1) % radial_segs;
                let a = base + ri * radial_segs + ci;
                let b = base + ri * radial_segs + nc;
                let c = base + (ri + 1) * radial_segs + nc;
                let d = base + (ri + 1) * radial_segs + ci;
                self.push_quad(a, b, c, d);
            }
        }
        // Bottom & top flat caps
        for &(cap_r, cap_y, ny) in &[
            (profile[0].0, profile[0].1, -1.0f32),
            (profile[rows - 1].0, profile[rows - 1].1, 1.0f32),
        ] {
            if cap_r <= 0.002 {
                continue;
            }
            let wn = (nmat * Vec3::new(0.0, ny, 0.0)).normalize_or_zero();
            let center = self.push_v(xf.transform_point3(Vec3::new(0.0, cap_y, 0.0)), wn, mat, cap_y);
            let ring = self.positions.len() as u32;
            for ci in 0..radial_segs {
                let ang = (ci as f32 / radial_segs as f32) * TAU;
                let (s, c) = ang.sin_cos();
                self.push_v(
                    xf.transform_point3(Vec3::new(c * cap_r, cap_y, s * cap_r)),
                    wn,
                    mat,
                    cap_y,
                );
            }
            for ci in 0..radial_segs {
                let nc = (ci + 1) % radial_segs;
                if ny > 0.0 {
                    self.indices.extend_from_slice(&[center, ring + nc, ring + ci]);
                } else {
                    self.indices.extend_from_slice(&[center, ring + ci, ring + nc]);
                }
            }
        }
    }

    /// Add a beveled cylinder connecting world-space `p0 -> p1` (for suspension stay cables & trusses).
    fn add_strut(&mut self, p0: Vec3, p1: Vec3, radius: f32, segs: u32, mat: f32) {
        let dir = p1 - p0;
        let len = dir.length();
        if len < 1e-4 {
            return;
        }
        let rot = Quat::from_rotation_arc(Vec3::Y, dir / len);
        let xf = Mat4::from_rotation_translation(rot, p0);
        self.add_lathe(xf, &[(radius, 0.0), (radius, len)], segs, 0, 0.0, mat);
    }

    /// Add a high-resolution beveled torus ring in XZ plane around origin.
    fn add_torus(
        &mut self,
        xf: Mat4,
        major_r: f32,
        minor_r: f32,
        major_segs: u32,
        minor_segs: u32,
        main_mat: f32,
        trim_mat: f32,
    ) {
        let nmat = Mat3::from_mat4(xf).inverse().transpose();
        let base = self.positions.len() as u32;
        for i in 0..major_segs {
            let u = i as f32 / major_segs as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            let rad_dir = Vec3::new(ct, 0.0, st);
            for j in 0..minor_segs {
                let phi = (j as f32 / minor_segs as f32) * TAU;
                let (sp, cp) = phi.sin_cos();
                let n_local = rad_dir * cp + Vec3::Y * sp;
                let p_local = rad_dir * major_r + n_local * minor_r;
                let mat = if sp.abs() > 0.72 { trim_mat } else { main_mat };
                self.push_v(xf.transform_point3(p_local), nmat * n_local, mat, u * 6.0);
            }
        }
        for i in 0..major_segs {
            let ni = (i + 1) % major_segs;
            for j in 0..minor_segs {
                let nj = (j + 1) % minor_segs;
                let a = base + i * minor_segs + j;
                let b = base + ni * minor_segs + j;
                let c = base + ni * minor_segs + nj;
                let d = base + i * minor_segs + nj;
                self.push_quad(a, b, c, d);
            }
        }
    }

    /// Add a thick annular ring (washer/deck) between `r_in` and `r_out`, `y0..y1`.
    fn add_annulus(
        &mut self,
        xf: Mat4,
        r_in: f32,
        r_out: f32,
        y0: f32,
        y1: f32,
        segs: u32,
        top_mat: f32,
        side_mat: f32,
    ) {
        let nmat = Mat3::from_mat4(xf).inverse().transpose();
        // Top & bottom annular faces
        for &(y, ny) in &[(y1, 1.0f32), (y0, -1.0f32)] {
            let wn = (nmat * Vec3::new(0.0, ny, 0.0)).normalize_or_zero();
            let base = self.positions.len() as u32;
            for i in 0..segs {
                let a = (i as f32 / segs as f32) * TAU;
                let (s, c) = a.sin_cos();
                self.push_v(xf.transform_point3(Vec3::new(c * r_in, y, s * r_in)), wn, top_mat, 0.0);
                self.push_v(xf.transform_point3(Vec3::new(c * r_out, y, s * r_out)), wn, top_mat, 1.0);
            }
            for i in 0..segs {
                let ni = (i + 1) % segs;
                let a0 = base + i * 2;
                let a1 = a0 + 1;
                let b0 = base + ni * 2;
                let b1 = b0 + 1;
                if ny > 0.0 {
                    self.push_quad(a0, b0, b1, a1);
                } else {
                    self.push_quad(a0, a1, b1, b0);
                }
            }
        }
        // Outer & inner cylindrical walls
        for &(r, n_sign) in &[(r_out, 1.0f32), (r_in, -1.0f32)] {
            let base = self.positions.len() as u32;
            for i in 0..segs {
                let a = (i as f32 / segs as f32) * TAU;
                let (s, c) = a.sin_cos();
                let wn = (nmat * Vec3::new(c * n_sign, 0.0, s * n_sign)).normalize_or_zero();
                self.push_v(xf.transform_point3(Vec3::new(c * r, y0, s * r)), wn, side_mat, 0.0);
                self.push_v(xf.transform_point3(Vec3::new(c * r, y1, s * r)), wn, side_mat, 1.0);
            }
            for i in 0..segs {
                let ni = (i + 1) % segs;
                let a0 = base + i * 2;
                let a1 = a0 + 1;
                let b0 = base + ni * 2;
                let b1 = b0 + 1;
                if n_sign > 0.0 {
                    self.push_quad(a0, b0, b1, a1);
                } else {
                    self.push_quad(a0, a1, b1, b0);
                }
            }
        }
    }

    fn finish(self, name: &str) -> MeshAsset {
        let mut m = MeshAsset {
            name: name.into(),
            positions: self.positions,
            normals: self.normals,
            uvs: self.uvs,
            joints: Vec::new(),
            weights: Vec::new(),
            indices: self.indices,
            bounds_center: [0.0; 3],
            bounds_radius: 0.0,
            clod_streams: None,
            clod_paging: None,
            pages_path: None,
            plant: None,
        };
        m.compute_bounds();
        m
    }
}

/// 1. Precision Beveled Involute Clockwork Gearwheel (walking deck + 24 sculpted teeth + 8 arched spokes + sapphire axle).
pub fn build_clockwork_gear(teeth: u32, radius: f32, thickness: f32) -> MeshAsset {
    let mut s = Sculptor::new(8000);
    let half_t = thickness * 0.5;

    // Main Marble walking ring + sunken Basalt inner channel + Gold trim rings
    s.add_annulus(Mat4::IDENTITY, radius * 0.62, radius * 0.90, -half_t, half_t, 96, MAT_MARBLE, MAT_BRONZE);
    s.add_annulus(Mat4::IDENTITY, radius * 0.56, radius * 0.63, -half_t * 0.9, half_t * 1.06, 96, MAT_GOLD, MAT_GOLD);
    s.add_annulus(Mat4::IDENTITY, radius * 0.88, radius * 0.94, -half_t * 1.04, half_t * 1.08, 96, MAT_BRONZE, MAT_GOLD);
    s.add_torus(
        Mat4::from_translation(Vec3::Y * half_t),
        radius * 0.76,
        0.10,
        96,
        12,
        MAT_GOLD,
        MAT_BRONZE,
    );

    // 24 Involute-profile sculpted gear teeth around perimeter
    let tooth_w = (TAU * radius * 0.92 / teeth as f32) * 0.44;
    let tooth_len = radius * 0.14;
    for i in 0..teeth {
        let a = (i as f32 / teeth as f32) * TAU;
        let rot = Quat::from_rotation_y(-a);
        // Base flange (Bronze) + beveled outer tip (Gold)
        let p_base = rot * Vec3::new(radius * 0.96, 0.0, 0.0);
        s.add_box(
            Mat4::from_rotation_translation(rot, p_base),
            Vec3::new(tooth_len * 0.55, half_t * 0.92, tooth_w * 0.55),
            MAT_BRONZE,
        );
        let p_tip = rot * Vec3::new(radius * 0.96 + tooth_len * 0.45, 0.0, 0.0);
        s.add_box(
            Mat4::from_rotation_translation(rot, p_tip),
            Vec3::new(tooth_len * 0.38, half_t * 0.76, tooth_w * 0.36),
            MAT_GOLD,
        );
    }

    // 8 Heavy Bronze spokes with Gold bevel ribs
    let spoke_len = radius * 0.60;
    for k in 0..8 {
        let a = (k as f32 / 8.0) * TAU;
        let rot = Quat::from_rotation_y(a);
        let mid = rot * Vec3::new(spoke_len * 0.5, 0.0, 0.0);
        s.add_box(
            Mat4::from_rotation_translation(rot, mid),
            Vec3::new(spoke_len * 0.52, half_t * 0.68, 0.55),
            MAT_BRONZE,
        );
        let rib = rot * Vec3::new(spoke_len * 0.5, half_t * 0.74, 0.0);
        s.add_box(
            Mat4::from_rotation_translation(rot, rib),
            Vec3::new(spoke_len * 0.48, 0.12, 0.24),
            MAT_GOLD,
        );
    }

    // Stepped central hub (Basalt base + Gold collar + Sapphire crystal cap)
    s.add_lathe(
        Mat4::IDENTITY,
        &[
            (radius * 0.24, -half_t * 1.3),
            (radius * 0.24, half_t * 1.1),
            (radius * 0.20, half_t * 1.35),
            (radius * 0.14, half_t * 1.45),
        ],
        48,
        12,
        0.04,
        MAT_BASALT,
    );
    s.add_lathe(
        Mat4::IDENTITY,
        &[
            (radius * 0.15, half_t * 1.35),
            (radius * 0.13, half_t * 1.80),
            (radius * 0.06, half_t * 2.20),
            (0.01, half_t * 2.45),
        ],
        32,
        0,
        0.0,
        MAT_SAPPHIRE,
    );
    s.add_torus(
        Mat4::from_translation(Vec3::Y * (half_t * 1.42)),
        radius * 0.17,
        0.16,
        48,
        14,
        MAT_GOLD,
        MAT_GOLD,
    );

    s.finish("clockwork_gear")
}

/// 2. Monumental Cable-Stayed Skybridge Arch Pylon (26m tall twin fluted marble towers + 16 bronze tension cables).
pub fn build_skybridge_pylon() -> MeshAsset {
    let mut s = Sculptor::new(9000);

    // Twin fluted classical Marble piers at x = +-11.2m
    for sign in [-1.0f32, 1.0] {
        let px = sign * 11.2;
        // Heavy stepped Basalt & Imperial Porphyry pedestal
        s.add_box(
            Mat4::from_translation(Vec3::new(px, 0.9, 0.0)),
            Vec3::new(2.05, 1.0, 2.45),
            MAT_BASALT,
        );
        s.add_box(
            Mat4::from_translation(Vec3::new(px, 2.15, 0.0)),
            Vec3::new(1.85, 0.35, 2.22),
            MAT_PORPHYRY,
        );
        s.add_box(
            Mat4::from_translation(Vec3::new(px, 2.7, 0.0)),
            Vec3::new(1.7, 0.32, 2.0),
            MAT_GOLD,
        );
        // Tall fluted Marble shaft (y = 3.0..21.5m)
        s.add_lathe(
            Mat4::from_translation(Vec3::new(px, 0.0, 0.0)),
            &[
                (1.45, 2.9),
                (1.28, 3.8),
                (1.16, 12.0),
                (1.06, 20.2),
                (1.38, 21.4),
                (1.52, 22.0),
            ],
            36,
            16,
            0.055,
            MAT_MARBLE,
        );
        // Gilded crown finial & Sapphire lantern crest (y = 22..27m)
        s.add_lathe(
            Mat4::from_translation(Vec3::new(px, 0.0, 0.0)),
            &[
                (1.42, 22.0),
                (0.92, 23.2),
                (0.55, 24.4),
                (0.18, 26.2),
                (0.01, 27.6),
            ],
            28,
            0,
            0.0,
            MAT_GOLD,
        );
        s.add_torus(
            Mat4::from_translation(Vec3::new(px, 23.2, 0.0)),
            1.05,
            0.14,
            32,
            10,
            MAT_SAPPHIRE,
            MAT_GOLD,
        );

        // 8 Fanning Bronze Suspension Stay-Cables per tower (4 forward +Z, 4 backward -Z)
        for c_idx in 0..4usize {
            let anchor_y = 14.5 + c_idx as f32 * 2.2;
            let deck_z = 6.5 + c_idx as f32 * 4.8;
            for z_dir in [-1.0f32, 1.0] {
                let top = Vec3::new(px, anchor_y, z_dir * 0.55);
                let bot = Vec3::new(px, 0.35, z_dir * deck_z);
                s.add_strut(top, bot, 0.11, 10, MAT_BRONZE);
                // Gold cable anchor collar on parapet
                s.add_box(
                    Mat4::from_translation(bot + Vec3::Y * 0.35),
                    Vec3::new(0.28, 0.35, 0.28),
                    MAT_GOLD,
                );
            }
        }
    }

    // Overhead Vaulted Archway & Cross-Entablature connecting both towers (x = -11.2..+11.2, y = 17..23m)
    let arch_segs = 28u32;
    let span_r = 10.6f32;
    for i in 0..arch_segs {
        let t0 = i as f32 / arch_segs as f32;
        let t1 = (i + 1) as f32 / arch_segs as f32;
        let a0 = PI * (0.14 + 0.72 * t0);
        let a1 = PI * (0.14 + 0.72 * t1);
        let p0 = Vec3::new(a0.cos() * span_r, 11.8 + a0.sin() * 9.8, 0.0);
        let p1 = Vec3::new(a1.cos() * span_r, 11.8 + a1.sin() * 9.8, 0.0);
        s.add_strut(p0, p1, 0.58, 12, MAT_MARBLE);
        s.add_strut(p0 + Vec3::Y * 0.75, p1 + Vec3::Y * 0.75, 0.22, 10, MAT_GOLD);
    }
    // Upper horizontal Gold/Bronze tie beam + central medallion crest
    s.add_box(
        Mat4::from_translation(Vec3::new(0.0, 21.8, 0.0)),
        Vec3::new(11.4, 0.48, 0.85),
        MAT_BRONZE,
    );
    s.add_box(
        Mat4::from_translation(Vec3::new(0.0, 22.4, 0.0)),
        Vec3::new(11.6, 0.22, 1.05),
        MAT_GOLD,
    );
    s.add_torus(
        Mat4::from_rotation_translation(
            Quat::from_rotation_x(PI * 0.5),
            Vec3::new(0.0, 21.8, 0.0),
        ),
        2.1,
        0.24,
        40,
        12,
        MAT_GOLD,
        MAT_SAPPHIRE,
    );

    s.finish("skybridge_pylon")
}

/// 3. Grand Skybridge Deck Segment (marble deck + gilded inlays + side parapets + under-deck gothic ribs).
pub fn build_skybridge_deck_segment(length: f32, width: f32) -> MeshAsset {
    let mut s = Sculptor::new(4000);
    let hl = length * 0.5;
    let hw = width * 0.5;

    // Main Limestone/Marble bridge slab (top surface strictly at y = 0.0 for clean Mover/Physics grounding!)
    s.add_box(
        Mat4::from_translation(Vec3::new(0.0, -0.75, 0.0)),
        Vec3::new(hw, 0.75, hl),
        MAT_LIMESTONE,
    );
    // Raised central Marble promenade strip (y = 0.02) + twin Gold guide inlays
    s.add_box(
        Mat4::from_translation(Vec3::new(0.0, -0.02, 0.0)),
        Vec3::new(hw * 0.62, 0.05, hl),
        MAT_MARBLE,
    );
    for side in [-1.0f32, 1.0] {
        s.add_box(
            Mat4::from_translation(Vec3::new(side * hw * 0.64, 0.01, 0.0)),
            Vec3::new(0.24, 0.04, hl),
            MAT_GOLD,
        );
        // Outer Basalt structural girder & Bronze parapet rail
        s.add_box(
            Mat4::from_translation(Vec3::new(side * (hw - 0.55), -1.1, 0.0)),
            Vec3::new(0.65, 1.35, hl),
            MAT_BASALT,
        );
        s.add_box(
            Mat4::from_translation(Vec3::new(side * (hw - 0.35), 1.05, 0.0)),
            Vec3::new(0.22, 0.14, hl),
            MAT_BRONZE,
        );
        s.add_box(
            Mat4::from_translation(Vec3::new(side * (hw - 0.35), 0.18, 0.0)),
            Vec3::new(0.32, 0.22, hl),
            MAT_MARBLE,
        );
        // Sculpted parapet balusters & gold finial posts every 4m
        let posts = (length / 4.0).round().max(2.0) as i32;
        for p in 0..=posts {
            let z = -hl + (p as f32 / posts as f32) * length;
            let is_major = p % 3 == 0;
            if is_major {
                s.add_box(
                    Mat4::from_translation(Vec3::new(side * (hw - 0.35), 0.72, z)),
                    Vec3::new(0.34, 0.72, 0.34),
                    MAT_MARBLE,
                );
                s.add_box(
                    Mat4::from_translation(Vec3::new(side * (hw - 0.35), 1.54, z)),
                    Vec3::new(0.22, 0.16, 0.22),
                    MAT_GOLD,
                );
            } else {
                s.add_lathe(
                    Mat4::from_translation(Vec3::new(side * (hw - 0.35), 0.25, z)),
                    &[(0.12, 0.0), (0.08, 0.35), (0.11, 0.75)],
                    10,
                    0,
                    0.0,
                    MAT_MARBLE,
                );
            }
        }
    }

    // Under-deck structural Basalt & Bronze cross-ribs
    let ribs = 5;
    for r in 0..ribs {
        let z = -hl * 0.8 + (r as f32 / (ribs - 1) as f32) * (length * 0.8);
        s.add_box(
            Mat4::from_translation(Vec3::new(0.0, -2.0, z)),
            Vec3::new(hw * 0.96, 0.55, 0.45),
            MAT_BASALT,
        );
    }

    s.finish("skybridge_deck")
}

/// 4. Sculpted Celestial Gyroscope Astrolabe Ring (spins above the North Dragon Sanctum).
pub fn build_celestial_gyroscope_ring(radius: f32, tube_r: f32) -> MeshAsset {
    let mut s = Sculptor::new(6000);
    s.add_torus(Mat4::IDENTITY, radius, tube_r, 84, 18, MAT_GOLD, MAT_BRONZE);
    s.add_torus(
        Mat4::IDENTITY,
        radius - tube_r * 1.45,
        tube_r * 0.38,
        84,
        12,
        MAT_BRONZE,
        MAT_GOLD,
    );
    // 24 radial degree-tick notches + 4 cardinal Sapphire gem housings
    for i in 0..24u32 {
        let a = (i as f32 / 24.0) * TAU;
        let rot = Quat::from_rotation_y(-a);
        let is_cardinal = i % 6 == 0;
        let r_mid = radius + if is_cardinal { tube_r * 0.65 } else { -tube_r * 0.85 };
        let half = if is_cardinal {
            Vec3::new(tube_r * 1.15, tube_r * 1.15, tube_r * 1.15)
        } else {
            Vec3::new(tube_r * 0.65, tube_r * 0.35, tube_r * 0.25)
        };
        s.add_box(
            Mat4::from_rotation_translation(rot, rot * Vec3::new(r_mid, 0.0, 0.0)),
            half,
            if is_cardinal { MAT_SAPPHIRE } else { MAT_GOLD },
        );
    }
    s.finish("celestial_gyroscope_ring")
}

/// 5. Faceted Floating Sky-Island (flat terraced Limestone/Marble plateau top + tapered rocky Basalt crags below).
pub fn build_floating_island(radius: f32, depth: f32, seed: u64) -> MeshAsset {
    let mut s = Sculptor::new(4000);
    let rings = 14usize;
    let segs = 40u32;

    let hash_n = |ang: f32, t: f32| -> f32 {
        let k = (seed % 97) as f32 * 0.13;
        0.16 * (ang * 3.0 + k + t * 2.1).sin()
            + 0.10 * (ang * 7.0 - k * 1.7 + t * 5.0).cos()
            + 0.06 * (ang * 11.0 + t * 8.0).sin()
    };

    // Flat walkable terraced plateau top at y = 0.0 (Marble center + Limestone border)
    s.add_annulus(Mat4::IDENTITY, 0.01, radius * 0.82, -0.45, 0.0, segs, MAT_LIMESTONE, MAT_LIMESTONE);
    s.add_annulus(Mat4::IDENTITY, radius * 0.82, radius * 0.98, -0.55, -0.05, segs, MAT_MARBLE, MAT_BASALT);
    s.add_torus(
        Mat4::from_translation(Vec3::Y * 0.02),
        radius * 0.84,
        0.18,
        segs,
        10,
        MAT_GOLD,
        MAT_BRONZE,
    );

    // Craggy tapered basalt/limestone rocky underside suspending the island over the sky abyss
    let base = s.positions.len() as u32;
    for r_idx in 0..=rings {
        let t = r_idx as f32 / rings as f32; // 0 = rim, 1 = bottom stalactite tip
        let y = -0.55 - depth * t.powf(1.22);
        let taper = (1.0 - t).powf(0.78);
        for ci in 0..segs {
            let ang = (ci as f32 / segs as f32) * TAU;
            let (sa, ca) = ang.sin_cos();
            let noise = if r_idx == 0 || r_idx == rings {
                0.0
            } else {
                hash_n(ang, t)
            };
            let r = (radius * 0.98 * taper * (1.0 + noise)).max(0.05);
            let mat = if t < 0.25 {
                MAT_LIMESTONE
            } else if t > 0.84 {
                MAT_SAPPHIRE
            } else {
                MAT_BASALT
            };
            let n = Vec3::new(ca * 0.85, -0.52, sa * 0.85).normalize();
            s.push_v(Vec3::new(ca * r, y, sa * r), n, mat, t);
        }
    }
    for r_idx in 0..rings as u32 {
        for ci in 0..segs {
            let nc = (ci + 1) % segs;
            let a = base + r_idx * segs + ci;
            let b = base + r_idx * segs + nc;
            let c = base + (r_idx + 1) * segs + nc;
            let d = base + (r_idx + 1) * segs + ci;
            s.push_quad(a, d, c, b);
        }
    }

    s.finish("floating_island")
}

/// 6. Chamfered Multi-Material Monolith (for Domino slabs, Parkour hurdle walls, and stacked crystal blocks).
pub fn build_beveled_monolith(main_mat: f32, trim_mat: f32) -> MeshAsset {
    let mut s = Sculptor::new(256);
    // Core slab + recessed gold/bronze top & bottom decorative bands
    s.add_box(Mat4::IDENTITY, Vec3::new(0.48, 0.48, 0.48), main_mat);
    s.add_box(
        Mat4::from_translation(Vec3::new(0.0, 0.44, 0.0)),
        Vec3::new(0.50, 0.06, 0.50),
        trim_mat,
    );
    s.add_box(
        Mat4::from_translation(Vec3::new(0.0, -0.44, 0.0)),
        Vec3::new(0.50, 0.06, 0.50),
        trim_mat,
    );
    s.finish("beveled_monolith")
}

/// 7. Sloped Kinetic Sphere Launch Ramp with Bronze/Gold Guardrails.
pub fn build_kinetic_launch_ramp(length: f32, width: f32, rise: f32) -> MeshAsset {
    let mut s = Sculptor::new(1024);
    let pitch = (rise / length).atan();
    let slope_len = length.hypot(rise);
    let rot = Quat::from_rotation_x(pitch);
    let mid = Vec3::new(0.0, rise * 0.5, 0.0);

    // Main sloped track
    s.add_box(
        Mat4::from_rotation_translation(rot, mid),
        Vec3::new(width * 0.5, 0.25, slope_len * 0.5),
        MAT_BASALT,
    );
    // Gold centerline inlay
    s.add_box(
        Mat4::from_rotation_translation(rot, mid + rot * Vec3::new(0.0, 0.26, 0.0)),
        Vec3::new(0.28, 0.03, slope_len * 0.5),
        MAT_GOLD,
    );
    // Twin Bronze guardrails keeping heavy rolling spheres on track
    for side in [-1.0f32, 1.0] {
        s.add_box(
            Mat4::from_rotation_translation(rot, mid + rot * Vec3::new(side * (width * 0.5 - 0.16), 0.52, 0.0)),
            Vec3::new(0.18, 0.36, slope_len * 0.5),
            MAT_BRONZE,
        );
    }
    // Support pillars under elevated launch end
    for side in [-1.0f32, 1.0] {
        s.add_box(
            Mat4::from_translation(Vec3::new(side * (width * 0.42), rise * 0.48, -length * 0.44)),
            Vec3::new(0.38, rise * 0.48, 0.38),
            MAT_MARBLE,
        );
    }

    s.finish("kinetic_launch_ramp")
}

/// 8. Lightweight HLOD Proxy Floating Island (exact silhouette & palette of `build_floating_island`
///    with crisp faceted outward rock normals + steep sun-catching Limestone upper cliff collar so
///    distant low-poly islands participate fully in directional sunlight, far shadows & beacon lights!).
pub fn build_proxy_floating_island(radius: f32, depth: f32) -> MeshAsset {
    let mut s = Sculptor::new(420);
    let segs = 12u32;

    // 1. Walkable flat Marble/Limestone plateau top (`y = 0.0`, upward `+Y` normal catches full sun & shadows!)
    let top_center = s.push_v(Vec3::new(0.0, 0.02, 0.0), Vec3::Y, MAT_MARBLE, 0.0);
    let mut rim_top = Vec::with_capacity(segs as usize);
    let mut rim_gold = Vec::with_capacity(segs as usize);
    let mut cliff_mid = Vec::with_capacity(segs as usize);
    let mut crag_low = Vec::with_capacity(segs as usize);
    let tip = Vec3::new(0.0, -depth, 0.0);

    for i in 0..segs {
        let a = (i as f32 / segs as f32) * TAU;
        let (sa, ca) = a.sin_cos();
        let jag = 1.0 + 0.07 * (a * 3.0).sin() + 0.05 * (a * 5.0).cos();
        let r0 = radius * 0.99;
        let r1 = radius * 0.94 * jag; // steep sun-catching upper Limestone cliff!
        let r2 = radius * 0.48 * (1.0 - 0.08 * (a * 3.0).cos());
        rim_top.push(Vec3::new(ca * r0, 0.0, sa * r0));
        rim_gold.push(Vec3::new(ca * (r0 * 1.01), 0.24, sa * (r0 * 1.01)));
        cliff_mid.push(Vec3::new(ca * r1, -depth * 0.22, sa * r1));
        crag_low.push(Vec3::new(ca * r2, -depth * 0.64, sa * r2));
    }

    // Flat walkable Marble plateau cap
    let top_ring = s.positions.len() as u32;
    for &p in &rim_top {
        s.push_v(Vec3::new(p.x, 0.02, p.z), Vec3::Y, MAT_MARBLE, 0.0);
    }
    for i in 0..segs {
        let ni = (i + 1) % segs;
        s.indices.extend_from_slice(&[top_center, top_ring + ni, top_ring + i]);
    }

    // Faceted Gold trim lip + Steep Limestone upper cliffs (near-horizontal normals -> strong N·L sunlight!)
    // + Faceted Basalt crags + Sapphire crystal tip
    for i in 0..segs as usize {
        let ni = (i + 1) % segs as usize;
        let radial_dir = (rim_top[i] + rim_top[ni]).normalize_or_zero();

        // Gleaming Gold rim parapet strip
        s.push_faceted_quad(
            rim_top[i],
            rim_top[ni],
            rim_gold[ni],
            rim_gold[i],
            radial_dir,
            MAT_GOLD,
        );
        // Steep Limestone upper cliff collar (catches vivid sunlight on sunward side, deep shadow on leeward side!)
        s.push_faceted_quad(
            cliff_mid[i],
            cliff_mid[ni],
            rim_top[ni],
            rim_top[i],
            radial_dir - Vec3::Y * 0.22,
            MAT_LIMESTONE,
        );
        // Mid tapered Basalt rocky crags
        s.push_faceted_quad(
            crag_low[i],
            crag_low[ni],
            cliff_mid[ni],
            cliff_mid[i],
            radial_dir - Vec3::Y * 0.55,
            MAT_BASALT,
        );
        // Bottom Sapphire crystal stalactite tip
        s.push_faceted_tri(
            tip,
            crag_low[ni],
            crag_low[i],
            radial_dir - Vec3::Y * 0.72,
            MAT_SAPPHIRE,
        );
    }

    s.finish("proxy_floating_island")
}

/// 9. Lightweight HLOD Proxy Tree Canopy & Trunk (multi-cluster faceted polyhedral foliage matching
///    Banyan / Pine `.clod` silhouettes with outward face normals so sunlight, shadows & beacon lights
///    illuminate every low-poly canopy cleanly!).
pub fn build_proxy_tree(is_banyan: bool) -> (MeshAsset, MeshAsset) {
    let mut trunk = Sculptor::new(96);
    let mut canopy = Sculptor::new(220);
    if is_banyan {
        // Faceted 6-sided banyan trunk
        let segs = 6usize;
        let mut r_bot = Vec::with_capacity(segs);
        let mut r_top = Vec::with_capacity(segs);
        for i in 0..segs {
            let a = (i as f32 / segs as f32) * TAU;
            r_bot.push(Vec3::new(a.cos() * 0.95, 0.0, a.sin() * 0.95));
            r_top.push(Vec3::new(a.cos() * 0.42, 4.9, a.sin() * 0.42));
        }
        for i in 0..segs {
            let ni = (i + 1) % segs;
            let rad = (r_bot[i] + r_bot[ni]).normalize_or_zero();
            trunk.push_faceted_quad(r_bot[i], r_bot[ni], r_top[ni], r_top[i], rad, MAT_BRONZE);
        }
        // Broad layered faceted umbrella crown (central dome + 3 flanking bough lobes!)
        canopy.add_faceted_crown(Vec3::new(0.0, 6.0, 0.0), 4.6, 2.2, 4.6, 7, MAT_JADE, 0.0);
        for k in 0..3 {
            let a = (k as f32 / 3.0) * TAU + 0.4;
            canopy.add_faceted_crown(
                Vec3::new(a.cos() * 2.4, 5.1, a.sin() * 2.4),
                2.9,
                1.6,
                2.9,
                6,
                MAT_JADE,
                a,
            );
        }
    } else {
        // Faceted 6-sided imperial pine trunk
        let segs = 6usize;
        let mut r_bot = Vec::with_capacity(segs);
        let mut r_top = Vec::with_capacity(segs);
        for i in 0..segs {
            let a = (i as f32 / segs as f32) * TAU;
            r_bot.push(Vec3::new(a.cos() * 0.48, 0.0, a.sin() * 0.48));
            r_top.push(Vec3::new(a.cos() * 0.18, 6.4, a.sin() * 0.18));
        }
        for i in 0..segs {
            let ni = (i + 1) % segs;
            let rad = (r_bot[i] + r_bot[ni]).normalize_or_zero();
            trunk.push_faceted_quad(r_bot[i], r_bot[ni], r_top[ni], r_top[i], rad, MAT_BRONZE);
        }
        // 3 stacked faceted coniferous tiers catching sun & sky IBL across every stepped tier!
        canopy.add_faceted_crown(Vec3::new(0.0, 4.1, 0.0), 3.3, 1.5, 3.3, 7, MAT_JADE, 0.0);
        canopy.add_faceted_crown(Vec3::new(0.0, 6.0, 0.0), 2.5, 1.5, 2.5, 7, MAT_JADE, 0.45);
        canopy.add_faceted_crown(Vec3::new(0.0, 7.8, 0.0), 1.6, 1.4, 1.6, 6, MAT_JADE, 0.9);
    }
    (trunk.finish("proxy_tree_trunk"), canopy.finish("proxy_tree_canopy"))
}

/// 10. Lightweight HLOD Proxy Monument Silhouette (faceted octagonal Spire / beveled Obelisk with
///     crisp outward normals so distant monuments gleam in sunlight, cast far shadows & catch beacon light!).
pub fn build_proxy_monument(is_spire: bool) -> MeshAsset {
    let mut s = Sculptor::new(200);
    if is_spire {
        let segs = 8usize;
        let rings: [(f32, f32, f32); 4] = [
            (2.8, 0.0, MAT_LIMESTONE),
            (2.4, 2.0, MAT_LIMESTONE),
            (1.15, 2.4, MAT_MARBLE),
            (0.32, 11.8, MAT_MARBLE),
        ];
        let mut pts: Vec<Vec<Vec3>> = Vec::with_capacity(rings.len());
        for &(r, y, _) in &rings {
            let mut ring = Vec::with_capacity(segs);
            for i in 0..segs {
                let a = (i as f32 / segs as f32) * TAU;
                ring.push(Vec3::new(a.cos() * r, y, a.sin() * r));
            }
            pts.push(ring);
        }
        for ri in 0..(rings.len() - 1) {
            let mat = rings[ri + 1].2;
            for i in 0..segs {
                let ni = (i + 1) % segs;
                let rad = (pts[ri][i] + pts[ri][ni]).normalize_or_zero();
                s.push_faceted_quad(pts[ri][i], pts[ri][ni], pts[ri + 1][ni], pts[ri + 1][i], rad + Vec3::Y * 0.25, mat);
            }
        }
        let apex = Vec3::new(0.0, 13.8, 0.0);
        let top_ring = &pts[rings.len() - 1];
        for i in 0..segs {
            let ni = (i + 1) % segs;
            let rad = (top_ring[i] + top_ring[ni]).normalize_or_zero();
            s.push_faceted_tri(apex, top_ring[ni], top_ring[i], rad + Vec3::Y * 0.4, MAT_GOLD);
        }
        s.add_torus(
            Mat4::from_rotation_translation(Quat::from_rotation_x(PI * 0.5), Vec3::new(0.0, 6.2, 0.0)),
            3.4,
            0.26,
            16,
            6,
            MAT_GOLD,
            MAT_GOLD,
        );
    } else {
        // Faceted 4-sided classic obelisk with Gold pyramidion apex
        let segs = 4usize;
        let make_sq = |r: f32, y: f32| -> [Vec3; 4] {
            [
                Vec3::new(r, y, r),
                Vec3::new(-r, y, r),
                Vec3::new(-r, y, -r),
                Vec3::new(r, y, -r),
            ]
        };
        let b0 = make_sq(1.45, 0.0);
        let b1 = make_sq(1.10, 1.4);
        let t0 = make_sq(0.72, 9.4);
        let apex = Vec3::new(0.0, 11.2, 0.0);
        for i in 0..segs {
            let ni = (i + 1) % segs;
            let rad = (b0[i] + b0[ni]).normalize_or_zero();
            s.push_faceted_quad(b0[i], b0[ni], b1[ni], b1[i], rad, MAT_LIMESTONE);
            s.push_faceted_quad(b1[i], b1[ni], t0[ni], t0[i], rad, MAT_MARBLE);
            s.push_faceted_tri(apex, t0[ni], t0[i], rad + Vec3::Y * 0.5, MAT_GOLD);
        }
    }
    s.finish("proxy_monument")
}
