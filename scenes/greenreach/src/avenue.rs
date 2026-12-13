use super::*;
use engine_mover::MoverInputCmd;
use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
use scene_shared::{
    Lcg,
    couriers::{self, Courier},
    landscape::{solid, tiled},
    paint,
};

pub(super) const GATES: [f32; 4] = [-123., -23., 45., 160.];

struct Runner {
    home: DVec3,
    speed: f32,
}

impl AgentBehavior for Runner {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let p = agent.mover.state.position;
        if p.y < -2. {
            return AgentMotion {
                teleport: Some(self.home),
                ..Default::default()
            };
        }
        let lane = self.home.x.abs() as f32;
        let pos = p.as_vec3();
        let radial = Vec3::new(pos.x, 0., pos.z - pos.z.clamp(-159., 159.));
        let outward = radial.normalize_or(Vec3::X * self.home.x.signum() as f32);
        let tangent = Vec3::Y.cross(outward);
        let forward = (tangent + outward * (lane - radial.length()).clamp(-0.82, 0.82)).normalize();
        AgentMotion {
            input: MoverInputCmd {
                move_intent: forward,
                look_dir: forward,
                sprint_down: self.speed > 2.,
                ..Default::default()
            },
            speeds: Some((self.speed.min(1.8), self.speed.max(2.4))),
            ..Default::default()
        }
    }
}

fn plan(i: usize, count: usize) -> Courier {
    let mut rng = Lcg::new(907 + i as u64 * 6599);
    let col = i % 8;
    let lane = (col as f32 - 3.5) * 1.32;
    let rows = count.div_ceil(8);
    let stride = (305. / rows as f32).min(6.6);
    let z = -61. + ((i / 8) as f32 * stride + 91.).rem_euclid(305.) - 91.;
    let home = Vec3::new(
        lane + rng.range(-0.14, 0.14),
        0.,
        z + rng.range(-0.29, 0.29) * stride,
    )
    .as_dvec3();
    let speed = if col == 0 || col == 7 {
        rng.range(1.36, 1.78)
    } else {
        rng.range(2.8, 3.75)
    };
    Courier {
        home,
        jade: col < 4,
        behavior: Box::new(Runner { home, speed }),
    }
}

// The citadel meshes store the authored finish index in UV.x.
fn inlay(reg: &AssetRegistry, key: &str, primary: [f32; 3], secondary: [f32; 3]) -> AssetId {
    let bronze = ([0.7, 0.32, 0.055], 0.39, 0.64);
    let pale = ([0.57, 0.41, 0.27], 0.73, 0.05);
    let dark = ([0.035, 0.052, 0.069], 0.76, 0.13);
    let verdigris = ([0.026, 0.136, 0.122], 0.48, 0.35);
    let swatches = [
        (primary, 0.61, 0.21),
        bronze,
        (secondary, 0.69, 0.15),
        dark,
        verdigris,
        pale,
        bronze,
        ([0.94, 0.56, 0.15], 0.34, 0.5),
    ];
    let lut = engine_assets::primitives::build_uv_lut_texture(key, &swatches);
    reg.insert_named(
        key,
        MaterialAsset {
            name: key.into(),
            base_color: [1.; 4],
            flags: engine_assets::MaterialFlags::UV_LUT,
            uv_lut_tex: Some(reg.insert_named(&format!("{key}/swatches"), lut)),
            ..Default::default()
        },
    )
    .id
}

pub fn build(
    engine: &mut SceneBuilder,
    cells: &mut Cells,
    assets: &Path,
    count: usize,
) -> Result<()> {
    let reg = engine.assets();
    let stone = reg
        .insert_named(
            "Cut limestone",
            MaterialAsset {
                name: "Cut limestone".into(),
                roughness: 0.82,
                albedo_tex: Some(texture(&reg, assets, "medieval_blocks_05/diffuse.jpg")?),
                normal_tex: Some(texture(&reg, assets, "medieval_blocks_05/nor_gl.jpg")?),
                ..Default::default()
            },
        )
        .id;
    let ivory = paint(&reg, "Pale sandstone", [0.43, 0.32, 0.225, 1.], 0.04);
    let basalt = paint(&reg, "Volcanic stone", [0.074, 0.109, 0.135, 1.], 0.12);
    let gold = paint(&reg, "Temple bronze", [0.72, 0.36, 0.095, 1.], 0.57);
    let turquoise = paint(&reg, "Verdigris", [0.026, 0.113, 0.103, 1.], 0.33);
    let crown = inlay(
        &reg,
        "Royal inlay",
        [0.052, 0.123, 0.11],
        [0.52, 0.39, 0.22],
    );
    let gate = inlay(&reg, "Gate inlay", [0.115, 0.19, 0.159], [0.63, 0.48, 0.32]);
    let light = reg
        .insert_named(
            "Hearth",
            MaterialAsset {
                name: "Hearth".into(),
                emissive: [4., 1.05, 0.16],
                shading: ShadingModel::Emitter,
                ..Default::default()
            },
        )
        .id;
    let deck = tiled(&reg, "Deck", [8., 10.]);
    let block = tiled(&reg, "Masonry", [4., 4.]);
    let arch = model(&reg, assets, "corinthian_arch")?;
    let needle = model(&reg, assets, "runic_obelisk")?;
    let shrine = model(&reg, assets, "sanctuary_shrine")?;
    let spire = model(&reg, assets, "astral_spire")?;
    let disc = model(&reg, assets, "relief_medallion")?;
    let jewel = reg
        .insert_named("Opal", engine_assets::primitives::uv_sphere(14, 10))
        .id;
    let size = Vec3::new(16., 1.4, 24.);
    let collider = solid(&reg, "Raised avenue", size);
    for i in -9..9 {
        let z = (i as f32 + 0.5) * 24.;
        let mut slab = row(deck, stone, Vec3::new(0., -0.7, z), size);
        slab.tags.insert(T::PHYSICS_CAPABLE | T::STATIC_COLLIDER);
        slab.physics_proxy = collider;
        cells.add(slab, true);
        for side in [-1., 1.] {
            let edge = |x: f32, y: f32| Vec3::new(side * x, y, z);
            cells.add(
                row(block, basalt, edge(7.6, 0.285), Vec3::new(0.74, 0.57, 24.)),
                true,
            );
            cells.add(
                row(block, ivory, edge(7.6, 0.64), Vec3::new(0.85, 0.14, 24.)),
                true,
            );
            cells.add(
                row(block, gold, edge(6.8, 0.016), Vec3::new(0.23, 0.032, 24.)),
                false,
            );
            cells.add(
                row(block, basalt, edge(0.4, 0.012), Vec3::new(0.12, 0.024, 24.)),
                false,
            );
            if (-60. ..85.).contains(&z) {
                cells.add(
                    row(block, stone, edge(6., -6.), Vec3::new(3.4, 10., 4.1)),
                    true,
                );
            }
            if i % 3 == 0 {
                cells.add(row(needle, crown, edge(9.1, -1.4), Vec3::splat(1.5)), true);
                cells.add(
                    row(block, stone, edge(9.1, -6.1), Vec3::new(5., 9.5, 5.)),
                    true,
                );
            } else {
                for dz in [-6., 6.] {
                    let p = edge(7.6, 0.) + Vec3::Z * dz;
                    cells.add(
                        row(
                            block,
                            basalt,
                            p + Vec3::Y * 1.34,
                            Vec3::new(0.58, 1.28, 0.58),
                        ),
                        false,
                    );
                    cells.add(
                        row(block, gold, p + Vec3::Y * 2., Vec3::new(0.85, 0.15, 0.85)),
                        false,
                    );
                    let mut lamp = row(jewel, light, p + Vec3::Y * 2.38, Vec3::splat(0.65));
                    lamp.light = Some(engine_world::LightComponent::point(
                        [1., 0.36, 0.09],
                        13.,
                        7.,
                        0.27,
                    ));
                    cells.add(lamp, false);
                }
            }
        }
    }

    for z in GATES {
        cells.add(row(arch, gate, Vec3::Z * z, Vec3::splat(1.84)), true);
        for side in [-1., 1.] {
            cells.add(
                row(
                    shrine,
                    crown,
                    Vec3::new(side * 8.22, 17.9, z),
                    Vec3::splat(1.6),
                ),
                true,
            );
            let mut face = row(
                disc,
                gold,
                Vec3::new(0., 16.5, z + side * 1.64),
                Vec3::splat(1.44),
            );
            if side < 0. {
                face.rotation = Quat::from_rotation_y(std::f32::consts::PI);
            }
            cells.add(face, true);
        }
    }
    for (axis, scale) in [(1., 1.), (-1., 0.65)] {
        let z = 201. * axis;
        for level in 0..7 {
            let i = level as f32;
            cells.add(
                row(
                    block,
                    if level % 2 == 0 { stone } else { basalt },
                    Vec3::new(0., -0.34 + i * 1.1, z),
                    Vec3::new(52. - i * 3., 1.12, 40. - i * 2.),
                ),
                true,
            );
        }
        cells.add(
            row(
                spire,
                crown,
                Vec3::new(0., 6.75, z),
                Vec3::new(3.7, 4.3 * scale, 3.7),
            ),
            true,
        );
        for side in [-1., 1.] {
            for step in [-1., 1.] {
                let p = Vec3::new(19.5 * side, 4., z + 13.5 * step);
                cells.add(row(needle, gold, p, Vec3::splat(3. * scale)), true);
            }
            let p = Vec3::new(47. * side, 0., z - 36. * axis);
            cells.add(row(block, stone, p, Vec3::new(24., 25., 24.)), true);
            cells.add(
                row(
                    spire,
                    turquoise,
                    p + Vec3::Y * 12.3,
                    Vec3::splat(2.5 * scale),
                ),
                true,
            );
        }
    }
    if count > 0 {
        // Keep the procession moving even when the camera circles over the mountains.
        engine.set_simulation_origins(&[-DVec3::Z * 87., DVec3::Z * 87.])?;
    }
    couriers::spawn(engine, assets, count, |i| plan(i, count))
}
