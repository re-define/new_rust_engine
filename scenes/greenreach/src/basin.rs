//! A continuous height field stays beneath both stream layers. World-space
//! sampling gives neighboring tiles identical edge positions and normals.
use super::*;
use engine_assets::{MaterialFlags, MeshAsset, MeshFlags};

const TILE: i32 = 256;
const STEP: i32 = 4;
pub const WATER: f32 = -4.;

fn smooth(t: f32) -> f32 {
    let x = t.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

pub fn shore(x: f32, z: f32) -> f32 {
    let axis = 13. + 18. * (0.033 * x).sin() + 41. * (0.011 * x).sin();
    (z - axis).abs() - (21. + 6. * (0.047 * x).sin())
}

fn height(x: f32, z: f32) -> f32 {
    let bend = x + 31. * (z * 0.011).sin();
    let rim = (bend * 0.95).hypot(z * 0.76);
    let p = Vec3::new(x, 74.1, z);
    let hills = engine_procgen::geology::ridged_fbm3(p / 83., 4);
    let ridges =
        engine_procgen::geology::ridged_fbm3((p + Vec3::new(0.33 * z, 0., -0.31 * x)) / 192., 6);
    let apron = smooth(((x.abs() - 13.).max(z.abs() - 230.)) / 110.);
    let roll = 6. + 19. * hills + 6. * (0.04 * x + 0.02 * z).sin();
    let foothills = smooth((rim - 102.) / 244.) * (14. + 68. * hills);
    let peaks = smooth((rim - 246.) / 256.) * (16. + 169. * ridges);
    let floodplain = -0.48 + apron * (roll + foothills + peaks);
    let bank = smooth((shore(x, z) + 11.) / 29.);
    let gorge = -10. + bank * (floodplain + 10.);
    gorge + (floodplain - gorge) * smooth((x.abs() - 245.) / 120.)
}

// Match the actual triangle beneath the root, including the steep banks.
pub fn ground(x: f32, z: f32) -> f32 {
    let d = STEP as f32;
    let a = (x / d).floor() * d;
    let b = (z / d).floor() * d;
    let u = (x - a) / d;
    let v = (z - b) / d;
    let p = height(a + d, b);
    let q = height(a, b + d);
    if u + v <= 1. {
        (1. - u - v) * height(a, b) + u * p + v * q
    } else {
        (u + v - 1.) * height(a + d, b + d) + (1. - v) * p + (1. - u) * q
    }
}

fn tile(tx: i32, tz: i32, water: bool) -> MeshAsset {
    let mut m = MeshAsset {
        name: format!("Basin {tx} {tz} {water}"),
        positions: vec![],
        normals: vec![],
        uvs: vec![],
        indices: vec![],
        joints: vec![],
        weights: vec![],
        flags: if water {
            MeshFlags::WATER
        } else {
            MeshFlags::TERRAIN_TRADITIONAL
        },
        plant: None,
        bounds_center: [0.; 3],
        bounds_radius: 0.,
    };
    let count = if water { 1 } else { TILE / STEP };
    let stride = (count + 1) as u32;
    for j in 0..=count {
        for i in 0..=count {
            let x = (tx * TILE + i * (TILE / count)) as f32;
            let z = (tz * TILE + j * (TILE / count)) as f32;
            let y = if water { WATER } else { height(x, z) };
            let normal = if water {
                Vec3::Y
            } else {
                Vec3::new(
                    height(x - 1., z) - height(x + 1., z),
                    2.,
                    height(x, z - 1.) - height(x, z + 1.),
                )
                .normalize()
            };
            let k = m.positions.len() as u32;
            m.positions.push([x, y, z]);
            m.normals.push(normal.to_array());
            m.uvs.push([x / 18., z / 18.]);
            if i < count && j < count {
                m.indices
                    .extend([k, k + stride, k + 1, k + 1, k + stride, k + stride + 1]);
            }
        }
    }
    m.compute_bounds();
    m
}

pub fn build(engine: &mut SceneBuilder, assets: &Path) -> Result<()> {
    let reg = engine.assets();
    let air = &mut engine.render_config().atmosphere;
    air.fog_height_params = [0.00066, 0.0011, 0., 0.016];
    air.fog_albedo_and_aerial = [0.66, 0.78, 0.93, 0.7];
    air.mist_band_params = [10., 16., 36., 155.];
    air.mist_density_and_globals[0] = 0.0018;
    let surface = &mut engine.render_config().world_surface;
    surface.triplanar_scales = [0.081, 0.13, 0.045, 0.07];
    surface.ground_mask_params = [24., 108., 0.59, 0.86];
    surface.ground_tint_prop_alt = [0.35, 0.53, 0.28, 124.];
    surface.coat_altitude = [98., 143., 0.96, 1.];
    let soil = reg
        .insert_named(
            "Alpine slopes",
            MaterialAsset {
                name: "Alpine slopes".into(),
                shading: ShadingModel::Terrain,
                flags: MaterialFlags::TRIPLANAR_LAYERS,
                base_color: [0.39, 0.51, 0.66, 1.],
                albedo_tex: Some(texture(&reg, assets, "cliff_side/diffuse.jpg")?),
                detail_tex_a: Some(texture(&reg, assets, "snow_02/diffuse.jpg")?),
                detail_tex_c: Some(texture(&reg, assets, "forest_ground_04/diffuse.jpg")?),
                roughness: 0.94,
                ..Default::default()
            },
        )
        .id;
    let river = reg
        .insert_named(
            "Jade river",
            MaterialAsset {
                name: "Jade river".into(),
                shading: ShadingModel::Water,
                base_color: [0.009, 0.061, 0.073, 1.],
                water_wave_params: [1.2, 1.8, 0., 0.],
                water_foam_strength: 0.038,
                roughness: 0.19,
                ..Default::default()
            },
        )
        .id;
    for z in -3..3 {
        for x in -3..3 {
            for water in [false, true] {
                if water && !((-1..=0).contains(&z) && (-2..=1).contains(&x)) {
                    continue;
                }
                let mesh = tile(x, z, water);
                let id = reg.insert_named(&mesh.name.clone(), mesh).id;
                engine.world().spawn(EntitySpawnDesc {
                    tags: T::PERSISTENT
                        | T::VISIBLE
                        | if water {
                            T::WATER_EFFECT
                        } else {
                            T::CAST_SHADOW
                        },
                    mesh: id,
                    material: if water { river } else { soil },
                    ..Default::default()
                })?;
            }
        }
    }
    Ok(())
}
