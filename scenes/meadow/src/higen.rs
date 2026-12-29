//! Dense zero-entity `FastGeoPage` grass data layer, foreground wildflowers, and rolling-hill
//! UE 5.10 PCG `HiGenRuntime` micro-scatter installation.

use crate::{
    PropPose, PropVisual, assets, det_rand,
    materials::MeadowMaterials,
    season::{MEADOW_GRASS_LAYER, SeasonalProp},
    spawn_seasonal_prop,
    terrain::{terrain_height, terrain_normal},
};
use anyhow::Result;
use engine_sim::authoring::{
    AssetId, BiomeEvaluationOptions, BiomeLayerRule, DataLayerEntry, DataLayerState,
    EntityTags as T, FastGeoInstance, FastGeoPage, FastGeoTransformMode, HiGenConfig, HiGenTier,
    skin_foliage_mesh,
};
use engine_sim::{HiGenAssetSpec, HiGenRuntime, HiGenSurface, scene::SceneBuilder};
use glam::{DVec3, IVec3, Quat, Vec3};
use std::{collections::HashMap, f32::consts::TAU, sync::Arc};

struct MeadowHillSurface {
    bell_xz: [f32; 2],
}

impl HiGenSurface for MeadowHillSurface {
    fn height(&self, x: f32, z: f32) -> f32 {
        terrain_height(x, z)
    }
    fn normal(&self, x: f32, z: f32) -> Vec3 {
        terrain_normal(x, z)
    }
    fn shore_distance(&self, _x: f32, _z: f32) -> f32 {
        50.0
    }
    fn is_excluded(&self, x: f32, z: f32) -> bool {
        let dx = x - self.bell_xz[0];
        let dz = z - self.bell_xz[1];
        dx * dx + dz * dz < 14.0 * 14.0 || x.abs() > 110.0 || z.abs() > 110.0
    }
}

pub(crate) fn install_meadow_grass_and_higen(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
    bell_xz: [f32; 2],
    hatch_xz: [f32; 2],
    boulder_mesh0: AssetId,
) -> Result<Vec<SeasonalProp>> {
    let mut seed = 0x1357_9BDF_u32;
    install_grass_layer(builder, mats, bell_xz, hatch_xz, &mut seed)?;
    let wildflowers = spawn_wildflowers(builder, mats, bell_xz, &mut seed)?;
    install_hill_scatter(builder, bell_xz, boulder_mesh0, mats.rock_mat);
    Ok(wildflowers)
}

fn install_grass_layer(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
    bell_xz: [f32; 2],
    hatch_xz: [f32; 2],
    seed: &mut u32,
) -> Result<()> {
    let [bell_x, bell_z] = bell_xz;
    let [hx, hz] = hatch_xz;

    let mut grass_raw = assets::build_grass_tuft_mesh();
    skin_foliage_mesh(&mut grass_raw);
    let grass_mesh = builder
        .assets()
        .insert_named("meadow/mesh/grass_tuft", grass_raw);

    let mut grass_page = FastGeoPage::new(IVec3::ZERO, 0);
    grass_page.instances.reserve(760);

    for _ in 0..760 {
        let gx = (det_rand(seed) * 2.0 - 1.0) * 10.5;
        let gz = -8.5 + det_rand(seed) * 17.2;
        let d_bell = ((gx - bell_x).powi(2) + (gz - bell_z).powi(2)).sqrt();
        if d_bell < 3.15 {
            continue;
        }
        let d_hatch = ((gx - hx).powi(2) + (gz - hz).powi(2)).sqrt();
        if d_hatch < 1.85 {
            continue;
        }
        let path_z = 2.45 + 0.38 * gx + 0.045 * gx * gx;
        if (-3.4..=4.6).contains(&gx) && (gz - path_z).abs() < 0.78 && det_rand(seed) < 0.82 {
            continue;
        }
        let gy = terrain_height(gx, gz) - 0.03;
        let gn = terrain_normal(gx, gz);
        let align = Quat::from_rotation_arc(Vec3::Y, gn);
        let yaw = Quat::from_rotation_y(det_rand(seed) * TAU);
        let sc = 0.85 + det_rand(seed) * 0.55;
        grass_page.instances.push(FastGeoInstance {
            world_position: DVec3::new(gx as f64, gy as f64, gz as f64),
            rotation: align * yaw,
            scale: Vec3::new(sc * 1.18, sc, sc * 1.18),
            mesh: grass_mesh.id,
            material: mats.grass_id,
            assembly: AssetId::INVALID,
            tint: [1.0; 4],
            tags: T::VISIBLE | T::CLUSTER_LOD | T::WIND_ANIMATED,
            bounds_radius: 1.2,
            max_draw_distance_m: 260.0,
        });
    }
    grass_page.compact_clusters(
        builder.world().config().chunk_size_m,
        FastGeoTransformMode::Auto,
    );
    builder
        .world()
        .define_data_layer(MEADOW_GRASS_LAYER, "MeadowGrass");
    anyhow::ensure!(
        builder.world().add_data_layer_content(
            MEADOW_GRASS_LAYER,
            DataLayerEntry {
                coord: IVec3::ZERO,
                fast_geo: Some(Arc::new(grass_page)),
                entities: Vec::new(),
            },
        ),
        "Meadow grass layer is unavailable"
    );
    builder
        .world()
        .set_data_layer_state(MEADOW_GRASS_LAYER, DataLayerState::Activated)?;
    Ok(())
}

fn spawn_wildflowers(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
    bell_xz: [f32; 2],
    seed: &mut u32,
) -> Result<Vec<SeasonalProp>> {
    let [bell_x, bell_z] = bell_xz;
    let flower_mesh = builder.assets().insert_named(
        "meadow/mesh/wildflower",
        assets::build_wildflower_cluster_mesh(),
    );
    let mut wildflowers = Vec::with_capacity(115);

    for i in 0..115_usize {
        let fx = (det_rand(seed) * 2.0 - 1.0) * 7.8;
        let fz = -2.0 + det_rand(seed) * 10.0;
        let d_bell = ((fx - bell_x).powi(2) + (fz - bell_z).powi(2)).sqrt();
        if d_bell < 3.3 {
            continue;
        }
        let fy = terrain_height(fx, fz);
        let pose = PropPose::new(
            DVec3::new(fx as f64, fy as f64, fz as f64),
            Quat::from_rotation_y(det_rand(seed) * TAU),
            Vec3::splat(0.85 + det_rand(seed) * 0.65),
        );
        let material = if i.is_multiple_of(3) {
            mats.flower_yellow_mat
        } else {
            mats.flower_blue_mat
        };
        wildflowers.push(spawn_seasonal_prop(
            builder,
            &format!("Wildflower_{i}"),
            pose,
            PropVisual {
                mesh: flower_mesh.id,
                material,
                cast_shadow: false,
                bounds_radius: 0.6,
            },
        )?);
    }

    Ok(wildflowers)
}

fn install_hill_scatter(
    builder: &mut SceneBuilder,
    bell_xz: [f32; 2],
    boulder_mesh0: AssetId,
    rock_material: AssetId,
) {
    let mut higen_catalog = HashMap::new();
    higen_catalog.insert(
        1,
        HiGenAssetSpec {
            mesh: boulder_mesh0,
            material: rock_material,
            assembly: AssetId::INVALID,
            bounds_radius: 1.4,
            tags: T::VISIBLE | T::CAST_SHADOW | T::CLUSTER_LOD,
            max_draw_distance_m: 160.0,
            collider_shape: None,
            sink_y: 0.14,
            slope_align: 0.45,
        },
    );
    builder.install_higen(HiGenRuntime::new(
        HiGenConfig {
            world_seed: 0x4D45_4144,
            tiers: vec![HiGenTier {
                grid_size_m: 32.0,
                generation_radius_m: 64.0,
                cleanup_radius_m: 84.0,
                max_cells_per_frame: 6,
                rules: vec![BiomeLayerRule {
                    layer_id: 1,
                    min_altitude: -12.0,
                    max_altitude: 42.0,
                    min_normal_y: 0.65,
                    max_normal_y: 1.0,
                    min_shore_dist: 1.0,
                    competition_radius: 4.5,
                    scale_range: [0.22, 0.52],
                    candidates_per_chunk: 48,
                }],
                options: BiomeEvaluationOptions {
                    cross_layer_exclusion: false,
                    steepness_falloff: 0.15,
                },
            }],
            direction_weight: 0.55,
            max_budget_ms: 2.0,
        },
        Arc::new(MeadowHillSurface { bell_xz }),
        higen_catalog,
    ));
}
