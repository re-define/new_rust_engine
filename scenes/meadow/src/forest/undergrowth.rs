//! Camera-centred HiGen layers. The high-density grass never occupies source cells.
use super::{
    CELL, Finish, HALF, Part, Plant,
    botany::{Blade, lance},
    radial,
    shoot::Shoot,
    surfaces, terrain,
};
use crate::{assets, det_rand};
use engine_sim::{
    HiGenAssetSpec, HiGenRuntime, HiGenSurface,
    authoring::{
        AssetId, AssetRegistry, BiomeEvaluationOptions, BiomeLayerRule, EntityTags as T,
        HiGenConfig, HiGenTier, MaterialAsset, MaterialFlags, ShadingModel,
    },
    scene::SceneBuilder,
};
use glam::Vec3;
use std::{collections::HashMap, f32::consts::TAU, sync::Arc};

struct ForestFloor;

impl HiGenSurface for ForestFloor {
    fn height(&self, x: f32, z: f32) -> f32 {
        terrain::ground(x, z).y
    }
    fn normal(&self, x: f32, z: f32) -> Vec3 {
        terrain::sample(x, z).1
    }
    fn shore_distance(&self, x: f32, z: f32) -> f32 {
        // The open trail is the bank of this biome, with separate setbacks
        // for grasses, rocks and the larger shrubs.
        (x - terrain::trail(z)).abs()
    }
    fn is_excluded(&self, x: f32, z: f32) -> bool {
        x.abs().max(z.abs()) >= HALF as f32 * CELL
    }
}

fn grass() -> Plant {
    let mut plant = Plant::default();
    let mut seed = 112;
    for _ in 0..44 {
        let dir = radial(TAU * det_rand(&mut seed));
        let r = 0.37 * det_rand(&mut seed).sqrt();
        let height = 0.17 + det_rand(&mut seed) * 0.25 - 0.2 * r;
        let blade = Blade {
            base: dir * r - Vec3::Y * 0.012,
            span: Vec3::Y * height + dir * (0.05 + 0.48 * r),
            half: dir.cross(Vec3::Y) * (0.006 + det_rand(&mut seed) * 0.008),
            bend: 0.026 + 0.034 * det_rand(&mut seed),
            fold: 0.38,
            twist: (det_rand(&mut seed) - 0.5) * 1.7,
        };
        for (m, steps) in [(&mut plant.full, 9), (&mut plant.reduced, 2)] {
            blade.grow(
                m,
                steps,
                |t| (1. - t).powf(0.61),
                |x, t| [0.33 + 0.65 * t - x.abs() * 0.07, t],
            );
        }
    }
    plant
}

fn fern() -> Plant {
    let mut plant = Plant::default();
    let mut seed = 491;
    for i in 0..12 {
        let dir = radial(2.4 * i as f32);
        let side = dir.cross(Vec3::Y);
        let h = 0.44 + det_rand(&mut seed) * 0.32;
        let len = 0.26 + 0.39 * det_rand(&mut seed);
        let spine = |t: f32| dir * len * t.powi(2) + Vec3::Y * h * t * (1.86 - 1.23 * t);
        for (m, steps, sides) in [(&mut plant.full, 30, 6), (&mut plant.reduced, 5, 3)] {
            let path: Vec<_> = (0..=steps)
                .map(|k| {
                    let t = k as f32 / steps as f32;
                    (spine(t), 0.0052 - 0.0045 * t)
                })
                .collect();
            let start = m.pos.len();
            m.bough(&path, sides, false);
            for uv in &mut m.uvs[start..] {
                *uv = [0.66, 0.48];
            }
        }
        for j in 0..16 {
            for sign in [-1., 1.] {
                let t = 0.14 + (j as f32 + 0.4 + sign * 0.25) * 0.85 / 16.;
                let forward = (spine(t + 0.01) - spine(t - 0.01)).normalize();
                let len = (0.012 + 0.125 * (t * 3.13).sin()) * (0.77 + 0.28 * det_rand(&mut seed));
                let blade = Blade {
                    base: spine(t),
                    span: (side * sign + forward * (0.31 + 0.54 * t)) * len
                        - Vec3::Y * (0.13 * len),
                    half: (forward - side * sign * 0.42) * (0.15 * len),
                    bend: -sign * 0.11 * len,
                    fold: 0.28,
                    twist: sign * (0.08 + t * 0.6),
                };
                for (m, steps) in [(&mut plant.full, 12), (&mut plant.reduced, 2)] {
                    blade.grow(
                        m,
                        steps,
                        |v| lance(v) * (0.93 + 0.17 * (6. * TAU * v).cos()),
                        |x, v| [0.54 + 0.23 * t + 0.20 * v - 0.11 * x.abs(), v],
                    );
                }
            }
        }
    }
    plant
}

fn bramble(shoot: &Shoot) -> Plant {
    let mut acc = Plant::default();
    let mut seed = 761;
    for i in 0..13 {
        let d = radial(2.4 * i as f32);
        let len = 0.24 + 0.69 * det_rand(&mut seed);
        let h = 1.08 - len * 0.60 + 0.39 * det_rand(&mut seed);
        let stem = d * len + Vec3::Y * h;
        let across = d.cross(Vec3::Y);
        let root = shoot.attach(&mut acc, Vec3::ZERO, stem, across * 0.36, 0.07);
        for s in [-1., 1.] {
            let head = (d + across * s * 0.86).normalize();
            let tip = head * (0.38 + det_rand(&mut seed) * 0.28)
                + Vec3::Y * (0.24 + 0.36 * det_rand(&mut seed));
            let side = head.cross(Vec3::Y) + Vec3::Y * (s * 0.4);
            shoot.attach(&mut acc, root, tip, side * 0.34, 0.12);
        }
    }
    acc
}

fn greens(
    assets: &AssetRegistry,
    name: &str,
    base: [f32; 4],
    secondary: [f32; 3],
    tip: [f32; 3],
) -> AssetId {
    surfaces::register(
        assets,
        MaterialAsset {
            name: name.into(),
            shading: ShadingModel::FOLIAGE,
            base_color: base,
            roughness: 0.85,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: secondary,
            vertex_palette_tip: tip,
            vertex_palette_tip_blend: 0.74,
            vertex_palette_variation: 0.95,
            ..Default::default()
        },
    )
}

fn layer(
    layer_id: u32,
    candidates: usize,
    spacing: f32,
    scale: [f32; 2],
    setback: f32,
) -> BiomeLayerRule {
    BiomeLayerRule {
        layer_id,
        min_altitude: -8.,
        max_altitude: 68.,
        min_normal_y: 0.55,
        max_normal_y: 1.,
        min_shore_dist: setback,
        competition_radius: spacing,
        scale_range: scale,
        candidates_per_chunk: candidates,
    }
}

pub(super) fn install(builder: &mut SceneBuilder, leaves: &Shoot) {
    let assets = builder.assets();
    let grass_mat = greens(
        &assets,
        "grass",
        [0.16, 0.27, 0.052, 1.],
        [0.065, 0.11, 0.018],
        [0.34, 0.47, 0.117],
    );
    let fern_mat = greens(
        &assets,
        "fern",
        [0.11, 0.33, 0.13, 1.],
        [0.035, 0.14, 0.047],
        [0.25, 0.54, 0.14],
    );
    let shrub_mat = leaves.finish(&assets, "bramble", [0.18, 0.25, 0.059]);
    let rock_mat = surfaces::opaque(&assets, "stone", surfaces::stone());
    let blooms = assets.insert_named("forest/tex/blooms", surfaces::flowers());
    let flower_mat = surfaces::register(
        &assets,
        MaterialAsset {
            alpha_cutoff: 0.,
            ..surfaces::foliage(
                "blooms",
                [1.; 3],
                surfaces::PlantMaps {
                    albedo: blooms,
                    normal: None,
                },
            )
        },
    );

    let mut catalog = HashMap::new();
    let plant = T::WIND_ANIMATED | T::CAST_SHADOW;
    let grass = grass().register(
        &assets,
        "grass",
        Finish::solid(grass_mat),
        [0.42, 0.6],
        0.013,
        false,
    );
    let fern = fern().register(
        &assets,
        "fern",
        Finish::solid(fern_mat),
        [0.70, 0.7],
        0.018,
        false,
    );
    let blooms = wildflowers().register(
        &assets,
        "blooms",
        Finish::solid(flower_mat),
        [0.66, 0.4],
        0.017,
        false,
    );
    let shrub = bramble(leaves).register(&assets, "bramble", shrub_mat, [1.18, 1.22], 0.021, false);
    let stone = Part::new(
        &assets,
        "stone",
        assets::build_stylized_boulder_mesh(729),
        rock_mat,
    );
    for (id, part, sink, align, flags) in [
        (1, grass, 0.042, 0.98, T::WIND_ANIMATED),
        (2, fern, 0.052, 0.76, plant),
        (3, blooms, 0.032, 0.7, plant),
        (4, shrub, 0.14, 0.34, plant),
        (5, stone, 0.19, 0.60, T::CAST_SHADOW),
    ] {
        catalog.insert(
            id,
            HiGenAssetSpec {
                mesh: part.mesh,
                material: part.material,
                bounds_radius: part.radius,
                tags: T::VISIBLE | T::CLUSTER_LOD | flags,
                max_draw_distance_m: if id <= 3 { 34. } else { 69. },
                sink_y: sink,
                slope_align: align,
                ..Default::default()
            },
        );
    }
    let options = BiomeEvaluationOptions {
        cross_layer_exclusion: false,
        steepness_falloff: 0.24,
    };
    builder.install_higen(HiGenRuntime::new(
        HiGenConfig {
            world_seed: 0x0043_5245_454b,
            tiers: vec![
                HiGenTier {
                    grid_size_m: 16.,
                    generation_radius_m: 32.,
                    cleanup_radius_m: 40.,
                    max_cells_per_frame: 5,
                    rules: vec![
                        layer(1, 676, 0.15, [0.72, 1.38], 1.05),
                        layer(2, 49, 0.7, [0.54, 1.38], 1.24),
                        layer(3, 49, 0.6, [0.72, 1.26], 1.22),
                    ],
                    options,
                },
                HiGenTier {
                    grid_size_m: 32.,
                    generation_radius_m: 68.,
                    cleanup_radius_m: 82.,
                    max_cells_per_frame: 5,
                    rules: vec![
                        layer(4, 100, 1.38, [0.36, 1.24], 2.1),
                        layer(5, 49, 1.7, [0.17, 0.98], 1.78),
                    ],
                    options,
                },
            ],
            direction_weight: 0.48,
            max_budget_ms: 2.0,
        },
        Arc::new(ForestFloor),
        catalog,
    ));
}

// Four swatches share one material, keeping stems attached to their blossoms
// through every HiGen load, unload and slope adjustment.
fn wildflowers() -> Plant {
    let mut seed = 3721;
    let mut plant = Plant::default();
    for i in 0..8 {
        let dir = radial(2.4 * i as f32);
        let base = dir * (0.06 + 0.25 * det_rand(&mut seed));
        let spike = i % 3 == 0;
        let h = (if spike { 0.48 } else { 0.29 }) + 0.18 * det_rand(&mut seed);
        let head = base + Vec3::Y * h + dir * 0.072;
        for (acc, sides) in [(&mut plant.full, 9), (&mut plant.reduced, 3)] {
            let start = acc.uvs.len();
            acc.push_cylinder(base, head, 0.0038, 0.0017, sides);
            acc.uvs[start..].fill([0.125, 0.5]);
        }
        for k in 0..6 {
            let d = radial(2.4 * k as f32 + i as f32);
            let blade = Blade {
                base: base.lerp(head, 0.14 + k as f32 * 0.084),
                span: d * 0.085 + Vec3::Y * 0.061,
                half: d.cross(Vec3::Y) * 0.013,
                bend: -0.012,
                fold: 0.3,
                twist: 0.26,
            };
            blade.grow(&mut plant.full, 6, lance, |_, _| [0.125, 0.5]);
        }
        let count = if spike { 34 } else { 14 };
        for j in 0..count {
            let t = j as f32 / count as f32;
            let d = radial(if spike { j as f32 * 2.4 } else { t * TAU });
            let (root, delta, color) = if spike {
                (
                    base.lerp(head, 0.66 + 0.34 * t),
                    d * (0.036 - t * 0.020) + Vec3::Y * 0.019,
                    0.875,
                )
            } else {
                (
                    head,
                    d * (0.042 + det_rand(&mut seed) * 0.014)
                        + Vec3::Y * (0.006 * (t * TAU * 4.).cos()),
                    0.375,
                )
            };
            let petal = Blade {
                base: root,
                span: delta,
                half: d.cross(Vec3::Y) * 0.011,
                bend: -0.009,
                fold: -0.30,
                twist: 0.28,
            };
            petal.grow(
                &mut plant.full,
                6,
                |v| lance(v) * (0.49 + v),
                |_, _| [color, 0.5],
            );
            if !spike || j % 2 == 0 {
                petal.grow(&mut plant.reduced, 2, lance, |_, _| [color, 0.5]);
            }
        }
        if !spike {
            for j in 0..18 {
                let d = radial(TAU * j as f32 / 18.);
                let end = head + Vec3::Y * 0.012;
                let side = d.cross(Vec3::Y) * 0.003;
                let rim = head + d * 0.014;
                plant.full.push_tri(
                    [end, rim + side, rim - side],
                    [Vec3::Y; 3],
                    [[0.625, 0.5]; 3],
                );
            }
        }
    }
    plant
}
