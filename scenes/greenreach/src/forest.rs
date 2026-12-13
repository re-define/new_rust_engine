use super::*;
use engine_assets::skin_foliage_mesh;
use engine_procgen::{Grid, PointPattern, Scatter};
use engine_render_core::PcgMode;
use scene_shared::{
    Lcg,
    landscape::{Tree, foliage, rock_shell},
};

pub fn build(engine: &mut SceneBuilder, cells: &mut Cells, assets: &Path) -> Result<()> {
    let pattern: &dyn PointPattern = match engine.render_config().options.pcg {
        PcgMode::Scatter => &Scatter,
        PcgMode::Grid => &Grid,
        PcgMode::Off => return Ok(()),
    };
    let reg = engine.assets();
    let pine = Tree::load(&reg, assets, "imperial_pine", [0.035, 0.117, 0.065, 1.])?;
    let banyan = Tree::load(&reg, assets, "sacred_banyan", [0.165, 0.274, 0.063, 1.])?;
    let mut fern = load_clod_v2(&assets.join("citadel/blossom_fern.clod"))?.mesh;
    skin_foliage_mesh(&mut fern);
    let fern = reg.insert_named("Ground ferns", fern).id;
    let fern_mat = foliage(&reg, "Fern fronds", [0.112, 0.221, 0.045, 1.]);
    let rock = load_clod_v2(&assets.join("environments/boulder_01/boulder_01.clod"))?.mesh;
    let (lo, hi) = bounds(&rock);
    let rock_proxy = reg.insert_named("Distant crags", rock_shell(&rock)).id;
    let rock = reg.insert_named("Crags", rock).id;
    let granite = reg
        .insert_named(
            "Gneiss",
            MaterialAsset {
                name: "Gneiss".into(),
                shading: ShadingModel::Terrain,
                flags: engine_assets::MaterialFlags::TRIPLANAR_LAYERS,
                base_color: [0.39, 0.46, 0.54, 1.],
                albedo_tex: Some(texture(&reg, assets, "cliff_side/diffuse.jpg")?),
                roughness: 0.92,
                ..Default::default()
            },
        )
        .id;

    // Low undergrowth and a broken stone bank in the foreground, kept out of
    // the traffic lanes and away from the water channel.
    let mut edge = Lcg::new(228119);
    for side in [-1., 1.] {
        for j in 0..180 {
            let z = -179. + j as f32 * 2. + edge.range(-0.68, 0.68);
            let x = side * edge.range(9.7, 15.5);
            let y = basin::ground(x, z);
            if y < basin::WATER - 0.4 {
                continue;
            }
            let rot = Quat::from_rotation_y(edge.range(0., std::f32::consts::TAU));
            let mut item = if edge.next_f32() < 0.21 || y < basin::WATER + 0.65 {
                row(
                    rock,
                    granite,
                    Vec3::new(x, y - 0.44, z),
                    Vec3::splat(edge.range(0.7, 1.67)),
                )
            } else {
                let mut bush = row(
                    fern,
                    fern_mat,
                    Vec3::new(x, y - 0.1, z),
                    Vec3::splat(edge.range(0.83, 1.62)),
                );
                bush.tags.insert(T::WIND_ANIMATED);
                bush
            };
            item.rotation = rot;
            item.tags.insert(T::CLUSTER_LOD);
            cells.add(item, false);
        }
    }
    // Fixed lattice and per-site seed keep authored placements stable when the
    // streaming cell size, NPC count or traversal order changes.
    for j in 0..124 {
        for i in 0..124 {
            let mut rng = Lcg::new(73437 + (i + 124 * j) as u64 * 131);
            let [u, v] = pattern.offset([i, j], [rng.next_f32(), rng.next_f32()]);
            let x = (i as f32 + 0.1 + 0.8 * u - 62.) * 9.;
            let z = (j as f32 + 0.1 + 0.8 * v - 62.) * 9.;
            let r = x.hypot(z * 0.91);
            let y = basin::ground(x, z);
            if y < basin::WATER - 1.
                || r > 510.
                || (x.abs() < 16. && z.abs() < 234.)
                || ((x.abs() - 47.).abs() < 17. && (z.abs() - 165.).abs() < 17.)
                || (x.abs() < 31. && (z.abs() - 201.).abs() < 26.)
            {
                continue;
            }
            let rot = Quat::from_rotation_y(rng.range(0., std::f32::consts::TAU));
            let ridge = (y / 110.).clamp(0., 1.);
            if y < basin::WATER + 2. || rng.next_f32() < 0.08 + 0.25 * ridge {
                let size = rng.range(2.2, 6.) * (1. + 4.5 * ridge);
                let scale = size / (hi.y - lo.y);
                let p = Vec3::new(x, y - lo.y * scale - size * 0.38, z);
                let mut item = row(rock, granite, p, Vec3::splat(scale));
                item.rotation = rot;
                item.tags.insert(T::CLUSTER_LOD);
                cells.add_with_proxy(item, (size > 4.).then_some(rock_proxy));
                continue;
            }
            let clearing = 0.09 + 0.15 * (z * 0.123 + x * 0.085).sin() + 0.79 * ridge;
            if rng.next_f32() < clearing || y > 110. {
                continue;
            }
            let broad = y < 38. && rng.next_f32() < 0.28;
            let tree = if broad { &banyan } else { &pine };
            let height = if broad {
                rng.range(7., 12.)
            } else {
                rng.range(9., 19.)
            };
            tree.plant(
                cells,
                Vec3::new(x, y - 0.34, z),
                height * (1. - 0.38 * ridge),
                rot,
            );
            if r < 250. {
                for _ in 0..3 {
                    let fx = x + rng.range(-4., 4.);
                    let fz = z + rng.range(-4., 4.);
                    let fy = basin::ground(fx, fz);
                    if fy < basin::WATER || fx.abs() < 10. {
                        continue;
                    }
                    let mut item = row(
                        fern,
                        fern_mat,
                        Vec3::new(fx, fy - 0.1, fz),
                        Vec3::splat(rng.range(0.6, 1.45)),
                    );
                    item.tags.insert(T::WIND_ANIMATED | T::CLUSTER_LOD);
                    item.rotation = rot;
                    cells.add(item, false);
                }
            }
        }
    }
    Ok(())
}
