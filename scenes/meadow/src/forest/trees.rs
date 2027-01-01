//! Tree forms share a root transform between the woody skeleton and the leaf sprays.
use super::{Part, radial, surfaces};
use crate::{assets::MeshAcc, det_rand};
use engine_sim::authoring::{
    AssetRegistry, EntityTags as T, FastGeoInstance, FastGeoPage, MeshFlags,
    skin_foliage_mesh_in_bounds,
};
use glam::{Quat, Vec3};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq)]
enum Species {
    Spruce,
    Fir,
    Birch,
    Oak,
}

pub(super) struct Tree {
    wood: Part,
    crown: Part,
}

impl Tree {
    pub(super) fn plant(&self, page: &mut FastGeoPage, root: Vec3, seed: &mut u32) {
        let height = 0.68 + 0.55 * det_rand(seed);
        let spread = height * (0.84 + 0.34 * det_rand(seed));
        let mut pose = FastGeoInstance {
            world_position: root.as_dvec3(),
            rotation: Quat::from_rotation_y(TAU * det_rand(seed))
                * Quat::from_rotation_z(0.052 * (spread - 0.95)),
            scale: Vec3::new(spread, height, spread),
            ..Default::default()
        };
        // Both FastGeo rows derive their wind palette from this exact world position.
        pose.tags |= T::WIND_ANIMATED;
        page.instances.push(self.wood.at(pose));
        let mut leaves = self.crown.at(pose);
        leaves.tags |= T::VOXEL_FOLIAGE;
        leaves.tint = match (det_rand(seed) * 4.) as u32 {
            0 => [0.66, 0.83, 0.88, 1.],
            1 => [1., 0.86, 0.54, 1.],
            2 => [0.52, 0.64, 0.60, 1.],
            _ => [1.; 4],
        };
        page.instances.push(leaves);
    }
}

pub(super) fn library(assets: &AssetRegistry, leaves: surfaces::PlantMaps) -> [Tree; 4] {
    use Species::*;
    let bark = surfaces::opaque(assets, "bark", surfaces::bark(false));
    let silver = surfaces::opaque(assets, "birch", surfaces::bark(true));
    let needles = surfaces::spray(assets, surfaces::Foliage::Needles);
    let birch = surfaces::spray(assets, surfaces::Foliage::Birch);
    [
        (Spruce, "spruce", [0.135, 0.215, 0.085], 18., 0.315, 729),
        (Fir, "fir", [0.083, 0.17, 0.105], 22., 0.36, 1997),
        (Birch, "birch", [0.24, 0.32, 0.073], 15., 0.18, 173),
        (Oak, "oak", [0.165, 0.249, 0.058], 13., 0.415, 3719),
    ]
    .map(|(species, name, color, h, r, mut seed)| {
        let needle = matches!(species, Spruce | Fir);
        let mut wood = trunk(h, r, &mut seed);
        let mut crown = MeshAcc::default();
        if needle {
            conifer(&mut wood, &mut crown, h, species == Fir, &mut seed);
        } else {
            broadleaf(&mut wood, &mut crown, h, species == Birch, &mut seed);
        }
        // Deform both parts in the same space so the branch tips retain their sprays.
        let lean = if needle { 0.28 } else { 0.96 };
        for acc in [&mut wood, &mut crown] {
            for (p, normal) in acc.pos.iter_mut().zip(&mut acc.nrm) {
                let t = (p[1] / h).clamp(0., 1.);
                p[0] += lean * (0.29 * (t * 6.1).sin() + t * 0.94);
                p[2] += lean * (0.34 * (t * 9.4).sin() - t * 0.60);
                // Inverse transpose of the height-dependent horizontal shear.
                if t > 0. && t < 1. {
                    let mut n = Vec3::from_array(*normal);
                    n.y -= lean / h
                        * (n.x * (0.29 * 6.1 * (6.1 * t).cos() + 0.94)
                            + n.z * (0.34 * 9.4 * (9.4 * t).cos() - 0.60));
                    *normal = n.normalize().to_array();
                }
            }
        }
        let mut wood = wood.finish(&format!("{name} wood"));
        let mut crown = crown.finish(&format!("{name} crown"));
        for mesh in [&mut wood, &mut crown] {
            skin_foliage_mesh_in_bounds(mesh, 0., h, 3.6);
        }
        let surface = surfaces::foliage(
            &format!("{name}-spray"),
            color,
            match species {
                Spruce | Fir => needles,
                Birch => birch,
                Oak => leaves,
            },
        );
        // Coarse crown clusters need the same cutout and colour as the near triangles.
        crown.flags |= MeshFlags::ALLOW_VOXEL_FALLBACK;
        crown.bind_bake_surface(&surface, assets);
        let leaf = surfaces::register(assets, surface);
        Tree {
            wood: Part::new(
                assets,
                &format!("{name}-wood"),
                wood,
                if species == Birch { silver } else { bark },
            ),
            crown: Part::new(assets, &format!("{name}-crown"), crown, leaf),
        }
    })
}

// Join the rings at each elbow. Bark follows the length of the branch and
// the same cross-section is used by both segments of the fork.
fn limb(wood: &mut MeshAcc, path: &[(Vec3, f32)], sides: u32) {
    let mut axis = (path[1].0 - path[0].0).normalize().any_orthonormal_vector();
    let mut v = 0.;
    for (i, &(center, radius)) in path.iter().enumerate() {
        let (prev, r0) = path[i.saturating_sub(1)];
        let (next, r1) = path[(i + 1).min(path.len() - 1)];
        let delta = next - prev;
        let along = delta.normalize();
        let slope = (r0 - r1) / delta.length();
        axis = (axis - along * axis.dot(along)).normalize_or(along.any_orthonormal_vector());
        let other = along.cross(axis);
        v += center.distance(prev) / (5. * path[0].1).max(0.38);
        let ring = wood.pos.len() as u32;
        for j in 0..=sides {
            let u = j as f32 / sides as f32;
            let (s, c) = (TAU * u).sin_cos();
            let normal = axis * c + other * s;
            let relief = if sides >= 10 {
                1. + (0.04 + 0.16 * (-center.y.max(0.) * 1.44).exp())
                    * (u * 6. * TAU + center.y * 0.38).cos()
            } else {
                1.
            };
            wood.pos
                .push((center + normal * (radius * relief)).to_array());
            wood.nrm
                .push((normal + along * slope).normalize().to_array());
            wood.uvs.push([u, v]);
            if i > 0 && j < sides {
                let b = ring + j;
                let a = b - sides - 1;
                wood.idx.extend([a, a + 1, b, b, a + 1, b + 1]);
            }
        }
    }
}

fn trunk(h: f32, r: f32, seed: &mut u32) -> MeshAcc {
    let mut wood = MeshAcc::default();
    for i in 0..6 {
        let dir = radial(TAU * (i as f32 + 0.33 * det_rand(seed)) / 6.);
        let end = dir * r * (2.8 + det_rand(seed)) - Vec3::Y * 0.24;
        let joint = dir * r * 1.47 + Vec3::Y * 0.06;
        limb(
            &mut wood,
            &[
                (Vec3::Y * r * 1.32, r * 0.72),
                (joint, r * 0.51),
                (end, 0.035),
            ],
            6,
        );
    }
    let mut stem = vec![(Vec3::NEG_Y * 0.46, r * 1.85), (Vec3::ZERO, r * 1.53)];
    for i in 0..=11 {
        let t = i as f32 / 11.;
        let point = Vec3::Y * (0.51 + t * (h - 0.51));
        let taper = r * (0.035 + 1.085 * (1. - t).powf(0.87));
        stem.push((point, taper));
    }
    limb(&mut wood, &stem, 16);
    wood
}

// Each twig has its own spine. The centre row follows its arc, the two
// sides curl down and the shading frame follows the actual bent surface.
pub(super) fn spray(acc: &mut MeshAcc, base: Vec3, length: Vec3, half_width: Vec3, bow: f32) {
    let start = acc.pos.len() as u32;
    let side = half_width.normalize();
    let up = side.cross(length).normalize();
    let rise = up * bow;
    for j in 0..3 {
        let t = j as f32 * 0.5;
        let spine = base + length * t + rise * (4. * t * (1. - t));
        let along = length + rise * (4. - 8. * t);
        for i in 0..3 {
            let x = i as f32 - 1.;
            let roll = x * 0.23;
            let cross = half_width - up * (half_width.length() * roll);
            let p = spine + cross * x;
            let n = (side - up * (1.6 * roll)).cross(along).normalize();
            acc.pos.push(p.to_array());
            acc.nrm.push(n.to_array());
            acc.uvs.push([i as f32 * 0.5, t]);
            if j < 2 && i < 2 {
                let a = start + j * 3 + i;
                acc.idx.extend([a, a + 1, a + 3, a + 3, a + 1, a + 4]);
            }
        }
    }
}

fn conifer(wood: &mut MeshAcc, leaves: &mut MeshAcc, h: f32, fir: bool, seed: &mut u32) {
    let low = if fir { 5.3 } else { 2.45 };
    for i in 0..60 {
        let t = (i as f32 + det_rand(seed)) / 60.;
        let base = Vec3::Y * (low + t * (h - low));
        let dir = radial(i as f32 * 2.4 + det_rand(seed) * 0.6);
        let side = dir.cross(Vec3::Y);
        let size = (0.54 + 3.28 * (1. - t).powf(0.64)) * (0.74 + 0.32 * det_rand(seed));
        let rise = 1.24 * t - 0.64 - det_rand(seed) * 0.44;
        let branch = dir * size + Vec3::Y * rise;
        let mid = base + branch * 0.47 - Vec3::Y * (0.10 * size);
        let tip = base + branch * 0.9;
        let r = 0.075 - t * 0.054;
        limb(wood, &[(base, r), (mid, r * 0.62), (tip, 0.007)], 4);
        // Hanging spruce branchlets and shorter, upswept fir fans.
        for k in 0..3 {
            let u = k as f32 * 0.5;
            for sign in [-1., 1.] {
                let at = 0.13 + 0.55 * u + det_rand(seed) * 0.09;
                let root = if at < 0.47 {
                    base.lerp(mid, at / 0.47)
                } else {
                    mid.lerp(tip, (at - 0.47) / 0.43)
                };
                let drape = if fir { 0.32 } else { 0.62 };
                let extent = (0.54 + size * 0.38) * (1. - 0.28 * u);
                let heading =
                    (dir * (0.51 + 0.64 * u) + side * sign * (0.85 - 0.44 * u)).normalize();
                let along = heading + Vec3::Y * (0.28 * t - drape - 0.29 * det_rand(seed));
                let across = heading.cross(Vec3::Y) - Vec3::Y * (0.71 * sign);
                spray(
                    leaves,
                    root,
                    along * extent,
                    across * (extent * 0.545),
                    extent * 0.10,
                );
            }
        }
        let axis = tip - mid;
        spray(
            leaves,
            mid,
            axis * 1.36 + Vec3::Y * 0.15,
            side * (0.18 + 0.14 * size),
            -0.08 * size,
        );
    }
}

fn broadleaf(wood: &mut MeshAcc, leaves: &mut MeshAcc, h: f32, birch: bool, seed: &mut u32) {
    let spread = if birch { 2.52 } else { 3.46 };
    for i in 0..14 {
        let t = (i as f32 + det_rand(seed)) / 14.;
        let dir = radial(2.4 * i as f32 + det_rand(seed) * 0.76);
        let side = dir.cross(Vec3::Y);
        let base = Vec3::Y * h * (0.22 + 0.67 * t);
        let reach = spread * (1. - 0.74 * t * t) * (0.80 + det_rand(seed) * 0.36);
        let fork = base + dir * reach * 0.40 + Vec3::Y * (0.91 + 0.44 * det_rand(seed));
        let end = base + dir * reach + Vec3::Y * (1.8 + det_rand(seed) - 0.66 * t);
        let r = if birch { 0.095 } else { 0.176 } * (1. - t * 0.60);
        limb(wood, &[(base, r), (fork, r * 0.7), (end, 0.02)], 6);
        for branch in 0..4 {
            let sign = if branch % 2 == 0 { 1. } else { -1. };
            let root = fork.lerp(end, branch as f32 * 0.30);
            let heading = (dir * (0.23 + 0.27 * branch as f32) + side * sign).normalize();
            let reach = (0.68 + 0.62 * det_rand(seed)) * if birch { 0.75 } else { 1. };
            let aim = heading * reach + Vec3::Y * (0.44 + det_rand(seed) * 0.88);
            let knee = root + aim * 0.45 + dir * 0.14;
            let tip = root + aim;
            limb(wood, &[(root, r * 0.31), (knee, 0.023), (tip, 0.006)], 4);
            for j in 0..7 {
                let f = j as f32 / 6.;
                let p = if f < 0.45 {
                    root.lerp(knee, f / 0.45)
                } else {
                    knee.lerp(tip, (f - 0.45) / 0.55)
                };
                let angle = 2.4 * j as f32 + sign * (0.9 + det_rand(seed));
                let outward = (radial(angle) + heading * 0.52).normalize();
                let elevation = 1.32 * det_rand(seed) + 0.49 * f - if birch { 1.15 } else { 0.78 };
                let length = (1.08 + det_rand(seed) * 0.77) * if birch { 0.83 } else { 1. };
                let along = (outward + Vec3::Y * elevation).normalize();
                let across = Quat::from_axis_angle(along, (det_rand(seed) - 0.5) * 1.94)
                    * outward.cross(Vec3::Y);
                let bow = if birch {
                    0.22
                } else {
                    0.07 + det_rand(seed) * 0.09
                };
                spray(
                    leaves,
                    p,
                    along * length,
                    across * (length * 0.48),
                    length * bow,
                );
            }
        }
    }
}
