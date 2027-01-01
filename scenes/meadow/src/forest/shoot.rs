//! Botanical shoots in a local frame: X spans the fan, Y follows its stem,
//! Z gives leaves depth. Orthographic coverage comes from these same triangles.
use super::{
    Finish, MeshAcc, Plant,
    botany::{Blade, lance},
    surfaces::{self, PlantMaps},
};
use crate::{
    det_rand,
    textures::{build_rgba8_texture, rgb_opaque},
};
use engine_sim::authoring::{AssetRegistry, TextureAsset};
use glam::{Vec2, Vec3};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Spruce,
    Fir,
    Birch,
    Oak,
}

pub(super) struct Shoot {
    mesh: MeshAcc,
    fork: Vec3,
    full: PlantMaps,
    projection: PlantMaps,
}

impl Shoot {
    pub(super) fn new(assets: &AssetRegistry, kind: Kind) -> Self {
        let (key, mut seed) = match kind {
            Kind::Spruce => ("spruce", 341),
            Kind::Fir => ("fir", 3137),
            Kind::Birch => ("birch", 8392),
            Kind::Oak => ("oak", 972),
        };
        let mut mesh = MeshAcc::default();
        let conifer = matches!(kind, Kind::Spruce | Kind::Fir);
        let tip = Vec3::new(0.015, 0.915, 0.026);
        let mut stem = vec![(Vec3::ZERO, 0.009)];
        let branches = if conifer { 20 } else { 9 };
        for i in 0..branches {
            let t = (i as f32 + 0.27 + 0.39 * det_rand(&mut seed)) / branches as f32;
            let sign = if i % 2 == 0 { 1. } else { -1. };
            let a = tip * (t * 0.92);
            stem.push((a, 0.009 * (1. - 0.74 * t)));
            let span = (0.38 - 0.26 * t * t) * (0.75 + 0.25 * det_rand(&mut seed));
            let b = a + Vec3::new(
                sign * span,
                0.09 + 0.14 * (1. - t),
                (det_rand(&mut seed) - 0.54) * span * 0.63,
            );
            if conifer {
                twig(
                    &mut mesh,
                    &[(a, 0.004), (a.lerp(b, 0.5), 0.0026), (b, 0.001)],
                );
                needles(&mut mesh, a, b, kind, &mut seed);
            } else {
                leaves(&mut mesh, a, b, kind, &mut seed);
            }
        }
        stem.push((tip, 0.0017));
        twig(&mut mesh, &stem);
        let extent = mesh
            .pos
            .iter()
            .fold(Vec3::ZERO, |a, &p| a.max(Vec3::from_array(p).abs()));
        let fit = (0.49 / extent.x).min(0.99 / extent.y).min(1.);
        for p in &mut mesh.pos {
            *p = (Vec3::from_array(*p) * fit).to_array();
        }
        let map = build_rgba8_texture(key, 512, true, |u, v| {
            if u >= 0.9 {
                return rgb_opaque([0.79, 0.51, 0.27], 0.81 + 0.19 * v);
            }
            let w = (u / 0.88 * 2. - 1.).abs();
            let vein = v * 8. - w * 0.94;
            let rib = (1. - w * 27.).max(0.);
            let lace = (1. - 24. * (vein - vein.round()).abs()).max(0.);
            let fibre = (226. * u + 2. * (7. * v).sin()).sin();
            let shade = 0.68 + 0.24 * v + 0.07 * w + 0.26 * rib + 0.13 * lace + 0.025 * fibre;
            rgb_opaque([0.90, 1., 0.77], shade)
        });
        let projection = project(assets, &mesh, &map, key);
        let full = PlantMaps {
            albedo: assets.insert_named(&format!("forest/tex/{key}-blade"), map),
            normal: None,
        };
        Self {
            mesh,
            fork: stem[stem.len() / 2].0 * fit,
            full,
            projection,
        }
    }

    pub(super) fn finish(&self, assets: &AssetRegistry, name: &str, color: [f32; 3]) -> Finish {
        let mut blade = surfaces::foliage(&format!("{name}-blade"), color, self.full);
        blade.alpha_cutoff = 0.;
        blade.roughness = 0.69;
        let proxy = surfaces::foliage(name, color, self.projection);
        Finish {
            full: surfaces::register(assets, blade),
            reduced: surfaces::register(assets, proxy),
        }
    }

    /// Return the attachment point on the fitted, bent stem for secondary shoots.
    pub(super) fn attach(
        &self,
        plant: &mut Plant,
        base: Vec3,
        along: Vec3,
        half: Vec3,
        bow: f32,
    ) -> Vec3 {
        let width = 2. * half;
        let up = width.cross(along).normalize();
        let depth = along.length().min(width.length());
        // Apply the Jacobian cofactor to the normal at each point of the bent fan.
        let map = |p: Vec3, n: Vec3| {
            let dx = width - up * (depth * 0.92 * p.x);
            let dy = along + up * (bow * (4. - 8. * p.y));
            let dz = up * depth;
            let h = 4. * bow * p.y * (1. - p.y) - depth * 0.46 * p.x * p.x;
            let pos = base + width * p.x + along * p.y + up * h + dz * p.z;
            let normal = dy.cross(dz) * n.x + dz.cross(dx) * n.y + dx.cross(dy) * n.z;
            (pos, normal)
        };
        let first = plant.full.pos.len() as u32;
        for ((&p, &n), &uv) in self.mesh.pos.iter().zip(&self.mesh.nrm).zip(&self.mesh.uvs) {
            let (pos, normal) = map(Vec3::from_array(p), Vec3::from_array(n));
            plant.full.vertex(pos, normal, uv);
        }
        plant
            .full
            .idx
            .extend(self.mesh.idx.iter().map(|i| first + i));
        for j in 0..3 {
            let t = j as f32 * 0.5;
            let start = plant.reduced.pos.len() as u32;
            for x in [-0.5, 0., 0.5] {
                let (pos, normal) = map(Vec3::new(x, t, 0.), Vec3::Z);
                plant.reduced.vertex(pos, normal, [x + 0.5, t]);
            }
            if j != 0 {
                plant.reduced.join_rings(start, 3);
            }
        }
        map(self.fork, Vec3::Z).0
    }
}

fn twig(m: &mut MeshAcc, path: &[(Vec3, f32)]) {
    let first = m.pos.len();
    m.bough(path, 5, false);
    for uv in &mut m.uvs[first..] {
        *uv = [0.93 + 0.04 * uv[0], uv[1]];
    }
}

fn leaves(m: &mut MeshAcc, a: Vec3, b: Vec3, kind: Kind, seed: &mut u32) {
    let axis = (b - a).normalize();
    let side = axis.cross(Vec3::Z).normalize();
    let mut branch = vec![(a, 0.0035)];
    for i in 0..4 {
        let t = (i as f32 + 0.6 + det_rand(seed) * 0.34) * 0.25;
        let origin = a.lerp(b, t);
        branch.push((origin, 0.0035 * (1. - 0.76 * t)));
        let s = if i % 2 == 0 { 1. } else { -1. };
        let tilt = 0.85 * (det_rand(seed) - 0.46);
        let dir = (axis * (0.41 + t) + side * s + Vec3::Z * tilt).normalize();
        let across = dir.cross(Vec3::Z).normalize();
        let stem = origin + dir * 0.029;
        twig(m, &[(origin, 0.0019), (stem, 0.0009)]);
        let length = 0.123 + 0.075 * det_rand(seed);
        let oak = kind == Kind::Oak;
        let leaf = Blade {
            base: stem,
            span: dir * length,
            half: across * length * if oak { 0.29 } else { 0.36 },
            bend: length * (0.03 + 0.14 * det_rand(seed)),
            fold: 0.19 + det_rand(seed) * 0.23,
            twist: 1.58 * (det_rand(seed) - 0.5),
        };
        leaf.grow(
            m,
            if oak { 15 } else { 12 },
            |v| {
                if oak {
                    lance(v) * (0.52 + v * 0.58 + 0.23 * (4. * TAU * v).cos())
                } else {
                    (5.8 * v).sqrt() * (1. - v) * (1. + 0.105 * (5. * TAU * v).cos())
                }
            },
            |x, v| [0.44 + 0.41 * x, 0.015 + v * 0.97],
        );
    }
    branch.push((b, 0.00066));
    twig(m, &branch);
}

fn needles(m: &mut MeshAcc, a: Vec3, b: Vec3, kind: Kind, seed: &mut u32) {
    let axis = (b - a).normalize();
    let side = axis.cross(Vec3::Z).normalize();
    for j in 0..20 {
        let t = (j as f32 + det_rand(seed)) / 20.;
        let angle = if kind == Kind::Spruce {
            j as f32 * 2.39996
        } else {
            (j % 2) as f32 * std::f32::consts::PI + 0.48 * (det_rand(seed) - 0.5)
        };
        let dir = side * angle.cos() + axis.cross(side) * angle.sin();
        let length = (0.079 + 0.052 * det_rand(seed)) * (1. - 0.22 * t);
        let tangent = (dir + axis * (0.45 + t)).normalize();
        // Roll around the needle, keeping a visible width in the plane of
        // the shoot. A cross product with the stem makes flat fir needles
        // almost edge-on to the projected coverage texture.
        let roll = 0.56 * (det_rand(seed) - 0.5);
        let cross =
            glam::Quat::from_axis_angle(tangent, roll) * tangent.cross(Vec3::Z).normalize_or(side);
        let normal = cross.cross(tangent);
        let root = a.lerp(b, t);
        let elbow = root + tangent * length * 0.52 + normal * 0.005;
        let half = cross * (0.0085 + 0.003 * det_rand(seed));
        let i = m.vertex(root, normal - tangent * 0.08, [0.44, 0.04]);
        m.vertex(elbow - half, normal - cross * 0.31, [0.04, 0.51]);
        m.vertex(elbow + half, normal + cross * 0.31, [0.84, 0.51]);
        m.vertex(
            root + tangent * length,
            normal + tangent * 0.15,
            [0.44, 0.97],
        );
        m.idx.extend([i, i + 2, i + 1, i + 1, i + 2, i + 3]);
    }
}

/// Rasterize the actual shoot once in its own plane. The depth test also
/// selects the matching normal and bark or leaf colour at crossings.
fn project(assets: &AssetRegistry, mesh: &MeshAcc, map: &TextureAsset, key: &str) -> PlantMaps {
    const N: usize = 512;
    let mut pixels = [164, 189, 141, 0].repeat(N * N);
    let mut normals = [128, 128, 255, 255].repeat(N * N);
    let mut depth = vec![f32::NEG_INFINITY; N * N];
    for triangle in mesh.idx.as_chunks::<3>().0 {
        let ids = triangle.map(|i| i as usize);
        let p = ids.map(|i| Vec3::from_array(mesh.pos[i]));
        let [a, b, c] = p.map(|v| (v.truncate() + Vec2::X * 0.5) * N as f32);
        let area = (b - a).perp_dot(c - a);
        if area.abs() < 1e-6 {
            continue;
        }
        let lo = a.min(b).min(c).max(Vec2::ZERO).as_uvec2();
        let hi = a.max(b).max(c).ceil().min(Vec2::splat(N as f32)).as_uvec2();
        let uv = ids.map(|i| Vec2::from_array(mesh.uvs[i]));
        let ns = ids.map(|i| Vec3::from_array(mesh.nrm[i]));
        for y in lo.y..hi.y {
            for x in lo.x..hi.x {
                let q = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a;
                let v = q.perp_dot(c - a) / area;
                let w = (b - a).perp_dot(q) / area;
                let u = 1. - v - w;
                if u.min(v).min(w) < 0. {
                    continue;
                }
                let z = p[0].z * u + p[1].z * v + p[2].z * w;
                let i = y as usize * N + x as usize;
                if z <= depth[i] {
                    continue;
                }
                depth[i] = z;
                let tc = uv[0] * u + uv[1] * v + uv[2] * w;
                let col = (tc.x.rem_euclid(1.) * map.width as f32) as usize;
                let row = (tc.y.rem_euclid(1.) * map.height as f32) as usize;
                let j = (row * map.width as usize + col) * 4;
                pixels[i * 4..i * 4 + 4].copy_from_slice(&map.rgba8[j..j + 4]);
                let n = (ns[0] * u + ns[1] * v + ns[2] * w).normalize_or(Vec3::Z);
                let n = if n.z < 0. { -n } else { n };
                let enc = n * Vec3::new(0.5, -0.5, 0.5) + Vec3::splat(0.5);
                normals[i * 4..i * 4 + 4].copy_from_slice(&rgb_opaque(enc.to_array(), 1.));
            }
        }
    }
    let name = format!("forest/tex/{key}-projection");
    PlantMaps {
        albedo: assets.insert_named(
            &name,
            TextureAsset::new(key, N as u32, N as u32, true, pixels),
        ),
        normal: Some(assets.insert_named(
            &format!("{name}-normal"),
            TextureAsset::new(format!("{key}-normal"), N as u32, N as u32, false, normals),
        )),
    }
}
