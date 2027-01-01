//! Daylight mixed woodland streamed as compact, deterministic 128 m cells.
mod botany;
mod shoot;
mod surfaces;
mod terrain;
#[cfg(test)]
mod tests;
mod trees;
mod undergrowth;

use crate::{assets::MeshAcc, det_rand};
use anyhow::{Result, ensure};
use engine_render_api::GpuAtmosphereParams;
use engine_sim::{
    authoring::{
        AssetHandle, AssetId, AssetRegistry, ChunkBlueprint, EntitySpawnDesc, EntityTags as T,
        FastGeoInstance, FastGeoPage, FastGeoTransformMode, FoliageGeometry, LightComponent,
        LightKind, MaterialAsset, MeshAsset, MeshFlags, skin_foliage_mesh_in_bounds,
    },
    scene::{CelestialFrame, SceneBuilder, SceneClock},
};
use glam::{IVec3, Vec3};
use std::{path::Path, sync::Arc};

const CELL: f32 = 128.;
const HALF: i32 = 10;
const TREES: usize = 750;

#[derive(Clone, Copy)]
struct Part {
    mesh: AssetId,
    material: AssetId,
    radius: f32,
}

/// Authored once. Each stroke also emits a surface for ray queries.
/// Both representations use one root and one wind frame.
#[derive(Default)]
struct Plant {
    full: MeshAcc,
    reduced: MeshAcc,
}

#[derive(Clone, Copy)]
struct Finish {
    full: AssetId,
    reduced: AssetId,
}

impl Finish {
    fn solid(id: AssetId) -> Self {
        Self {
            full: id,
            reduced: id,
        }
    }
}

impl Plant {
    fn register(
        self,
        assets: &AssetRegistry,
        name: &str,
        material: Finish,
        envelope: [f32; 2],
        canopy: bool,
    ) -> Part {
        let [height, radius] = envelope;
        let mut full = self.full.finish(name);
        let mut reduced = self.reduced.finish(&format!("{name} projection"));
        let center = Vec3::from_array(full.bounds_center);
        let bound = full
            .bounds_radius
            .max(center.distance(Vec3::from_array(reduced.bounds_center)) + reduced.bounds_radius);
        for mesh in [&mut full, &mut reduced] {
            mesh.bounds_center = center.to_array();
            mesh.bounds_radius = bound;
            skin_foliage_mesh_in_bounds(mesh, 0., height, radius);
        }
        if canopy {
            for (mesh, id) in [(&mut reduced, material.reduced), (&mut full, material.full)] {
                mesh.flags |= MeshFlags::ALLOW_VOXEL_FALLBACK;
                let surface = assets
                    .get(AssetHandle::<MaterialAsset>::new(id))
                    .expect("registered canopy surface");
                mesh.bind_bake_surface(&surface, assets);
            }
        }
        let ray_mesh = assets
            .insert_named(&format!("forest/mesh/{name}/rays"), reduced)
            .id;
        let part = Part::new(assets, name, full, material.full);
        assets.insert_with_id(
            part.mesh,
            FoliageGeometry {
                ray_mesh,
                ray_material: material.reduced,
                canopy_height_m: if canopy { height.round() as u8 } else { 0 },
            },
        );
        part
    }
}

impl Part {
    fn new(assets: &AssetRegistry, name: &str, mesh: MeshAsset, material: AssetId) -> Self {
        Self {
            radius: mesh.bounds_radius,
            mesh: assets.insert_named(&format!("forest/mesh/{name}"), mesh).id,
            material,
        }
    }

    fn at(self, pose: FastGeoInstance) -> FastGeoInstance {
        FastGeoInstance {
            mesh: self.mesh,
            material: self.material,
            ..pose
        }
    }
}

fn radial(angle: f32) -> Vec3 {
    Vec3::new(angle.cos(), 0., angle.sin())
}

fn sun() -> Vec3 {
    Vec3::new(-0.31, 0.83, -0.50).normalize()
}

fn daylight(hour: f32) -> CelestialFrame {
    CelestialFrame {
        hour,
        phase: "Woodland daylight",
        true_sun_dir: sun(),
        true_moon_dir: -sun(),
        exposure_ev: -0.69,
        wind_strength: 0.4,
    }
}

fn environment(builder: &mut SceneBuilder) -> Result<()> {
    let config = builder.render_config();
    config.page_budgets.hardware_brick_jobs = 1 << 21;
    config.atmosphere = GpuAtmosphereParams {
        aerial_and_airglow: [0.63, 0.84, 0.98, 0.44],
        horizon_haze: [30., 196., 51., 0.],
        cloud_layer: [1250., 320., 0., 1.6],
        cloud_wind: [4., 1., 6200., 0.95],
        atmosphere_globals: [0.18, 0., 0., 0.],
    };
    config.stylized = crate::season::stylized_params(0., 0., 0.);
    config.stylized.penumbra_params[0] = 0.34;
    config.stylized.shadow_tint_sky = [0.94, 1.0, 1.07, 1.];
    config.stylized.sky_horizon_haze = [0.69, 1.32, 1.85, 1.];
    config.stylized.sky_zenith_cloud = [0.10, 0.46, 1.75, 0.29];
    config.stylized.cloud_lit_params = [3.2, 3.5, 3.8, 1.05];
    config.options.clouds = engine_sim::CloudMode::Clear;
    config.options.pcg = engine_sim::PcgMode::Off;
    config.options.particles = engine_sim::ParticleMode::Off;
    builder.world().spawn(EntitySpawnDesc {
        name: "Forest sun".into(),
        tags: T::PERSISTENT | T::LIGHT,
        rotation: LightComponent::aiming_rotation(-sun()),
        light: Some(
            LightComponent::directional([1., 0.92, 0.79], 6.6, 0.27, 0.).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    builder.world().spawn(EntitySpawnDesc {
        name: "Woodland skylight".into(),
        tags: T::PERSISTENT | T::LIGHT,
        light: Some(LightComponent {
            kind: LightKind::Hemisphere {
                ground_color: [0.42, 0.36, 0.22],
            },
            color: [0.67, 0.78, 1.],
            intensity: 0.36,
            casts_shadows: false,
        }),
        ..Default::default()
    })?;
    Ok(())
}

fn in_clearing(x: f32, z: f32) -> bool {
    (x - terrain::trail(z)).abs() < 2.85
        || (x + 3.).hypot(z + 16.) < 9.
        || (x - 1.).hypot(z - 27.) < 9.
}

fn plant_cell(page: &mut FastGeoPage, trees: &[trees::Tree; 4], seed: &mut u32) -> Result<()> {
    // Jitter a finer lattice, then sample without replacement. Excluding the
    // trail or a glade cannot silently change the population of its cell.
    const SIDE: usize = 32;
    const STEP: f32 = CELL / SIDE as f32;
    const MARGIN: f32 = 0.58;
    let mut candidates = Vec::with_capacity(SIDE * SIDE);
    let origin = page.coord.as_vec3() * CELL;
    for i in 0..SIDE * SIDE {
        let x =
            origin.x + (i % SIDE) as f32 * STEP + MARGIN + (STEP - 2. * MARGIN) * det_rand(seed);
        let z =
            origin.z + (i / SIDE) as f32 * STEP + MARGIN + (STEP - 2. * MARGIN) * det_rand(seed);
        if !in_clearing(x, z) {
            let gap = (x * 0.17 + z * 0.21).cos() + (x * 0.23 - z * 0.14).sin();
            candidates.push((det_rand(seed) + gap * 0.13, x, z));
        }
    }
    ensure!(
        candidates.len() >= TREES,
        "too little planting area in forest cell {:?}",
        page.coord
    );
    candidates.select_nth_unstable_by(TREES - 1, |a, b| a.0.total_cmp(&b.0));
    for &(_, x, z) in &candidates[..TREES] {
        let root = terrain::ground(x, z);
        let stand = 0.22 * (x * 0.058 + z * 0.03).sin() + 0.18 * (x * 0.085 - z * 0.081).cos();
        let pick = det_rand(seed);
        let species = if pick < 0.51 + stand + root.y * 0.004 {
            usize::from(det_rand(seed) < 0.51)
        } else {
            2 + usize::from(det_rand(seed) < 0.57)
        };
        trees[species].plant(page, root, seed);
    }
    Ok(())
}

pub(super) fn build(builder: &mut SceneBuilder, _: &Path, _: usize) -> Result<SceneClock> {
    ensure!(
        builder.world().config().chunk_size_m == CELL,
        "forest requires {CELL} m horizontal cells"
    );
    environment(builder)?;
    let assets = builder.assets();
    let leaves = shoot::Shoot::new(&assets, shoot::Kind::Oak);
    undergrowth::install(builder, &leaves);
    let trees = trees::library(&assets, &leaves);
    let soil = surfaces::opaque(&assets, "duff", surfaces::duff());
    let mut total = 0;
    for z in -HALF..HALF {
        for x in -HALF..HALF {
            let coord = IVec3::new(x, 0, z);
            let tile = Part::new(
                &assets,
                &format!("floor-{x}-{z}"),
                terrain::tile(coord),
                soil,
            );
            if !builder.needs_source_cell(coord) {
                continue;
            }
            let mut page = FastGeoPage::new(coord, 0);
            page.instances.reserve(TREES * 2 + 1);
            page.instances.push(tile.at(FastGeoInstance {
                world_position: (coord.as_vec3() * CELL).as_dvec3(),
                tags: T::VISIBLE,
                ..Default::default()
            }));
            let mut seed =
                (x as u32).wrapping_mul(73856093) ^ (z as u32).wrapping_mul(19349663) ^ 0x38a2c2f1;
            plant_cell(&mut page, &trees, &mut seed)?;
            total += TREES;
            page.compact_clusters(CELL, FastGeoTransformMode::Auto);
            builder.publish_cells([ChunkBlueprint {
                coord,
                fast_geo: Some(Arc::new(page)),
                ..Default::default()
            }]);
        }
    }
    if total > 0 {
        println!(
            "Forest | generated trees={total}, source cells={}, cell width={CELL} m",
            total / TREES
        );
    }
    Ok(SceneClock {
        hour: 11.0,
        cycle_seconds: 0.,
        video_cycle_multiplier: 0.,
        audit_shots: &[
            ("trail", 0., false),
            ("glade", 0.11, false),
            ("canopy", 0.41, true),
        ],
        sky: daylight,
    })
}
