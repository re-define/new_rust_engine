//! Tileable bark and duff, and small cutout sprays for the tree crowns.
use crate::{
    det_rand, lerp3,
    textures::{build_rgba8_texture, periodic_noise, rgb_opaque},
};
use engine_sim::authoring::{
    AssetHandle, AssetId, AssetRegistry, MaterialAsset, MaterialFlags, ShadingModel, TextureAsset,
    smoothstep,
};
use glam::{UVec2, Vec2, Vec3};

fn noise(u: f32, v: f32, n: i32) -> f32 {
    periodic_noise(u * n as f32, v * n as f32, n)
}

pub(super) fn duff() -> TextureAsset {
    let mut soil = build_rgba8_texture("Forest duff", 1024, true, |u, v| {
        let broad = noise(u, v, 9);
        let patch = noise(u, v, 32);
        let fine = noise(u, v, 127);
        let grain = noise(u, v, 793);
        let moss = smoothstep((broad * 0.55 + patch * 0.27 + fine * 0.18 - 0.28) * 2.8);
        let floor = lerp3([0.27, 0.22, 0.11], [0.47, 0.52, 0.26], moss);
        let edge = (u - 0.5).abs() * 32.0 + 0.57 * (patch - 0.5) + 0.34 * (fine - 0.5);
        let worn = smoothstep((1.48 - edge) / 0.8);
        let path = lerp3(
            [0.62, 0.41, 0.24],
            [0.88, 0.67, 0.47],
            0.66 * patch + 0.34 * fine,
        );
        rgb_opaque(lerp3(floor, path, worn), 0.66 + 0.27 * fine + 0.41 * grain)
    });
    // Windrows of fallen leaves stay on the ground across distance changes.
    let mut seed = 0xa5c8_1417;
    let mut brush = Brush {
        pixels: &mut soil.rgba8,
        normals: None,
        size: soil.width as usize,
        color: [0.8, 0.47, 0.13],
    };
    for _ in 0..1400 {
        let origin = Vec2::new(det_rand(&mut seed), det_rand(&mut seed)) * 1024.;
        for _ in 0..5 {
            let dir = Vec2::from_angle(det_rand(&mut seed) * std::f32::consts::TAU);
            let end = origin + dir * (22. * det_rand(&mut seed));
            let start = end - dir * (2.4 + 3.7 * det_rand(&mut seed));
            brush.stroke(start, end, 1.25, 0.46 + 0.66 * det_rand(&mut seed));
        }
    }
    soil
}

pub(super) fn bark(birch: bool) -> TextureAsset {
    build_rgba8_texture(
        if birch {
            "Silver birch"
        } else {
            "Fissured bark"
        },
        512,
        true,
        |u, v| {
            let warp = noise(u, v, 6) - 0.5;
            let fleck = noise(u, v, 176);
            let grain = noise(u, v, 430);
            if birch {
                let cut = noise(u, v * 12. + 0.15 * warp, 14);
                let scar = smoothstep((cut + 0.16 * fleck + 0.26 * warp - 0.79) * 9.);
                let color = lerp3([0.83, 0.81, 0.68], [0.21, 0.16, 0.12], scar);
                rgb_opaque(color, 0.85 + 0.16 * grain + 0.09 * fleck + warp * 0.19)
            } else {
                let x = u + 0.029 * warp + 0.004 * (noise(u, v, 29) - 0.5);
                let furrow = noise(x * 6., v, 6);
                let ridge = (noise(x * 5., v, 21) - 0.5).abs();
                let color = lerp3(
                    [0.17, 0.10, 0.065],
                    [0.55, 0.40, 0.26],
                    furrow * 0.80 + ridge,
                );
                rgb_opaque(color, 0.59 + 0.30 * grain + 0.37 * fleck + 0.20 * warp)
            }
        },
    )
}

pub(super) fn register(assets: &AssetRegistry, material: MaterialAsset) -> AssetId {
    assets
        .insert_named(&format!("forest/mat/{}", material.name), material)
        .id
}

pub(super) fn opaque(assets: &AssetRegistry, name: &str, map: TextureAsset) -> AssetId {
    let albedo = assets.insert_named(&format!("forest/tex/{name}"), map);
    register(
        assets,
        MaterialAsset {
            name: name.into(),
            albedo_tex: Some(albedo),
            base_color: [1.; 4],
            roughness: 0.88,
            ..Default::default()
        },
    )
}

#[derive(Clone, Copy)]
pub(super) struct PlantMaps {
    pub albedo: AssetHandle<TextureAsset>,
    pub normal: Option<AssetHandle<TextureAsset>>,
}

pub(super) fn foliage(name: &str, color: [f32; 3], map: PlantMaps) -> MaterialAsset {
    MaterialAsset {
        name: name.into(),
        albedo_tex: Some(map.albedo),
        normal_tex: map.normal,
        base_color: [color[0], color[1], color[2], 1.],
        roughness: 0.88,
        shading: ShadingModel::FOLIAGE,
        flags: MaterialFlags::DOUBLE_SIDED,
        alpha_cutoff: 0.37,
        ..Default::default()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Foliage {
    Needles,
    Birch,
    Oak,
}

struct Brush<'a> {
    pixels: &'a mut [u8],
    normals: Option<&'a mut [u8]>,
    size: usize,
    color: [f32; 3],
}

impl Brush<'_> {
    fn bounds(&self, a: Vec2, b: Vec2, radius: f32) -> (UVec2, UVec2) {
        let lo = (a.min(b) - radius).max(Vec2::ZERO);
        let hi = (a.max(b) + radius + 1.).min(Vec2::splat(self.size as f32));
        (lo.as_uvec2(), hi.as_uvec2())
    }

    fn paint(&mut self, x: u32, y: u32, shade: f32, tilt: Vec2) {
        let i = (y as usize * self.size + x as usize) * 4;
        self.pixels[i..i + 4].copy_from_slice(&rgb_opaque(self.color, shade));
        if let Some(normal) = &mut self.normals {
            // V increases down the map. OpenGL tangent space stores +Y up.
            let n = Vec3::new(tilt.x, -tilt.y, 1.).normalize();
            let encoded = (n * 0.5 + 0.5).to_array();
            normal[i..i + 4].copy_from_slice(&rgb_opaque(encoded, 1.));
        }
    }

    fn stroke(&mut self, a: Vec2, b: Vec2, radius: f32, value: f32) {
        let axis = b - a;
        let perp = axis.normalize_or_zero().perp();
        let (lo, hi) = self.bounds(a, b, radius);
        for y in lo.y..hi.y {
            for x in lo.x..hi.x {
                let delta = Vec2::new(x as f32, y as f32) - a;
                let t = delta.dot(axis) / axis.length_squared().max(0.01);
                let w = delta.dot(perp) / radius;
                if w * w < 4. * t * (1. - t) {
                    let shade =
                        value * (0.78 + 0.22 * t + 0.10 * w + 0.08 * (1. - 6. * w.abs()).max(0.));
                    self.paint(x, y, shade, perp * (0.44 * w));
                }
            }
        }
    }

    // A pointed, serrated birch blade and a deeper, lobed oak blade.
    // A common midrib and paired oblique veins follow the local leaf axis.
    fn blade(&mut self, a: Vec2, axis: Vec2, radius: f32, value: f32, kind: Foliage) {
        let b = a + axis;
        let inv = axis / axis.length_squared();
        let dir = axis.normalize();
        let side = dir.perp() / radius;
        let (lo, hi) = self.bounds(a, b, radius * 1.3);
        for y in lo.y..hi.y {
            for x in lo.x..hi.x {
                let p = Vec2::new(x as f32, y as f32) - a;
                let t = p.dot(inv);
                if !(0.0..1.).contains(&t) {
                    continue;
                }
                let w = p.dot(side);
                let vein = 5.0 * t - 0.83 * w.abs() + 0.12 * w;
                let profile = if kind == Foliage::Birch {
                    let teeth = (t * 15. - w.abs()).rem_euclid(1.);
                    (4.9 * t * (1. - t) * (1. - t)).sqrt() * (1.05 + 0.09 * teeth)
                } else {
                    (4. * t * (1. - t)).sqrt()
                        * (0.59 + 0.43 * t + 0.18 * (std::f32::consts::TAU * vein).cos())
                };
                if w.abs() > profile {
                    continue;
                }
                let midrib = (1. - 17. * w.abs()).max(0.);
                let veins = (1. - 13. * (vein - vein.round()).abs()).max(0.);
                let shade = value * (0.81 + t * 0.21 + w * 0.15 + midrib * 0.26 + veins * 0.14);
                let tilt =
                    dir * (0.54 * t - 0.23) + dir.perp() * (0.42 * w + 0.83 * (value - 0.88));
                self.paint(x, y, shade, tilt);
            }
        }
    }
}

pub(super) fn spray(assets: &AssetRegistry, kind: Foliage) -> PlantMaps {
    const SIZE: usize = 512;
    let (key, mut seed) = match kind {
        Foliage::Needles => ("needles", 341),
        Foliage::Birch => ("birch-leaves", 8392),
        Foliage::Oak => ("leaves", 972),
    };
    let needles = kind == Foliage::Needles;
    let mut pixels = [166, 184, 144, 0].repeat(SIZE * SIZE);
    let mut normals = [128, 128, 255, 255].repeat(SIZE * SIZE);
    let stem = [0.72, 0.49, 0.25];
    let mut brush = Brush {
        pixels: &mut pixels,
        normals: Some(&mut normals),
        size: SIZE,
        color: stem,
    };
    let start = Vec2::new(256., 0.);
    let end = Vec2::new(265., 467.);
    brush.stroke(start, end, 4.6, 0.94);
    let twigs = if needles { 36 } else { 19 };
    for i in 0..twigs {
        let t = (i as f32 + 0.18 + 0.54 * det_rand(&mut seed)) / twigs as f32;
        let sign = if i % 2 == 0 { 1. } else { -1. };
        let branch = start.lerp(end, t * 0.91);
        let span = if needles {
            209. * (1. - t * 0.77)
        } else {
            196. * (1. - 0.64 * t * t)
        };
        let sweep = 49. + (1. - t) * 77. * det_rand(&mut seed);
        let tip = branch + Vec2::new(sign * span * (0.67 + 0.33 * det_rand(&mut seed)), sweep);
        let direction = (tip - branch).normalize();
        brush.color = stem;
        brush.stroke(branch, tip, if needles { 1.9 } else { 1.6 }, 0.90);
        let blades = if needles { 48 } else { 11 };
        for j in 0..blades {
            let s = (j as f32 + det_rand(&mut seed)) / blades as f32;
            let p = branch.lerp(tip, s);
            let spin = if j % 2 == 0 { 1. } else { -1. };
            let angle = (0.55 + det_rand(&mut seed) * 0.85) * spin * (1. - 0.52 * s);
            let d = direction.rotate(Vec2::from_angle(angle));
            let light = 0.51 + 0.42 * det_rand(&mut seed) + 0.08 * t + 0.19 * s;
            brush.color = [
                0.83 + 0.17 * det_rand(&mut seed),
                1.,
                0.74 + 0.22 * det_rand(&mut seed),
            ];
            if needles {
                let length = 20. + 30. * det_rand(&mut seed);
                brush.stroke(p, p + d * length, 1.2 + 1.25 * det_rand(&mut seed), light);
            } else {
                let length = 31. + 26. * det_rand(&mut seed);
                let radius = length * (0.22 + 0.145 * det_rand(&mut seed));
                brush.blade(p, d * length, radius, light, kind);
            }
        }
    }
    let normal_key = format!("{key}-normal");
    let normal = TextureAsset::new(&normal_key, SIZE as u32, SIZE as u32, false, normals);
    let color = TextureAsset::new(key, SIZE as u32, SIZE as u32, true, pixels);
    PlantMaps {
        albedo: assets.insert_named(&format!("forest/tex/{key}"), color),
        normal: Some(assets.insert_named(&format!("forest/tex/{normal_key}"), normal)),
    }
}

pub(super) fn stone() -> TextureAsset {
    build_rgba8_texture("Moss on granite", 256, true, |u, v| {
        let patch = noise(u, v, 9);
        let small = noise(u, v, 38);
        let grain = noise(u, v, 173);
        let cap = smoothstep((0.27 + 0.18 * patch + 0.096 * small - v) / 0.09);
        let granite = lerp3(
            [0.29, 0.27, 0.24],
            [0.58, 0.55, 0.49],
            0.54 * patch + 0.46 * small,
        );
        let moss = lerp3(
            [0.17, 0.24, 0.095],
            [0.56, 0.60, 0.22],
            0.51 * small + 0.49 * grain,
        );
        rgb_opaque(lerp3(granite, moss, cap), 0.76 + 0.48 * grain)
    })
}

pub(super) fn flowers() -> TextureAsset {
    let colors = [
        [0.33, 0.53, 0.14],
        [0.99, 0.93, 0.77],
        [1., 0.61, 0.06],
        [0.62, 0.45, 0.97],
    ];
    build_rgba8_texture("Bloom and stem colors", 64, true, |u, _| {
        rgb_opaque(colors[(u * 4.) as usize], 1.)
    })
}
