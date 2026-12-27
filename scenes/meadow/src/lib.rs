//! Stylized Diving Bell Meadow (`--scene meadow`):
//! Faithful Rust + Vulkan + Slang recreation of the UE5 stylized full-pipeline workflow
//! (`BV1FHCczFEpZ`): painterly soft-cel shading, Saturated Penumbra post-process,
//! Ramp-shaded towering Ghibli cumulus clouds, unified-normal leaf canopies with 3-stage
//! seasonal shedding, world-space grass color patches, real-time character grass flattening
//! & winter snow footprints, and GPU Niagara seasonal weather VFX.

mod assets;
mod higen;
mod materials;
mod runner;
mod season;
mod terrain;
mod textures;

use anyhow::Result;
use engine_assets::{GpuWorldSurfaceParams, MaterialAsset, ShadingModel};
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_render_api::{
    GpuAtmosphereParams, GpuStylizedParams, RvtConfig, RvtMaterialType, RvtVolumeDesc, RvtWorld,
};
use engine_sim::scene::{CelestialFrame, SceneBuilder, SceneClock, SceneRegistry};
use engine_vfx::VfxWorld;
use engine_world::{DrawDistance, EntitySpawnDesc, LightComponent, Phase};
use glam::{DVec3, Quat, Vec3};
use higen::install_meadow_grass_and_higen;
use materials::register_meadow_materials;
use runner::spawn_stylized_runner;
use season::{
    HangingGarment, MeadowClock, SeasonController, SeasonControllerDesc, SeasonalProp,
};
use std::{path::Path, sync::Arc};
use terrain::{build_meadow_terrain_mesh, terrain_height};

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("meadow", build, |eye| eye)
}

#[inline]
pub(crate) fn det_rand(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    ((*seed >> 8) as f32) * (1.0 / 16_777_216.0)
}

#[inline]
pub(crate) fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * u,
        a[1] + (b[1] - a[1]) * u,
        a[2] + (b[2] - a[2]) * u,
    ]
}

fn sample_meadow_sky(hour: f32) -> CelestialFrame {
    let sun = Vec3::new(-0.78, 0.46, 0.42).normalize();
    CelestialFrame {
        hour,
        phase: "Stylized Meadow Sun",
        true_sun_dir: sun,
        true_moon_dir: Vec3::new(0.4, 0.5, -0.7).normalize(),
        exposure_ev: -0.65,
        wind_strength: 0.68,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_prop(
    builder: &mut SceneBuilder,
    name: &str,
    pos: DVec3,
    rot: Quat,
    scale: Vec3,
    mesh: AssetId,
    material: AssetId,
    cast_shadow: bool,
    bounds_radius: f32,
    movable: bool,
) -> Result<EntityId> {
    let mut tags = T::VISIBLE | T::CLUSTER_LOD | T::PERSISTENT;
    if movable {
        tags |= T::MOVABLE;
    }
    if cast_shadow {
        tags |= T::CAST_SHADOW;
    }
    let id = builder.world().spawn(EntitySpawnDesc {
        name: name.to_owned(),
        world_position: pos,
        rotation: rot,
        scale,
        mesh,
        material,
        tags,
        bounds_radius,
        ..Default::default()
    })?;
    builder
        .world()
        .insert_component(id, DrawDistance::new(260.0, 380.0).unwrap());
    Ok(id)
}

fn build(builder: &mut SceneBuilder, assets_root: &Path, _count: usize) -> Result<SceneClock> {
    let assets = builder.assets();

    // 1. Initial Summer stylized sky, penumbra post-process, and world surface config
    builder.render_config().world_surface = GpuWorldSurfaceParams {
        triplanar_scales: [0.06, 0.08, 0.07, 0.05],
        coat_altitude: [-12.0, -8.0, 0.0, 1.0],
        coat_tint_rough: [0.95, 0.97, 1.0, 0.36],
        ground_tint_prop_alt: [1.0, 1.0, 1.0, -12.0],
        weather_and_globals: [0.0, -8.0, 0.0, 1.0 / 60.0],
        ..Default::default()
    };
    builder.render_config().atmosphere = GpuAtmosphereParams {
        aerial_and_airglow: [0.66, 0.88, 0.98, 0.22],
        horizon_haze: [36.0, 145.0, 80.0, 0.0],
        cloud_layer: [1250.0, 320.0, 0.0, 1.6],
        cloud_wind: [4.0, 1.0, 6200.0, 0.95],
        atmosphere_globals: [0.18, 0.0, 0.0, 0.0],
    };
    builder.render_config().stylized = GpuStylizedParams {
        penumbra_params: [1.55, 0.34, 0.25, 0.60],
        penumbra_color_range: [0.78, 1.24, 0.64, 1.15],
        shadow_tint_sky: [0.52, 0.76, 1.32, 1.0],
        sky_zenith_cloud: [0.14, 0.58, 2.15, 0.72],
        sky_horizon_haze: [1.45, 2.25, 2.75, 0.76],
        cloud_lit_params: [4.20, 4.10, 3.85, 1.24],
        cloud_shadow_drift: [0.72, 1.18, 2.15, 0.0],
    };
    builder.render_config().options.particles = engine_sim::ParticleMode::Off;
    builder.render_config().options.pcg = engine_sim::PcgMode::Off;
    builder.render_config().options.clouds = engine_sim::CloudMode::Clear;

    // 2. Dramatic 3/4 upper-left raking directional sunlight + static physics arena floor
    let sun_dir = Vec3::new(-0.78, 0.46, 0.42).normalize();
    builder.world().spawn(EntitySpawnDesc {
        name: "MeadowSun".into(),
        tags: T::PERSISTENT | T::LIGHT,
        rotation: LightComponent::aiming_rotation(-sun_dir),
        light: Some(
            LightComponent::directional([1.0, 0.94, 0.84], 9.5, 0.55, 0.0).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;

    let ground_col = builder.world().spawn(EntitySpawnDesc {
        name: "MeadowPhysicsFloor".into(),
        world_position: DVec3::new(0.0, -0.25, 0.0),
        tags: T::PERSISTENT | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity: ground_col,
        position: DVec3::new(0.0, -0.25, 0.0),
        rotation: Quat::IDENTITY,
        kind: BodyKind::Static,
        shape: engine_assets::ColliderShape::Box {
            half_extents: [140.0, 0.25, 140.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.85,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });

    // 3. Register systematic Runtime Virtual Texture (`256m × 256m`, `8192²`) & procedural materials
    let mut rvt_world = RvtWorld::new();
    let rvt_vol = rvt_world.register_volume(RvtVolumeDesc {
        name: "MeadowWorldRvt".into(),
        material_type: RvtMaterialType::SurfaceAndHeight,
        config: RvtConfig {
            world_origin_xz: [-128.0, -128.0],
            world_size_m: 256.0,
            virtual_resolution: 8192,
            physical_tiles_per_row: 16,
            max_bakes_per_frame: 16,
        },
        height_bounds_y: [-20.0, 50.0],
        surface_blend_height_m: 0.42,
    });
    for stamp in season::meadow_footpath_stamps(rvt_vol) {
        rvt_world.add_static_stamp(rvt_vol, stamp);
    }
    rvt_world.request_preload(rvt_vol, [0.0, 1.0], 14.0, 0);
    builder.world().insert_resource(rvt_world);

    let mats = register_meadow_materials(&assets);

    // 4. Spawn Lightweight Uniform `64×64` NDAG Terrain driven by UE6 Nanite Tessellation + RVT
    let terrain_mesh = assets.insert_named("meadow/mesh/terrain", build_meadow_terrain_mesh());
    spawn_prop(
        builder,
        "MeadowTerrain",
        DVec3::ZERO,
        Quat::IDENTITY,
        Vec3::ONE,
        terrain_mesh.id,
        mats.seasonal.terrain_id,
        false,
        190.0,
        false,
    )?;

    // 5. Spawn Tilted Overgrown Diving Bell Landmark + Canopy + Bare Branches
    let bell_x = -0.8_f32;
    let bell_z = -2.6_f32;
    let bell_y = terrain_height(bell_x, bell_z) - 0.48;
    let bell_pos = DVec3::new(bell_x as f64, bell_y as f64, bell_z as f64);
    let bell_rot = Quat::from_euler(glam::EulerRot::YXZ, 0.12, -0.06, -0.23);

    let bell_mesh = assets.insert_named("meadow/mesh/bell_hull", assets::build_diving_bell_hull_mesh());
    let (cav_mesh_raw, glass_mesh_raw) = assets::build_diving_bell_glass_and_cavity_mesh();
    let cav_mesh = assets.insert_named("meadow/mesh/bell_cavity", cav_mesh_raw);
    let glass_mesh = assets.insert_named("meadow/mesh/bell_glass", glass_mesh_raw);
    let branches_mesh =
        assets.insert_named("meadow/mesh/canopy_branches", assets::build_canopy_branches_mesh());
    let [leaf_s0, leaf_s1, leaf_s2] = assets::build_canopy_leaf_stages();
    let leaf_m0 = assets.insert_named("meadow/mesh/canopy_s0", leaf_s0);
    let leaf_m1 = assets.insert_named("meadow/mesh/canopy_s1", leaf_s1);
    let leaf_m2 = assets.insert_named("meadow/mesh/canopy_s2", leaf_s2);

    spawn_prop(builder, "DivingBell_Hull", bell_pos, bell_rot, Vec3::ONE, bell_mesh.id, mats.bell_mat, true, 8.0, false)?;
    spawn_prop(builder, "DivingBell_Cavity", bell_pos, bell_rot, Vec3::ONE, cav_mesh.id, mats.cavity_mat, false, 4.0, false)?;
    spawn_prop(builder, "DivingBell_Glass", bell_pos, bell_rot, Vec3::ONE, glass_mesh.id, mats.glass_mat, false, 4.0, false)?;
    spawn_prop(builder, "DivingBell_Branches", bell_pos, bell_rot, Vec3::ONE, branches_mesh.id, mats.bark_mat, true, 9.0, false)?;

    let canopy_e0 = spawn_prop(builder, "DivingBell_Leaves0", bell_pos, bell_rot, Vec3::ONE, leaf_m0.id, mats.seasonal.canopy_id, true, 9.0, true)?;
    let canopy_e1 = spawn_prop(builder, "DivingBell_Leaves1", bell_pos, bell_rot, Vec3::ONE, leaf_m1.id, mats.seasonal.canopy_id, true, 9.0, true)?;
    let canopy_e2 = spawn_prop(builder, "DivingBell_Leaves2", bell_pos, bell_rot, Vec3::ONE, leaf_m2.id, mats.seasonal.canopy_id, true, 9.0, true)?;
    let canopy_stages = [
        SeasonalProp { entity: canopy_e0, base_pos: bell_pos, base_rot: bell_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: canopy_e1, base_pos: bell_pos, base_rot: bell_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: canopy_e2, base_pos: bell_pos, base_rot: bell_rot, base_scale: Vec3::ONE },
    ];

    let hatch_mesh = assets.insert_named("meadow/mesh/buried_hatch", assets::build_buried_hatch_mesh());
    let hx = 5.4_f32;
    let hz = 5.4_f32;
    let hy = terrain_height(hx, hz) - 0.42;
    spawn_prop(
        builder,
        "BuriedHullHatch",
        DVec3::new(hx as f64, hy as f64, hz as f64),
        Quat::from_euler(glam::EulerRot::YXZ, -0.5, 0.25, 0.35),
        Vec3::ONE,
        hatch_mesh.id,
        mats.bell_mat,
        true,
        4.0,
        false,
    )?;

    // 6. Clothesline & 4 Colorful Fluttering Garments
    let pole_x = -5.5_f32;
    let pole_z = -1.6_f32;
    let pole_base = DVec3::new(pole_x as f64, terrain_height(pole_x, pole_z) as f64, pole_z as f64);
    let pole_top_local = Vec3::new(-0.18, 2.75, 0.0);
    let bell_collar_world = bell_pos + (bell_rot * Vec3::new(-2.45, 3.35, 0.55)).as_dvec3();
    let anchor_local = (bell_collar_world - pole_base).as_vec3();
    let line_mesh = assets.insert_named(
        "meadow/mesh/clothesline",
        assets::build_clothesline_pole_and_rope_mesh(pole_top_local, anchor_local),
    );
    spawn_prop(builder, "Clothesline_PoleRope", pole_base, Quat::IDENTITY, Vec3::ONE, line_mesh.id, mats.bark_mat, true, 6.0, false)?;

    let shirt_mesh = assets.insert_named("meadow/mesh/shirt", assets::build_garment_mesh(false));
    let pants_mesh = assets.insert_named("meadow/mesh/pants", assets::build_garment_mesh(true));
    let garment_specs = [
        (0.18_f32, true, [0.22, 0.38, 0.64, 1.0], "Clothes_BluePants"),
        (0.42_f32, false, [0.95, 0.78, 0.14, 1.0], "Clothes_YellowShirt"),
        (0.68_f32, false, [0.80, 0.18, 0.18, 1.0], "Clothes_RedShirt"),
        (0.92_f32, false, [0.92, 0.92, 0.90, 1.0], "Clothes_WhiteShirt"),
    ];
    let rope_dir = (anchor_local - pole_top_local).normalize_or(Vec3::X);
    let garment_yaw = Quat::from_rotation_y((-rope_dir.z).atan2(rope_dir.x));
    let mut garments = Vec::new();
    for (idx, (t_rope, is_pants, col, gname)) in garment_specs.into_iter().enumerate() {
        let sag = 4.0 * t_rope * (1.0 - t_rope) * 0.42;
        let p_local = pole_top_local.lerp(anchor_local, t_rope) - Vec3::Y * sag;
        let gpos = pole_base + p_local.as_dvec3();
        let gmat = assets.insert_named(
            &format!("meadow/mat/garment_{idx}"),
            MaterialAsset {
                name: gname.into(),
                shading: ShadingModel::TOON,
                base_color: col,
                roughness: 0.78,
                ..Default::default()
            },
        );
        let ent = spawn_prop(
            builder,
            gname,
            gpos,
            garment_yaw,
            Vec3::ONE,
            if is_pants { pants_mesh.id } else { shirt_mesh.id },
            gmat.id,
            true,
            1.4,
            true,
        )?;
        garments.push(HangingGarment {
            entity: ent,
            base_pos: gpos,
            base_rot: garment_yaw,
            phase: idx as f32 * 1.4,
        });
    }

    // 7. Foreground Warning Signs & Chain-Link Fences
    let sx = 3.85_f32;
    let sz = 5.45_f32;
    let sign_base = DVec3::new(sx as f64, terrain_height(sx, sz) as f64, sz as f64);
    let sign_rot = Quat::from_euler(glam::EulerRot::YXZ, -0.32, 0.05, -0.09);
    let post_mesh = assets.insert_named("meadow/mesh/sign_post", assets::build_sign_post_mesh());
    let plate_tri = assets.insert_named("meadow/mesh/sign_plate_tri", assets::build_sign_plate_mesh(0.95));
    let plate_cir = assets.insert_named("meadow/mesh/sign_plate_cir", assets::build_sign_plate_mesh(0.86));
    spawn_prop(builder, "WarningSign_Post", sign_base, sign_rot, Vec3::ONE, post_mesh.id, mats.fence_pipe_mat, true, 3.0, false)?;
    spawn_prop(
        builder,
        "WarningSign_YellowTri",
        sign_base + (sign_rot * Vec3::new(0.0, 2.02, 0.06)).as_dvec3(),
        sign_rot,
        Vec3::ONE,
        plate_tri.id,
        mats.warn_mat,
        true,
        1.5,
        false,
    )?;
    spawn_prop(
        builder,
        "WarningSign_NoWalk",
        sign_base + (sign_rot * Vec3::new(-0.04, 1.18, 0.06)).as_dvec3(),
        sign_rot * Quat::from_rotation_z(0.08),
        Vec3::ONE,
        plate_cir.id,
        mats.nowalk_mat,
        true,
        1.5,
        false,
    )?;

    let (fence_frame_raw, fence_wire_raw) = assets::build_fence_segment_meshes(3.8, 0.96);
    let fence_frame = assets.insert_named("meadow/mesh/fence_frame", fence_frame_raw);
    let fence_wire = assets.insert_named("meadow/mesh/fence_wire", fence_wire_raw);
    for (i, (fx, fz, yaw, tilt)) in [
        (-5.2_f32, 7.6_f32, 0.28_f32, 0.14_f32),
        (-2.3_f32, 8.6_f32, -0.06_f32, -0.10_f32),
        (4.1_f32, 7.5_f32, -0.22_f32, 0.12_f32),
        (7.2_f32, 6.8_f32, -0.35_f32, -0.08_f32),
    ]
    .into_iter()
    .enumerate()
    {
        let fpos = DVec3::new(fx as f64, terrain_height(fx, fz) as f64, fz as f64);
        let frot = Quat::from_euler(glam::EulerRot::YXZ, yaw, 0.08, tilt);
        spawn_prop(builder, &format!("FenceFrame_{i}"), fpos, frot, Vec3::ONE, fence_frame.id, mats.fence_pipe_mat, true, 3.0, false)?;
        spawn_prop(builder, &format!("FenceWire_{i}"), fpos, frot, Vec3::ONE, fence_wire.id, mats.fence_wire_mat, false, 3.0, false)?;
    }

    // 8. Faceted Stylized Boulders & Painterly Bushes
    let boulder_meshes = [
        assets.insert_named("meadow/mesh/rock_0", assets::build_stylized_boulder_mesh(101)),
        assets.insert_named("meadow/mesh/rock_1", assets::build_stylized_boulder_mesh(202)),
        assets.insert_named("meadow/mesh/rock_2", assets::build_stylized_boulder_mesh(303)),
    ];
    let rock_placements: &[(f32, f32, f32, f32)] = &[
        (-5.9, 2.2, 1.35, 0.4),
        (-6.7, 1.4, 0.88, 1.8),
        (-5.0, 2.9, 0.65, 2.5),
        (4.8, 0.4, 1.10, 0.9),
        (5.7, -0.3, 0.78, 2.1),
        (3.9, 0.9, 0.56, 3.4),
        (-9.5, -5.5, 1.25, 1.1),
        (9.2, -6.2, 1.15, 2.8),
        (-14.5, -14.0, 1.45, 0.6),
        (13.0, -16.5, 1.35, 1.9),
        (-4.5, -18.0, 1.05, 3.1),
        (6.8, -22.0, 1.25, 0.2),
        (-19.0, -28.0, 1.65, 2.4),
        (18.5, -26.0, 1.50, 1.4),
    ];
    for (i, &(rx, rz, rs, ryaw)) in rock_placements.iter().enumerate() {
        let ry = terrain_height(rx, rz) + rs * 0.22;
        spawn_prop(
            builder,
            &format!("MeadowBoulder_{i}"),
            DVec3::new(rx as f64, ry as f64, rz as f64),
            Quat::from_rotation_y(ryaw),
            Vec3::new(rs * 1.1, rs * 0.85, rs),
            boulder_meshes[i % boulder_meshes.len()].id,
            mats.rock_mat,
            true,
            rs * 2.0,
            false,
        )?;
    }

    let (twig_raw, bs0_raw, bs1_raw) = assets::build_stylized_bush_meshes();
    let bush_twig_mesh = assets.insert_named("meadow/mesh/bush_twigs", twig_raw);
    let bush_s0_mesh = assets.insert_named("meadow/mesh/bush_s0", bs0_raw);
    let bush_s1_mesh = assets.insert_named("meadow/mesh/bush_s1", bs1_raw);

    let bush_spots: &[(f32, f32, f32)] = &[
        (-8.2, 6.2, 2.3),
        (-7.4, 4.4, 1.7),
        (7.8, 6.4, 2.5),
        (8.4, 4.2, 1.9),
        (6.4, 3.6, 1.45),
        (-7.2, 0.6, 1.35),
        (-5.2, -4.6, 1.25),
        (3.4, -1.8, 1.20),
        (6.2, -3.2, 1.40),
        (10.5, -5.8, 1.55),
        (-10.8, -6.4, 1.60),
        (-15.0, -15.5, 1.8),
        (-6.0, -19.5, 1.5),
        (8.5, -18.0, 1.7),
        (16.0, -16.5, 1.9),
        (-12.0, -30.0, 2.1),
        (3.5, -34.0, 1.9),
        (15.5, -32.0, 2.2),
    ];
    let mut bush_stage0 = Vec::new();
    let mut bush_stage1 = Vec::new();
    for (i, &(bx, bz, bs)) in bush_spots.iter().enumerate() {
        let bpos = DVec3::new(bx as f64, terrain_height(bx, bz) as f64 - 0.12, bz as f64);
        let brot = Quat::from_rotation_y(i as f32 * 1.17);
        let bscale = Vec3::splat(bs);
        spawn_prop(builder, &format!("BushTwigs_{i}"), bpos, brot, bscale, bush_twig_mesh.id, mats.bark_mat, true, bs * 1.8, false)?;
        let e0 = spawn_prop(builder, &format!("BushLeaf0_{i}"), bpos, brot, bscale, bush_s0_mesh.id, mats.seasonal.bush_id, true, bs * 1.8, true)?;
        let e1 = spawn_prop(builder, &format!("BushLeaf1_{i}"), bpos, brot, bscale, bush_s1_mesh.id, mats.seasonal.bush_id, true, bs * 1.8, true)?;
        bush_stage0.push(SeasonalProp { entity: e0, base_pos: bpos, base_rot: brot, base_scale: bscale });
        bush_stage1.push(SeasonalProp { entity: e1, base_pos: bpos, base_rot: brot, base_scale: bscale });
    }

    // 9. Zero-Entity FastGeo Grass, Wildflowers & Rolling-Hill PCG HiGen Scatter
    let wildflowers = install_meadow_grass_and_higen(
        builder,
        &mats,
        [bell_x, bell_z],
        [hx, hz],
        boulder_meshes[0].id,
    )?;

    // 10. Winter-Only Snowman + Red Scarf + Traveler's Backpack
    let (sm_body_raw, sm_scarf_raw, pack_raw) = assets::build_winter_snowman_and_backpack_meshes();
    let sm_body = assets.insert_named("meadow/mesh/snowman_body", sm_body_raw);
    let sm_scarf = assets.insert_named("meadow/mesh/snowman_scarf", sm_scarf_raw);
    let pack_mesh = assets.insert_named("meadow/mesh/backpack", pack_raw);

    let sm_x = -2.95_f32;
    let sm_z = -0.15_f32;
    let sm_pos = DVec3::new(sm_x as f64, terrain_height(sm_x, sm_z) as f64, sm_z as f64);
    let sm_rot = Quat::from_rotation_y(0.28);
    let pk_x = -3.65_f32;
    let pk_z = -0.25_f32;
    let pk_pos = DVec3::new(pk_x as f64, terrain_height(pk_x, pk_z) as f64, pk_z as f64);
    let pk_rot = Quat::from_euler(glam::EulerRot::YXZ, 0.45, 0.0, 0.12);

    let sm_e0 = spawn_prop(builder, "WinterSnowman_Body", sm_pos, sm_rot, Vec3::ONE, sm_body.id, mats.snow_mat, true, 1.5, true)?;
    let sm_e1 = spawn_prop(builder, "WinterSnowman_Scarf", sm_pos, sm_rot, Vec3::ONE, sm_scarf.id, mats.scarf_mat, true, 1.5, true)?;
    let pk_e = spawn_prop(builder, "WinterTraveler_Backpack", pk_pos, pk_rot, Vec3::ONE, pack_mesh.id, mats.pack_mat, true, 1.2, true)?;
    builder.world().set_visible(sm_e0, false);
    builder.world().set_visible(sm_e1, false);
    builder.world().set_visible(pk_e, false);
    let winter_props = vec![
        SeasonalProp { entity: sm_e0, base_pos: sm_pos, base_rot: sm_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: sm_e1, base_pos: sm_pos, base_rot: sm_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: pk_e, base_pos: pk_pos, base_rot: pk_rot, base_scale: Vec3::ONE },
    ];

    // 11. Spawn Stylized UAF Explorer Character & Register UE6 Niagara Weather VFX
    let clock = Arc::new(MeadowClock::new());
    let runner_ent = spawn_stylized_runner(builder, assets_root, Arc::clone(&clock))?;

    let mut vfx = VfxWorld::new();
    let vfx_pollen = vfx.register_system(season::summer_pollen_vfx());
    let vfx_leaves = vfx.register_system(season::autumn_leaves_vfx());
    let vfx_snow = vfx.register_system(season::winter_snowfall_vfx());
    let vfx_step_puff = vfx.register_system(season::winter_footstep_puff_vfx());
    builder.world().insert_resource(vfx);

    // 12. Install Central `SeasonController` ECS System (`Phase::LateTransform`)
    let mut controller = SeasonController::new(SeasonControllerDesc {
        clock,
        assets,
        materials: mats.seasonal,
        rvt_vol,
        runner_entity: runner_ent,
        canopy_stages,
        bush_stage0,
        bush_stage1,
        wildflowers,
        garments,
        winter_props,
        vfx_pollen,
        vfx_leaves,
        vfx_snow,
        vfx_step_puff,
    });
    let sys_id = builder.systems().add(move |world, ctx, _cmds| {
        controller.tick(world, ctx.time.game_end_s, ctx.dt());
    });
    builder.systems().set_name(sys_id, "MeadowSeasonController");
    builder.systems().set_phase(sys_id, Phase::LateTransform);

    println!("Stylized Meadow | Diving Bell + 3-Season Controller + Interactive Grass/Snow + Niagara Weather ready");

    Ok(SceneClock {
        hour: 13.5,
        cycle_seconds: 1800.0,
        video_cycle_multiplier: 1.0,
        audit_shots: &[
            ("summer_hero", 0.06, false),
            ("autumn_hero", 0.45, false),
            ("winter_hero", 0.76, false),
        ],
        sky: sample_meadow_sky,
    })
}
