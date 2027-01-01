//! Camera-centred HiGen layers. The high-density grass never occupies source cells.
use super::{CELL, HALF, Part, radial, surfaces, terrain, trees::spray};
use crate::{
    assets::{self, MeshAcc},
    det_rand,
};
use engine_sim::{
    HiGenAssetSpec, HiGenRuntime, HiGenSurface,
    authoring::{
        AssetId, AssetRegistry, BiomeEvaluationOptions, BiomeLayerRule, EntityTags as T,
        HiGenConfig, HiGenTier, MaterialAsset, MaterialFlags, MeshAsset, ShadingModel,
        skin_foliage_mesh,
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

fn grass() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let mut seed = 112;
    for _ in 0..34 {
        let d = radial(TAU * det_rand(&mut seed));
        let r = 0.37 * det_rand(&mut seed).sqrt();
        let start = d * r;
        let height = 0.14 + det_rand(&mut seed) * 0.23 - 0.2 * r;
        let end = start + Vec3::Y * height + d * (0.05 + 0.48 * r);
        let across = d.cross(Vec3::Y) * (0.007 + det_rand(&mut seed) * 0.011);
        let n = (Vec3::Y + d * 0.34).normalize();
        let mid = start.lerp(end, 0.55) + Vec3::Y * 0.044 - d * 0.048;
        let l = mid - across * 0.6;
        let r = mid + across * 0.6;
        let root = [0.40, 0.0];
        let blade = [0.87, 0.62];
        acc.push_tri(
            [start - across, start + across, r],
            [n; 3],
            [root, root, blade],
        );
        acc.push_tri([start - across, r, l], [n; 3], [root, blade, blade]);
        acc.push_tri([l, r, end], [n; 3], [blade, blade, [1., 1.]]);
    }
    acc.finish("Woodland grasses")
}

fn fern() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let mut seed = 491;
    for i in 0..9 {
        let dir = radial(2.4 * i as f32);
        let side = dir.cross(Vec3::Y);
        let h = 0.44 + det_rand(&mut seed) * 0.32;
        let len = 0.26 + 0.39 * det_rand(&mut seed);
        let stem = |t: f32| dir * len * t.powi(2) + Vec3::Y * h * t * (1.86 - 1.23 * t);
        for j in 0..12 {
            let t = j as f32 / 12.;
            let a = stem(t);
            let b = stem(t + 1. / 12.);
            let n = side.cross(b - a).normalize();
            let uv = [0.44 + t * 0.46, t];
            let dx = side * (0.007 - t * 0.005);
            let dy = side * (0.007 - (t + 1. / 12.) * 0.005);
            acc.push_tri([a - dx, a + dx, b - dy], [n; 3], [uv; 3]);
            acc.push_tri([b - dy, a + dx, b + dy], [n; 3], [uv; 3]);
            if j < 2 {
                continue;
            }
            let length = (0.034 + 0.112 * (t * 3.25).sin()) * (0.77 + 0.28 * det_rand(&mut seed));
            for s in [-1., 1.] {
                let base = a.lerp(b, 0.33 + s * 0.26);
                let forward = (b - a).normalize();
                let tip = base + (side * s + forward * 0.51) * length - Vec3::Y * (0.09 * length);
                let rib = base.lerp(tip, 0.54) + n * (0.12 * length);
                let edge = (forward - side * (0.22 * s)) * (0.13 * length);
                let l = rib - edge;
                let r = rib + edge;
                let bent = (n + side * (s * 0.38)).normalize();
                let middle = [0.75 + 0.16 * t, t];
                acc.push_tri([base, l, r], [n; 3], [uv, middle, middle]);
                acc.push_tri([r, l, tip], [n, n, bent], [middle, middle, [0.97, t]]);
            }
        }
    }
    acc.finish("Sword fern")
}

fn bramble() -> MeshAsset {
    let mut acc = MeshAcc::default();
    let mut seed = 761;
    for i in 0..13 {
        let d = radial(2.4 * i as f32);
        let len = 0.24 + 0.69 * det_rand(&mut seed);
        let h = 1.08 - len * 0.60 + 0.39 * det_rand(&mut seed);
        let stem = d * len + Vec3::Y * h;
        let across = d.cross(Vec3::Y);
        spray(&mut acc, Vec3::ZERO, stem, across * 0.36, 0.07);
        for s in [-1., 1.] {
            let head = (d + across * s * 0.86).normalize();
            let root = stem * 0.5 + across.cross(stem).normalize() * 0.07;
            let tip = head * (0.38 + det_rand(&mut seed) * 0.28)
                + Vec3::Y * (0.24 + 0.36 * det_rand(&mut seed));
            let side = head.cross(Vec3::Y) + Vec3::Y * (s * 0.4);
            spray(&mut acc, root, tip, side * 0.34, 0.12);
        }
    }
    acc.finish("Woodland bramble")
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

pub(super) fn install(builder: &mut SceneBuilder, leaves: surfaces::PlantMaps) {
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
    let shrub_mat = surfaces::register(
        &assets,
        surfaces::foliage("bramble", [0.18, 0.25, 0.059], leaves),
    );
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
    for (id, name, mut mesh, mat, sink, align, flags) in [
        (
            1,
            "grass",
            grass(),
            grass_mat,
            0.042,
            0.98,
            T::WIND_ANIMATED,
        ),
        (2, "fern", fern(), fern_mat, 0.052, 0.76, plant),
        (3, "blooms", wildflowers(), flower_mat, 0.032, 0.7, plant),
        (4, "bramble", bramble(), shrub_mat, 0.14, 0.34, plant),
        (
            5,
            "stone",
            assets::build_stylized_boulder_mesh(729),
            rock_mat,
            0.19,
            0.60,
            T::CAST_SHADOW,
        ),
    ] {
        if flags.contains(T::WIND_ANIMATED) {
            skin_foliage_mesh(&mut mesh);
        }
        let bounds_radius = mesh.bounds_radius;
        let part = Part::new(&assets, name, mesh, mat);
        catalog.insert(
            id,
            HiGenAssetSpec {
                mesh: part.mesh,
                material: part.material,
                bounds_radius,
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
fn wildflowers() -> MeshAsset {
    let mut seed = 3721;
    let mut acc = MeshAcc::default();
    for i in 0..8 {
        let dir = radial(2.4 * i as f32);
        let base = dir * (0.06 + 0.25 * det_rand(&mut seed));
        let spike = i % 3 == 0;
        let h = (if spike { 0.48 } else { 0.29 }) + 0.18 * det_rand(&mut seed);
        let head = base + Vec3::Y * h + dir * 0.072;
        let first = acc.uvs.len();
        acc.push_cylinder(base, head, 0.006, 0.003, 3);
        acc.uvs[first..].fill([0.125, 0.5]);
        if spike {
            for j in 0..21 {
                let t = j as f32 / 21.;
                let p = head.lerp(base, 0.20 * t / h);
                let d = radial(2.4 * j as f32);
                let tip = p + (d + Vec3::Y * 0.65) * (0.024 + 0.023 * t);
                let side = d.cross(Vec3::Y) * 0.021;
                acc.push_tri(
                    [p, tip - side, tip + side],
                    [(Vec3::Y + d).normalize(); 3],
                    [[0.875, 0.5]; 3],
                );
            }
        } else {
            let n = (Vec3::Y + dir * 0.56).normalize();
            let axis = dir.cross(n).normalize();
            for j in 0..7 {
                let d = glam::Quat::from_axis_angle(n, j as f32 * TAU / 7.) * axis;
                let side = d.cross(n) * 0.016;
                let p = head + d * 0.019;
                let tip = head + d * 0.062 + n * 0.014;
                acc.push_tri(
                    [head + n * 0.011, p + side, p - side],
                    [n; 3],
                    [[0.625, 0.5]; 3],
                );
                let rim = tip - d * 0.013;
                let curl = (n - d * 0.30).normalize();
                acc.push_tri(
                    [p - side, p + side, rim + side],
                    [n, n, curl],
                    [[0.375, 0.5]; 3],
                );
                acc.push_tri(
                    [p - side, rim + side, rim - side],
                    [n, curl, curl],
                    [[0.375, 0.5]; 3],
                );
                acc.push_tri([rim - side, rim + side, tip], [curl; 3], [[0.375, 0.5]; 3]);
            }
        }
    }
    acc.finish("Daisies and lupines")
}
