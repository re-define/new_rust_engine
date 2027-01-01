//! Trunks, branches and shoot tips are sampled from one continuous scaffold.
use super::{
    Finish, Part, Plant, radial,
    shoot::{Kind, Shoot},
    surfaces,
};
use crate::det_rand;
use engine_sim::authoring::{AssetRegistry, EntityTags as T, FastGeoInstance, FastGeoPage};
use glam::{Quat, Vec3};
use std::f32::consts::TAU;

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

pub(super) fn library(assets: &AssetRegistry, oak: &Shoot) -> [Tree; 4] {
    use Kind::*;
    let bark = surfaces::bark(assets, false);
    let silver = surfaces::bark(assets, true);
    let spruce = Shoot::new(assets, Spruce);
    let fir = Shoot::new(assets, Fir);
    let birch = Shoot::new(assets, Birch);
    [
        (
            Spruce,
            &spruce,
            "spruce",
            [0.135, 0.215, 0.085],
            18.,
            0.315,
            729,
        ),
        (Fir, &fir, "fir", [0.083, 0.17, 0.105], 22., 0.36, 1997),
        (Birch, &birch, "birch", [0.24, 0.32, 0.073], 15., 0.18, 173),
        (Oak, oak, "oak", [0.165, 0.249, 0.058], 13., 0.415, 3719),
    ]
    .map(|(species, shoot, name, color, h, r, mut seed)| {
        let needle = matches!(species, Spruce | Fir);
        let mut wood = trunk(h, r, &mut seed);
        let mut crown = Plant::default();
        if needle {
            conifer(&mut wood, &mut crown, shoot, h, species == Fir, &mut seed);
        } else {
            broadleaf(&mut wood, &mut crown, shoot, h, species == Birch, &mut seed);
        }
        let lean = if needle { 0.28 } else { 0.96 };
        for acc in [
            &mut wood.full,
            &mut crown.full,
            &mut wood.reduced,
            &mut crown.reduced,
        ] {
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

        let leaf = shoot.finish(assets, &format!("{name}-spray"), color);
        let bark = Finish::solid(if species == Birch { silver } else { bark });
        let feature = 0.025;
        Tree {
            wood: wood.register(
                assets,
                &format!("{name}-wood"),
                bark,
                [h, 3.6],
                feature,
                false,
            ),
            crown: crown.register(
                assets,
                &format!("{name}-crown"),
                leaf,
                [h, 3.6],
                feature,
                true,
            ),
        }
    })
}

struct Branch {
    path: Vec<(Vec3, f32)>,
}

impl Branch {
    /// Attach at an actual point of the swept skeleton, including between rings.
    fn at(&self, t: f32) -> Vec3 {
        let d = t * (self.path.len() - 1) as f32;
        let i = (d as usize).min(self.path.len() - 2);
        self.path[i].0.lerp(self.path[i + 1].0, d - i as f32)
    }
}

fn branch(wood: &mut Plant, points: [(Vec3, f32); 3]) -> Branch {
    let [(a, r0), (joint, r1), (b, r2)] = points;
    let control = 2. * joint - (a + b) * 0.5;
    let steps = if r0 > 0.06 { 18 } else { 10 };
    let side = (b - a).cross(Vec3::Y).normalize_or(Vec3::X);
    let path: Vec<_> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let curl = (TAU * t).sin() * (std::f32::consts::PI * t).sin() * 0.45 * r0;
            let p = a.lerp(control, t).lerp(control.lerp(b, t), t) + side * curl;
            let r = if t < 0.5 {
                r0 + (r1 - r0) * 2. * t
            } else {
                r1 + (r2 - r1) * (2. * t - 1.)
            };
            (p, r)
        })
        .collect();
    let sides = if r0 > 0.09 {
        22
    } else if r0 > 0.055 {
        14
    } else {
        8
    };
    wood.full.bough(&path, sides, sides > 14);
    let outline = [path[0], path[steps / 2], path[steps]];
    wood.reduced
        .bough(&outline, if r0 > 0.08 { 6 } else { 4 }, false);
    Branch { path }
}

fn trunk(h: f32, r: f32, seed: &mut u32) -> Plant {
    let mut wood = Plant::default();
    for i in 0..7 {
        let dir = radial(TAU * (i as f32 + 0.33 * det_rand(seed)) / 7.);
        let end = dir * r * (2.8 + det_rand(seed)) - Vec3::Y * 0.24;
        let joint = dir * r * 1.47 + Vec3::Y * 0.06;
        branch(
            &mut wood,
            [
                (Vec3::Y * r * 1.32, r * 0.72),
                (joint, r * 0.51),
                (end, 0.035),
            ],
        );
    }
    let mut stem = vec![(Vec3::NEG_Y * 0.46, r * 1.85), (Vec3::ZERO, r * 1.53)];
    for i in 0..=60 {
        let t = (i as f32 / 60.).powf(1.33);
        let y = 0.1 + t * (h - 0.1);
        let taper = r * (0.024 + 1.085 * (1. - t).powf(0.89) + 0.43 * (-3.6 * y).exp());
        stem.push((Vec3::Y * y, taper));
    }
    wood.full.bough(&stem, 48, true);
    let coarse: Vec<_> = stem
        .iter()
        .take(2)
        .chain(stem[2..].iter().step_by(6))
        .copied()
        .collect();
    wood.reduced.bough(&coarse, 14, true);
    wood
}

fn conifer(wood: &mut Plant, leaves: &mut Plant, shoot: &Shoot, h: f32, fir: bool, seed: &mut u32) {
    let low = if fir { 5.3 } else { 2.45 };
    for i in 0..60 {
        let t = (i as f32 + det_rand(seed)) / 60.;
        let base = Vec3::Y * (low + t * (h - low));
        let dir = radial(i as f32 * 2.4 + det_rand(seed) * 0.6);
        let side = dir.cross(Vec3::Y);
        let size = (0.54 + 3.28 * (1. - t).powf(0.64)) * (0.74 + 0.32 * det_rand(seed));
        let rise = 1.24 * t - 0.64 - det_rand(seed) * 0.44;
        let extension = dir * size + Vec3::Y * rise;
        let mid = base + extension * 0.47 - Vec3::Y * (0.10 * size);
        let tip = base + extension * 0.9;
        let r = 0.075 - t * 0.054;
        let limb = branch(wood, [(base, r), (mid, r * 0.62), (tip, 0.007)]);
        // Hanging spruce branchlets and shorter, upswept fir fans.
        for k in 0..3 {
            let u = k as f32 * 0.5;
            for sign in [-1., 1.] {
                let at = 0.13 + 0.55 * u + det_rand(seed) * 0.09;
                let root = limb.at(at / 0.90);
                let drape = if fir { 0.32 } else { 0.62 };
                let extent = (0.54 + size * 0.38) * (1. - 0.28 * u);
                let heading =
                    (dir * (0.51 + 0.64 * u) + side * sign * (0.85 - 0.44 * u)).normalize();
                let along = heading + Vec3::Y * (0.28 * t - drape - 0.29 * det_rand(seed));
                let across = heading.cross(Vec3::Y) - Vec3::Y * (0.71 * sign);
                shoot.attach(
                    leaves,
                    root,
                    along * extent,
                    across * (extent * 0.545),
                    extent * 0.10,
                );
            }
        }
        let axis = tip - mid;
        shoot.attach(
            leaves,
            mid,
            axis * 1.36 + Vec3::Y * 0.15,
            side * (0.18 + 0.14 * size),
            -0.08 * size,
        );
    }
}

fn broadleaf(
    wood: &mut Plant,
    leaves: &mut Plant,
    shoot: &Shoot,
    h: f32,
    birch: bool,
    seed: &mut u32,
) {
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
        let limb = branch(wood, [(base, r), (fork, r * 0.7), (end, 0.02)]);
        for lateral in 0..4 {
            let sign = if lateral % 2 == 0 { 1. } else { -1. };
            let root = limb.at(0.5 + lateral as f32 * 0.15);
            let heading = (dir * (0.23 + 0.27 * lateral as f32) + side * sign).normalize();
            let reach = (0.68 + 0.62 * det_rand(seed)) * if birch { 0.75 } else { 1. };
            let aim = heading * reach + Vec3::Y * (0.44 + det_rand(seed) * 0.88);
            let knee = root + aim * 0.45 + dir * 0.14;
            let tip = root + aim;
            let twig = branch(wood, [(root, r * 0.31), (knee, r * 0.19), (tip, 0.005)]);
            for j in 0..7 {
                let f = j as f32 / 6.;
                let p = twig.at(f);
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
                shoot.attach(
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
