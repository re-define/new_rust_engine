//! Flagship Original Level: "Skybridge Grand Concourse" (天穹浮桥大枢纽)
//! Purpose-built showcase for `new_rust_engine` exercising every core subsystem at scale:
//! - 1.2 km × 1.2 km multi-district world with 50+ 64m×64m CPU 4-state streamed ChunkBlueprints
//!   (`Unloaded <-> ProxyOnly <-> LoadedDormant <-> ActiveSim`) + 10 GPU `.pages` virtual geometry sets
//! - High-precision sculpted procedural assets (Involute Clockwork Gears, 26m Cable-Stayed Pylons,
//!   Nested Celestial Gyroscope Rings, Faceted Floating Sky-Islands, Chamfered Monoliths, Launch Ramps)
//!   paired with all 10 `.clod` v2 monuments/groves and Stanford Dragon Guardians
//! - 240+ Rigged Silver-Wolf NPCs executing 6 distinct Mover 2.0 + UAF choreography cohorts across
//!   13 Kimodo-SOMA clip families (Start/Run/SkewWarp-Vault/Stop, Gap-Jump, Dash-Sprint,
//!   Tactical Strafe-Left/Right/Backward, Clockwork-Gear Circular Orbit, Ceremonial Idle/Slow-Walk)
//! - 120+ Active Rapier3D Dynamic Bodies (3 Counter-Rotating Kinematic Clockwork Gears, Twin Kinetic
//!   Bowling Launch Chutes smashing 48 Domino Monoliths & 36 Crystal Pyramid Blocks, 4 Spring Catapults)
//! - 40+ Physical Light Entities spanning ALL 7 LightKind types (Directional, Point, Spot, RectArea,
//!   DiskArea, TubeArea neon bridge strips, Hemisphere) under a continuous Golden Hour -> Night arc.

use scene_shared::{Lcg, SceneLightRig, load_clod_raw};
mod assets;
use anyhow::Result;
use assets::{
    MAT_BASALT, MAT_GOLD, MAT_JADE, MAT_MARBLE, MAT_SAPPHIRE, build_beveled_monolith,
    build_celestial_gyroscope_ring, build_clockwork_gear, build_floating_island,
    build_kinetic_launch_ramp, build_proxy_floating_island, build_proxy_monument,
    build_skybridge_deck_segment, build_skybridge_pylon,
};
use engine_assets::{
    ColliderShape, MaterialAsset, MaterialFlags, MeshAsset, ShadingModel,
    gltf_loader::{load_gltf_scene, load_image_texture},
    merge_foliage_wood_canopy, primitives, skin_foliage_mesh, skin_foliage_mesh_in_bounds,
};
use engine_core::{AssetHandle, AssetId, EntityTags};
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::runtime::RotationMotor;
use engine_runtime::{
    NpcAgent,
    scene::{SceneBuilder, SceneRegistry},
};
use engine_uaf::{MotionBank, UafInstance, WarpTarget};
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent, LightKind};
use glam::{DVec3, IVec3, Mat4, Quat, Vec3};
use scene_shared::actors::PropRespawnBounds;
use scene_shared::actors::{StudioBehavior, install_locomotion};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, TAU};
use std::path::Path;
use std::sync::Arc;

/// Build the full 1.2 km "Skybridge Grand Concourse" scene directly on `SceneBuilder`.
fn build(engine: &mut SceneBuilder, assets_root: &Path, npc_count: usize) -> Result<SceneLightRig> {
    engine.set_respawn_policy(
        PropRespawnBounds {
            min_y: -16.0,
            max_abs_x: 96.0,
            max_abs_z: 260.0,
            respawn_anchor: DVec3::new(0.0, 5.5, -62.0),
        }
        .into_policy(),
    );
    let reg = engine.assets();

    // 1. Physical Materials (Architectural UV LUT + PBR metals + Jade Toon + Emitters + Foliage)
    let palette_tex = reg.insert_named(
        "sky::surface_palette",
        scene_shared::build_surface_lut("sky_surface_palette"),
    );
    let rock_tex = load_image_texture(
        &reg,
        "sky::rock_tex",
        &assets_root.join("environments/rock_face_03_diff_1k.jpg"),
        true,
    )
    .ok();

    let mat_arch_pbr = reg.insert_named(
        "sky::mat_arch_pbr",
        MaterialAsset {
            name: "Skybridge Architecture PBR".into(),
            shading: ShadingModel::Pbr,
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            flags: MaterialFlags::UV_LUT,
            uv_lut_tex: Some(palette_tex),
            ..Default::default()
        },
    );
    let mat_arch_toon = reg.insert_named(
        "sky::mat_arch_toon",
        MaterialAsset {
            name: "Skybridge Jade Toon".into(),
            shading: ShadingModel::Toon,
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            flags: MaterialFlags::UV_LUT,
            uv_lut_tex: Some(palette_tex),
            ..Default::default()
        },
    );
    let mat_stone = reg.insert_named(
        "sky::mat_stone",
        MaterialAsset {
            name: "Carved Skybridge Stone".into(),
            shading: ShadingModel::Terrain,
            base_color: [0.80, 0.78, 0.74, 1.0],
            metallic: 0.04,
            roughness: 0.65,
            albedo_tex: rock_tex,
            ..Default::default()
        },
    );
    let mat_dragon_bronze = reg.insert_named(
        "sky::mat_dragon_bronze",
        MaterialAsset {
            name: "Guardian Gilded Bronze".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.90, 0.68, 0.28, 1.0],
            metallic: 0.92,
            roughness: 0.22,
            ..Default::default()
        },
    );
    let mat_dragon_jade = reg.insert_named(
        "sky::mat_dragon_jade",
        MaterialAsset {
            name: "Guardian Imperial Jade".into(),
            shading: ShadingModel::Toon,
            base_color: [0.16, 0.70, 0.50, 1.0],
            metallic: 0.08,
            roughness: 0.24,
            ..Default::default()
        },
    );
    let mat_gold_metal = reg.insert_named(
        "sky::mat_gold",
        MaterialAsset {
            name: "Kinetic Gold".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.95, 0.76, 0.28, 1.0],
            metallic: 0.94,
            roughness: 0.18,
            ..Default::default()
        },
    );
    let mat_chrome = reg.insert_named(
        "sky::mat_chrome",
        MaterialAsset {
            name: "Kinetic Chrome".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.85, 0.89, 0.95, 1.0],
            metallic: 0.96,
            roughness: 0.14,
            ..Default::default()
        },
    );
    let mat_sapphire = reg.insert_named(
        "sky::mat_sapphire",
        MaterialAsset {
            name: "Spring Sapphire".into(),
            shading: ShadingModel::Toon,
            base_color: [0.18, 0.50, 0.96, 1.0],
            metallic: 0.18,
            roughness: 0.20,
            ..Default::default()
        },
    );
    let mat_emit_amber = reg.insert_named(
        "sky::mat_emit_amber",
        MaterialAsset {
            name: "Amber Astral Strip".into(),
            shading: ShadingModel::Emitter,
            base_color: [1.0, 0.68, 0.24, 1.0],
            emissive: [9.0, 4.8, 1.3],
            ..Default::default()
        },
    );
    let mat_emit_cyan = reg.insert_named(
        "sky::mat_emit_cyan",
        MaterialAsset {
            name: "Cyan Neon Strip".into(),
            shading: ShadingModel::Emitter,
            base_color: [0.22, 0.86, 1.0, 1.0],
            emissive: [1.3, 6.4, 9.0],
            ..Default::default()
        },
    );
    let mat_banyan_bark = reg.insert_named(
        "sky::mat_banyan_bark",
        MaterialAsset {
            shading: ShadingModel::Pbr,
            base_color: [0.36, 0.28, 0.21, 1.0],
            roughness: 0.86,
            ..Default::default()
        },
    );
    let mat_banyan_leaf = reg.insert_named(
        "sky::mat_banyan_leaf",
        MaterialAsset {
            shading: ShadingModel::Foliage,
            base_color: [0.16, 0.38, 0.12, 1.0],
            roughness: 0.68,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_pine_bark = reg.insert_named(
        "sky::mat_pine_bark",
        MaterialAsset {
            shading: ShadingModel::Pbr,
            base_color: [0.30, 0.20, 0.14, 1.0],
            roughness: 0.88,
            ..Default::default()
        },
    );
    let mat_pine_leaf = reg.insert_named(
        "sky::mat_pine_leaf",
        MaterialAsset {
            shading: ShadingModel::Foliage,
            base_color: [0.11, 0.28, 0.10, 1.0],
            roughness: 0.72,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_fern = reg.insert_named(
        "sky::mat_fern",
        MaterialAsset {
            shading: ShadingModel::Foliage,
            base_color: [0.22, 0.44, 0.15, 1.0],
            roughness: 0.62,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_cloud_sea = reg.insert_named(
        "sky::mat_cloud_sea",
        MaterialAsset {
            name: "Abyss Cloud Sea".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.14, 0.18, 0.26, 1.0],
            metallic: 0.02,
            roughness: 0.92,
            ..Default::default()
        },
    );

    // 2. Load ALL 10 high-precision `.clod` v2 assets + our 7 sculpted Skybridge meshes!
    let load_sky_clod = |file: &str| -> Result<MeshAsset> {
        load_clod_raw(&assets_root.join("citadel").join(file))
    };
    let load_clod = |name: &str, file: &str| -> Result<AssetHandle<MeshAsset>> {
        let mesh = load_sky_clod(file)?;
        Ok(reg.insert_named(name, mesh))
    };

    let m_spire = load_clod("sky::spire", "astral_spire.clod")?;
    let m_arch = load_clod("sky::arch", "corinthian_arch.clod")?;
    let m_obelisk = load_clod("sky::obelisk", "runic_obelisk.clod")?;
    let m_shrine = load_clod("sky::shrine", "sanctuary_shrine.clod")?;
    let m_medallion = load_clod("sky::medallion", "relief_medallion.clod")?;

    // Rig foliage `.clod` trees with 12-bone hierarchical Nanite Skinning (zero WPO!) AND merge
    // trunk + canopy into unified meshes whose DAG root SGGX Voxel Clusters render in `ProxyOnly`!
    let mut banyan_wood_mesh = load_sky_clod("sacred_banyan_wood.clod")?;
    let mut banyan_leaf_mesh = load_sky_clod("sacred_banyan_canopy.clod")?;
    let (b_miny, b_maxy, b_maxr) = [&banyan_wood_mesh, &banyan_leaf_mesh]
        .iter()
        .flat_map(|m| m.positions.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY, 0.05f32), |acc, p| {
            (
                acc.0.min(p[1]),
                acc.1.max(p[1]),
                acc.2.max(p[0].hypot(p[2])),
            )
        });
    skin_foliage_mesh_in_bounds(&mut banyan_wood_mesh, b_miny, b_maxy, b_maxr);
    skin_foliage_mesh_in_bounds(&mut banyan_leaf_mesh, b_miny, b_maxy, b_maxr);
    let m_banyan_unified = reg.insert_named(
        "sky::banyan_unified",
        merge_foliage_wood_canopy(
            "sky_banyan_unified",
            &[&banyan_wood_mesh],
            &[&banyan_leaf_mesh],
            0.0,
        ),
    );
    let m_banyan_wood = reg.insert_named("sky::banyan_wood", banyan_wood_mesh);
    let m_banyan_leaf = reg.insert_named("sky::banyan_leaf", banyan_leaf_mesh);

    let mut pine_wood_mesh = load_sky_clod("imperial_pine_wood.clod")?;
    let mut pine_leaf_mesh = load_sky_clod("imperial_pine_canopy.clod")?;
    let (p_miny, p_maxy, p_maxr) = [&pine_wood_mesh, &pine_leaf_mesh]
        .iter()
        .flat_map(|m| m.positions.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY, 0.05f32), |acc, p| {
            (
                acc.0.min(p[1]),
                acc.1.max(p[1]),
                acc.2.max(p[0].hypot(p[2])),
            )
        });
    skin_foliage_mesh_in_bounds(&mut pine_wood_mesh, p_miny, p_maxy, p_maxr);
    skin_foliage_mesh_in_bounds(&mut pine_leaf_mesh, p_miny, p_maxy, p_maxr);
    let m_pine_unified = reg.insert_named(
        "sky::pine_unified",
        merge_foliage_wood_canopy(
            "sky_pine_unified",
            &[&pine_wood_mesh],
            &[&pine_leaf_mesh],
            0.0,
        ),
    );
    let m_pine_wood = reg.insert_named("sky::pine_wood", pine_wood_mesh);
    let m_pine_leaf = reg.insert_named("sky::pine_leaf", pine_leaf_mesh);

    let mut fern_mesh = load_sky_clod("blossom_fern.clod")?;
    fern_mesh.flags |= engine_assets::MeshFlags::ALLOW_VOXEL_FALLBACK;
    skin_foliage_mesh(&mut fern_mesh);
    let m_fern = reg.insert_named("sky::fern", fern_mesh);

    let mat_voxel_banyan = reg.insert_named(
        "sky::mat_voxel_banyan",
        MaterialAsset {
            name: "Skybridge Voxel Banyan".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.18, 0.42, 0.13, 1.0],
            roughness: 0.72,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.32, 0.24, 0.17],
            vertex_palette_tip: [0.28, 0.50, 0.18],
            vertex_palette_tip_blend: 0.25,
            vertex_palette_variation: 0.18,
            ..Default::default()
        },
    );
    let mat_voxel_pine = reg.insert_named(
        "sky::mat_voxel_pine",
        MaterialAsset {
            name: "Skybridge Voxel Pine".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.13, 0.32, 0.11, 1.0],
            roughness: 0.74,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.26, 0.18, 0.12],
            vertex_palette_tip: [0.20, 0.40, 0.15],
            vertex_palette_tip_blend: 0.20,
            vertex_palette_variation: 0.18,
            ..Default::default()
        },
    );

    // Brand-new high-precision procedural sculpted Skybridge assets
    let m_gear_lg = reg.insert_named("sky::gear_large", build_clockwork_gear(24, 12.6, 0.85));
    let m_gear_md = reg.insert_named("sky::gear_med", build_clockwork_gear(20, 10.6, 0.85));
    let m_pylon = reg.insert_named("sky::pylon", build_skybridge_pylon());
    let m_deck_48 = reg.insert_named("sky::deck_48", build_skybridge_deck_segment(48.0, 22.0));
    let m_deck_32 = reg.insert_named("sky::deck_32", build_skybridge_deck_segment(32.0, 26.0));
    let m_gyro_in = reg.insert_named("sky::gyro_in", build_celestial_gyroscope_ring(12.2, 0.42));
    let m_gyro_mid = reg.insert_named("sky::gyro_mid", build_celestial_gyroscope_ring(15.0, 0.45));
    let m_gyro_out = reg.insert_named("sky::gyro_out", build_celestial_gyroscope_ring(17.8, 0.48));
    let m_island_south = reg.insert_named("sky::island_s", build_floating_island(38.0, 40.0, 11));
    let m_island_north = reg.insert_named("sky::island_n", build_floating_island(44.0, 46.0, 29));
    let m_island_far = reg.insert_named("sky::island_far", build_floating_island(22.0, 28.0, 73));
    let m_island_proxy =
        reg.insert_named("sky::island_proxy", build_proxy_floating_island(22.0, 28.0));
    let m_spire_proxy = reg.insert_named("sky::spire_proxy", build_proxy_monument(true));
    let m_obelisk_proxy = reg.insert_named("sky::obelisk_proxy", build_proxy_monument(false));
    let m_domino = reg.insert_named("sky::domino", build_beveled_monolith(MAT_MARBLE, MAT_GOLD));
    let m_hurdle = reg.insert_named("sky::hurdle", build_beveled_monolith(MAT_BASALT, MAT_GOLD));
    let m_jade_blk = reg.insert_named("sky::jade_blk", build_beveled_monolith(MAT_JADE, MAT_GOLD));
    let m_saph_blk = reg.insert_named(
        "sky::saph_blk",
        build_beveled_monolith(MAT_SAPPHIRE, MAT_GOLD),
    );
    let m_ramp = reg.insert_named("sky::ramp", build_kinetic_launch_ramp(18.0, 5.4, 5.8));
    let m_cube = reg.insert_named("sky::cube", primitives::unit_cube());
    let m_sphere = reg.insert_named("sky::sphere", primitives::uv_sphere(24, 16));

    let static_clod = EntityTags::VISIBLE
        | EntityTags::CAST_SHADOW
        | EntityTags::CLUSTER_LOD
        | EntityTags::SPATIALLY_LOADED;
    let foliage_tags = static_clod | EntityTags::VOXEL_FOLIAGE | EntityTags::WIND_ANIMATED;

    let spawn_box_collider =
        |eng: &mut SceneBuilder, name: &str, center: Vec3, half: Vec3, rot: Quat| -> Result<()> {
            let id = eng.world().spawn(EntitySpawnDesc {
                name: name.into(),
                world_position: center.as_dvec3(),
                rotation: rot,
                tags: EntityTags::SPATIALLY_LOADED
                    | EntityTags::PHYSICS_CAPABLE
                    | EntityTags::PHYSICS_ACTIVE
                    | EntityTags::STATIC_COLLIDER,
                ..Default::default()
            })?;
            eng.register_physics_body(PhysicsBodySpawn {
                entity: id,
                kind: BodyKind::Static,
                position: center.as_dvec3(),
                rotation: rot,
                shape: ColliderShape::Box {
                    half_extents: half.to_array(),
                },
                mass: 0.0,
                friction: 0.45,
                restitution: 0.25,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
            Ok(())
        };

    // Distant abyss cloud-sea plane far beneath floating islands (y = -54m), spanning 2.8 km
    engine.world().spawn(EntitySpawnDesc {
        name: "Cloud Abyss Horizon".into(),
        world_position: DVec3::new(0.0, -54.0, 0.0),
        scale: Vec3::new(2800.0, 1.0, 2800.0),
        bounds_radius: 1600.0,
        tags: EntityTags::VISIBLE | EntityTags::PERSISTENT,
        mesh: m_cube.id,
        material: mat_cloud_sea.id,
        ..Default::default()
    })?;

    let mut beacon_entities: Vec<(engine_core::EntityId, bool)> = Vec::new();
    let mut uplight_entities = Vec::new();

    // Load Stanford Dragon Guardians once
    let dragon_gltf = load_gltf_scene(
        &reg,
        "sky::dragon",
        &assets_root.join("scenes/dragon/dragon_core.gltf"),
        ShadingModel::Pbr,
    )?;
    let d_ext = (dragon_gltf.bounds_max - dragon_gltf.bounds_min)
        .max_element()
        .max(1e-3);
    let d_scale = 5.0 / d_ext;
    let d_pivot = Vec3::new(
        0.5 * (dragon_gltf.bounds_min.x + dragon_gltf.bounds_max.x),
        dragon_gltf.bounds_min.y,
        0.5 * (dragon_gltf.bounds_min.z + dragon_gltf.bounds_max.z),
    );
    let spawn_dragon =
        |eng: &mut SceneBuilder, label: &str, pos: Vec3, yaw: f32, is_jade: bool| -> Result<()> {
            eng.world().spawn(EntitySpawnDesc {
                name: format!("{label} Pedestal"),
                world_position: (pos + Vec3::Y * 0.9).as_dvec3(),
                rotation: Quat::from_rotation_y(yaw),
                scale: Vec3::new(3.2, 1.8, 3.2),
                tags: static_clod,
                mesh: m_cube.id,
                material: mat_stone.id,
                ..Default::default()
            })?;
            let drot = Quat::from_rotation_y(yaw);
            let dbase = pos + Vec3::Y * 1.8 - drot * (d_pivot * d_scale);
            let dmat = if is_jade {
                mat_dragon_jade
            } else {
                mat_dragon_bronze
            };
            let dtags = static_clod;
            for inst in &dragon_gltf.instances {
                let full = Mat4::from_scale_rotation_translation(Vec3::splat(d_scale), drot, dbase)
                    * inst.transform;
                let (sc, rt, tr) = full.to_scale_rotation_translation();
                eng.world().spawn(EntitySpawnDesc {
                    name: label.into(),
                    world_position: tr.as_dvec3(),
                    rotation: rt,
                    scale: sc,
                    bounds_radius: 4.0,
                    tags: dtags,
                    mesh: inst.mesh.id,
                    material: dmat.id,
                    ..Default::default()
                })?;
            }
            Ok(())
        };

    // =========================================================================
    // DISTRICT 1: SOUTH CELESTIAL GATE FLOATING ISLAND (Z = -150m)
    // =========================================================================
    engine.world().spawn(EntitySpawnDesc {
        name: "South Celestial Gate Island".into(),
        world_position: DVec3::new(0.0, 0.0, -150.0),
        bounds_radius: 46.0,
        tags: static_clod,
        mesh: m_island_south.id,
        material: mat_arch_pbr.id,
        ..Default::default()
    })?;
    spawn_box_collider(
        engine,
        "South Island Floor",
        Vec3::new(0.0, -0.5, -150.0),
        Vec3::new(36.0, 0.5, 36.0),
        Quat::IDENTITY,
    )?;

    // Twin Triumphal Corinthian Gate Arches flanking South Entry
    for &(ax, az, yaw) in &[
        (-11.5f32, -138.0f32, 0.0f32),
        (11.5, -138.0, 0.0),
        (0.0, -162.0, 0.0),
    ] {
        engine.world().spawn(EntitySpawnDesc {
            name: "South Celestial Gate Arch".into(),
            world_position: DVec3::new(ax as f64, 0.0, az as f64),
            rotation: Quat::from_rotation_y(yaw),
            scale: Vec3::splat(1.12),
            bounds_radius: 9.0,
            tags: static_clod,
            mesh: m_arch.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
    }
    spawn_dragon(
        engine,
        "South Jade Dragon",
        Vec3::new(-16.0, 0.0, -148.0),
        FRAC_PI_4,
        true,
    )?;
    spawn_dragon(
        engine,
        "South Bronze Dragon",
        Vec3::new(16.0, 0.0, -148.0),
        -FRAC_PI_4,
        false,
    )?;

    // Sanctuary Groves on South Island
    for &(tx, tz, is_banyan) in &[
        (-25.0f32, -142.0f32, true),
        (25.0, -142.0, true),
        (-24.0, -162.0, false),
        (24.0, -162.0, false),
        (-13.0, -172.0, true),
        (13.0, -172.0, true),
    ] {
        let (w, bm, l, lm) = if is_banyan {
            (
                m_banyan_wood,
                mat_banyan_bark,
                m_banyan_leaf,
                mat_banyan_leaf,
            )
        } else {
            (m_pine_wood, mat_pine_bark, m_pine_leaf, mat_pine_leaf)
        };
        let rot = Quat::from_rotation_y(tx * 0.2 + tz * 0.1);
        engine.world().spawn(EntitySpawnDesc {
            name: "South Grove Trunk".into(),
            world_position: DVec3::new(tx as f64, -0.05, tz as f64),
            rotation: rot,
            scale: Vec3::splat(1.05),
            tags: foliage_tags,
            mesh: w.id,
            material: bm.id,
            ..Default::default()
        })?;
        engine.world().spawn(EntitySpawnDesc {
            name: "South Grove Canopy".into(),
            world_position: DVec3::new(tx as f64, -0.05, tz as f64),
            rotation: rot,
            scale: Vec3::splat(1.05),
            tags: foliage_tags,
            mesh: l.id,
            material: lm.id,
            ..Default::default()
        })?;
    }

    // =========================================================================
    // SKYBRIDGE SPINE DECKS & 3 MONUMENTAL CABLE-STAYED PYLONS (Z = -120..+100)
    // =========================================================================
    for &dz in &[-96.0f32, -64.0, -32.0] {
        engine.world().spawn(EntitySpawnDesc {
            name: "Kinetic Arena Bridge Deck".into(),
            world_position: DVec3::new(0.0, 0.0, dz as f64),
            bounds_radius: 26.0,
            tags: static_clod,
            mesh: m_deck_32.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
    }
    spawn_box_collider(
        engine,
        "Kinetic Bridge Floor",
        Vec3::new(0.0, -0.5, -64.0),
        Vec3::new(14.5, 0.5, 52.0),
        Quat::IDENTITY,
    )?;

    for &dz in &[8.0f32, 56.0, 104.0] {
        engine.world().spawn(EntitySpawnDesc {
            name: "Parkour Viaduct Deck".into(),
            world_position: DVec3::new(0.0, 0.0, dz as f64),
            bounds_radius: 30.0,
            tags: static_clod,
            mesh: m_deck_48.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
    }
    spawn_box_collider(
        engine,
        "Viaduct Main Floor",
        Vec3::new(0.0, -0.5, 48.0),
        Vec3::new(12.0, 0.5, 76.0),
        Quat::IDENTITY,
    )?;

    // 3 Towering 26m Cable-Stayed Skybridge Pylons + 6 Spotlights + 8 TubeArea Neon Light Strips!
    for (pidx, &pz) in [-112.0f32, 8.0, 66.0].iter().enumerate() {
        engine.world().spawn(EntitySpawnDesc {
            name: format!("Skybridge Cable-Stayed Pylon {pidx}"),
            world_position: DVec3::new(0.0, 0.0, pz as f64),
            bounds_radius: 28.0,
            tags: static_clod,
            mesh: m_pylon.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
        // Twin downward Spotlights mounted on pylon arch crown (LightKind::Spot!)
        for side in [-1.0f32, 1.0] {
            let aim = Vec3::new(-side * 0.25, -0.92, 0.28).normalize();
            let lid = engine.world().spawn(EntitySpawnDesc {
                name: format!("Pylon {pidx} Spotlight"),
                world_position: DVec3::new((side * 7.5) as f64, 18.5, pz as f64),
                rotation: LightComponent::aiming_rotation(aim),
                tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
                light: Some(LightComponent {
                    kind: LightKind::Spot {
                        range: 42.0,
                        inner_cone_deg: 22.0,
                        outer_cone_deg: 46.0,
                        radius: 0.3,
                    },
                    color: if pidx == 1 {
                        [0.32, 0.85, 1.0]
                    } else {
                        [1.0, 0.74, 0.34]
                    },
                    intensity: 46.0,
                    casts_shadows: false,
                }),
                ..Default::default()
            })?;
            beacon_entities.push((lid, pidx != 1));
        }
    }

    // Glowing Emissive Neon Deck Strips + TubeArea Physical Light Entities flanking Viaduct & Kinetic Decks!
    for (idx, &sz) in [-80.0f32, -48.0, -4.0, 32.0, 74.0].iter().enumerate() {
        let warm = idx % 2 == 0;
        let emat = if warm { mat_emit_amber } else { mat_emit_cyan };
        let lcol = if warm {
            [1.0, 0.68, 0.24]
        } else {
            [0.22, 0.86, 1.0]
        };
        for side in [-1.0f32, 1.0] {
            let x = side * 10.6;
            engine.world().spawn(EntitySpawnDesc {
                name: format!("Deck Neon Rail Strip {idx}"),
                world_position: DVec3::new(x as f64, 0.42, sz as f64),
                scale: Vec3::new(0.18, 0.14, 24.0),
                tags: EntityTags::VISIBLE | EntityTags::SPATIALLY_LOADED,
                mesh: m_cube.id,
                material: emat.id,
                ..Default::default()
            })?;
            let lid = engine.world().spawn(EntitySpawnDesc {
                name: format!("Deck TubeArea Light {idx}"),
                world_position: DVec3::new((x - side * 0.8) as f64, 1.1, sz as f64),
                rotation: Quat::IDENTITY, // aim axis = -Z along bridge!
                tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
                light: Some(LightComponent {
                    kind: LightKind::TubeArea {
                        length: 22.0,
                        radius: 0.25,
                        range: 18.0,
                    },
                    color: lcol,
                    intensity: 18.0,
                    casts_shadows: false,
                }),
                ..Default::default()
            })?;
            beacon_entities.push((lid, warm));
        }
    }

    // =========================================================================
    // DISTRICT 2: KINETIC CLOCKWORK PROVING GROUNDS (Z = -100..-24) — 120+ RAPIER3D BODIES!
    // =========================================================================
    // 3 Giant Intermeshing Counter-Rotating Involute Clockwork Gears (Kinematic Rapier3D bodies!)
    let gear_specs = [
        (
            "Central Grand Clockwork Gear",
            DVec3::new(0.0, -0.32, -62.0),
            m_gear_lg,
            12.6f32,
            0.34f32,
        ),
        (
            "West Intermeshing Gear",
            DVec3::new(-22.2, -0.32, -62.0),
            m_gear_md,
            10.6,
            -0.40,
        ),
        (
            "East Intermeshing Gear",
            DVec3::new(22.2, -0.32, -62.0),
            m_gear_md,
            10.6,
            -0.40,
        ),
    ];
    for (name, center, mesh_h, radius, omega) in gear_specs {
        let gid = engine.world().spawn(EntitySpawnDesc {
            name: name.into(),
            world_position: center,
            bounds_radius: radius + 2.0,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::MOVABLE
                | EntityTags::SPATIALLY_LOADED
                | EntityTags::PHYSICS_CAPABLE
                | EntityTags::PHYSICS_ACTIVE
                | EntityTags::KINEMATIC,
            mesh: mesh_h.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: gid,
            kind: BodyKind::Kinematic,
            position: center,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box {
                half_extents: [radius * 0.9, 0.42, radius * 0.9],
            },
            mass: 0.0,
            friction: 0.85,
            restitution: 0.15,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        engine.add_motor(RotationMotor {
            entity: gid,
            center,
            axis: Vec3::Y,
            base_rot: Quat::IDENTITY,
            omega,
            angle: 0.0,
            is_kinematic_physics: true,
        });
    }

    // RectArea Uplights under the Clockwork Gears (LightKind::RectArea!)
    for &gx in &[-22.0f32, 0.0, 22.0] {
        let lid = engine.world().spawn(EntitySpawnDesc {
            name: "Clockwork Gear RectArea Uplight".into(),
            world_position: DVec3::new(gx as f64, 3.8, -62.0),
            rotation: LightComponent::aiming_rotation(Vec3::NEG_Y),
            tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
            light: Some(LightComponent {
                kind: LightKind::RectArea {
                    width: 8.0,
                    height: 8.0,
                    range: 26.0,
                    two_sided: true,
                },
                color: [1.0, 0.72, 0.32],
                intensity: 24.0,
                casts_shadows: false,
            }),
            ..Default::default()
        })?;
        uplight_entities.push(lid);
    }

    // Twin Sloped Kinetic Launch Ramps (X = +-9.2m, Z = -94m) launching Heavy Spheres into 48 Domino Monoliths!
    let ramp_pitch = (5.8f32 / 18.0f32).atan();
    for (side_idx, &sx) in [-9.0f32, 9.0].iter().enumerate() {
        let rpos = Vec3::new(sx, 0.0, -94.0);
        engine.world().spawn(EntitySpawnDesc {
            name: format!("Kinetic Bowling Launch Ramp {side_idx}"),
            world_position: rpos.as_dvec3(),
            bounds_radius: 14.0,
            tags: static_clod,
            mesh: m_ramp.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
        // Matching sloped static collider + side rails
        let rrot = Quat::from_rotation_x(ramp_pitch);
        spawn_box_collider(
            engine,
            "Ramp Track Collider",
            rpos + Vec3::new(0.0, 2.9, 0.0),
            Vec3::new(2.7, 0.25, 9.5),
            rrot,
        )?;
        for rs in [-1.0f32, 1.0] {
            spawn_box_collider(
                engine,
                "Ramp Rail Collider",
                rpos + Vec3::new(rs * 2.55, 3.4, 0.0),
                Vec3::new(0.2, 0.45, 9.5),
                rrot,
            )?;
        }

        // 8 Heavy Rolling Bronze/Gold Spheres staggered up each ramp (16 total!)
        for k in 0..8usize {
            let t = k as f32 / 7.0;
            let lz = -100.0 + t * 14.5;
            let ly = 6.0 * (1.0 - t) + 1.15;
            let lx = sx + ((k % 3) as f32 - 1.0) * 0.55;
            let spos = DVec3::new(lx as f64, ly as f64, lz as f64);
            let sid = engine.world().spawn(EntitySpawnDesc {
                name: format!("Heavy Bowling Sphere {side_idx}-{k}"),
                world_position: spos,
                scale: Vec3::splat(1.22),
                bounds_radius: 0.70,
                tags: EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::MOVABLE
                    | EntityTags::SPATIALLY_LOADED
                    | EntityTags::PHYSICS_CAPABLE
                    | EntityTags::PHYSICS_ACTIVE
                    | EntityTags::DYNAMIC_BODY,
                mesh: m_sphere.id,
                material: if k % 2 == 0 {
                    mat_gold_metal.id
                } else {
                    mat_chrome.id
                },
                ..Default::default()
            })?;
            engine.register_physics_body(PhysicsBodySpawn {
                entity: sid,
                kind: BodyKind::Dynamic,
                position: spos,
                rotation: Quat::IDENTITY,
                shape: ColliderShape::Sphere { radius: 0.61 },
                mass: 22.0,
                friction: 0.14,
                restitution: 0.52,
                linear_velocity: Vec3::new(0.0, 0.0, 12.5 + (k % 3) as f32 * 1.8),
                angular_velocity: Vec3::new(9.0, 0.0, 0.0),
            });
        }

        // 24 Tall Chamfered Marble/Gold Domino Monoliths per lane (48 total!) tightly spaced for cascading chain topple!
        for d in 0..24usize {
            let dz = -84.2 + d as f32 * 1.24;
            let curve_x = sx + ((d as f32 * 0.22).sin()) * 0.55;
            let dpos = DVec3::new(curve_x as f64, 1.15, dz as f64);
            let did = engine.world().spawn(EntitySpawnDesc {
                name: format!("Domino Monolith {side_idx}-{d}"),
                world_position: dpos,
                scale: Vec3::new(1.35, 2.30, 0.36),
                bounds_radius: 1.4,
                tags: EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::MOVABLE
                    | EntityTags::SPATIALLY_LOADED
                    | EntityTags::PHYSICS_CAPABLE
                    | EntityTags::PHYSICS_ACTIVE
                    | EntityTags::DYNAMIC_BODY,
                mesh: m_domino.id,
                material: mat_arch_pbr.id,
                ..Default::default()
            })?;
            engine.register_physics_body(PhysicsBodySpawn {
                entity: did,
                kind: BodyKind::Dynamic,
                position: dpos,
                rotation: Quat::IDENTITY,
                shape: ColliderShape::Box {
                    half_extents: [0.66, 1.15, 0.18],
                },
                mass: 1.8,
                friction: 0.42,
                restitution: 0.22,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });
        }
    }

    // 4 Spring-Catapult Launch Pads + 40 Bouncing Jade/Sapphire/Gold Crystal Blocks & Spheres on the Kinetic Plaza!
    for (idx, &(cx, cz)) in [
        (-4.2f32, -74.0f32),
        (4.2, -74.0),
        (-4.2, -46.0),
        (4.2, -46.0),
    ]
    .iter()
    .enumerate()
    {
        let p = DVec3::new(cx as f64, 0.14, cz as f64);
        let id = engine.world().spawn(EntitySpawnDesc {
            name: format!("Spring Catapult Pad {idx}"),
            world_position: p,
            scale: Vec3::new(3.4, 0.26, 3.4),
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::SPATIALLY_LOADED
                | EntityTags::PHYSICS_CAPABLE
                | EntityTags::PHYSICS_ACTIVE,
            mesh: m_cube.id,
            material: mat_sapphire.id,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: id,
            kind: BodyKind::Static,
            position: p,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box {
                half_extents: [1.7, 0.13, 1.7],
            },
            mass: 0.0,
            friction: 0.25,
            restitution: 0.92,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        engine.register_trigger_zone(id, Vec3::new(0.0, 10.5, 0.0));

        // Stacked 3-tier Jade/Sapphire Crystal Pyramid Towers + Bouncing Orbs right over each spring/catapult zone
        for b in 0..10usize {
            let tier = b / 4;
            let slot = b % 4;
            let bx = cx + ((slot % 2) as f32 - 0.5) * 1.15;
            let bz = cz + ((slot / 2) as f32 - 0.5) * 1.15;
            let by = 1.6 + tier as f32 * 1.25 + (idx as f32 * 0.25);
            let is_orb = b >= 8;
            let bpos = DVec3::new(bx as f64, by as f64, bz as f64);
            let (mh, mat_id) = if is_orb {
                (m_sphere.id, mat_gold_metal.id)
            } else if b % 2 == 0 {
                (m_jade_blk.id, mat_arch_toon.id)
            } else {
                (m_saph_blk.id, mat_arch_pbr.id)
            };
            let bid = engine.world().spawn(EntitySpawnDesc {
                name: format!("Kinetic Crystal Body {idx}-{b}"),
                world_position: bpos,
                scale: Vec3::splat(if is_orb { 0.85 } else { 0.78 }),
                bounds_radius: 0.65,
                tags: EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::MOVABLE
                    | EntityTags::SPATIALLY_LOADED
                    | EntityTags::PHYSICS_CAPABLE
                    | EntityTags::PHYSICS_ACTIVE
                    | EntityTags::DYNAMIC_BODY,
                mesh: mh,
                material: mat_id,
                ..Default::default()
            })?;
            engine.register_physics_body(PhysicsBodySpawn {
                entity: bid,
                kind: BodyKind::Dynamic,
                position: bpos,
                rotation: Quat::from_rotation_y((idx + b) as f32 * 0.4),
                shape: if is_orb {
                    ColliderShape::Sphere { radius: 0.43 }
                } else {
                    ColliderShape::Box {
                        half_extents: [0.39, 0.39, 0.39],
                    }
                },
                mass: 2.0,
                friction: 0.30,
                restitution: 0.72,
                linear_velocity: Vec3::new(
                    ((b as f32) - 4.5) * 0.25,
                    1.5,
                    ((idx as f32) - 1.5) * 0.4,
                ),
                angular_velocity: Vec3::new(1.2, 1.8, -0.9),
            });
        }
    }

    // 20 Extra Bouncing Gems directly atop the East & West spinning Clockwork Gears!
    for g in 0..20usize {
        let east = g % 2 == 0;
        let ang = (g / 2) as f32 * (TAU / 10.0);
        let gx = (if east { 22.2 } else { -22.2 }) + ang.cos() * 7.8;
        let gz = -62.0 + ang.sin() * 7.8;
        let gpos = DVec3::new(gx as f64, 1.8 + (g % 3) as f64 * 0.9, gz as f64);
        let gid = engine.world().spawn(EntitySpawnDesc {
            name: format!("Gear Gem Sphere {g}"),
            world_position: gpos,
            scale: Vec3::splat(0.75),
            bounds_radius: 0.5,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::MOVABLE
                | EntityTags::SPATIALLY_LOADED
                | EntityTags::PHYSICS_CAPABLE
                | EntityTags::PHYSICS_ACTIVE
                | EntityTags::DYNAMIC_BODY,
            mesh: if g % 3 == 0 {
                m_jade_blk.id
            } else {
                m_sphere.id
            },
            material: if g % 3 == 0 {
                mat_arch_toon.id
            } else {
                mat_gold_metal.id
            },
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: gid,
            kind: BodyKind::Dynamic,
            position: gpos,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Sphere { radius: 0.38 },
            mass: 2.2,
            friction: 0.55,
            restitution: 0.55,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::new(0.5, 1.2, 0.3),
        });
    }

    // =========================================================================
    // DISTRICT 3: GRAND PARKOUR HURDLE WALLS & SUSPENDED STEPPING STONES (Z = -10..+84)
    // =========================================================================
    let mut hurdle_warp_targets = Vec::new();
    for lane in 0..4usize {
        let lx = -7.2 + lane as f32 * 4.8;
        for h in 0..4usize {
            let hz = -2.0 + h as f32 * 22.0;
            let pos = Vec3::new(lx, 0.55, hz);
            engine.world().spawn(EntitySpawnDesc {
                name: format!("Parkour Hurdle Wall {lane}-{h}"),
                world_position: pos.as_dvec3(),
                scale: Vec3::new(3.2, 1.10, 0.55),
                bounds_radius: 2.0,
                tags: static_clod,
                mesh: m_hurdle.id,
                material: mat_arch_pbr.id,
                ..Default::default()
            })?;
            spawn_box_collider(
                engine,
                "Hurdle",
                pos,
                Vec3::new(1.6, 0.55, 0.275),
                Quat::IDENTITY,
            )?;
            hurdle_warp_targets.push(WarpTarget::new(
                "VaultApex",
                DVec3::new(lx as f64, 1.35, hz as f64),
                Quat::IDENTITY,
            ));
        }
    }

    // Flanking Suspended Stepping-Stone Gap Islands (X = +-15.8m, Z = 0..+72m) for Gap Leaper NPCs!
    for side in [-1.0f32, 1.0] {
        for s_idx in 0..9usize {
            let sz = 2.0 + s_idx as f32 * 8.5;
            let sp = Vec3::new(side * 15.8, -0.25, sz);
            spawn_box_collider(
                engine,
                "Stepping stone",
                sp,
                Vec3::new(1.9, 0.275, 2.6),
                Quat::IDENTITY,
            )?;
            engine.world().spawn(EntitySpawnDesc {
                name: format!("Stepping Stone Platform {s_idx}"),
                world_position: sp.as_dvec3(),
                scale: Vec3::new(3.8, 0.55, 5.2),
                bounds_radius: 3.5,
                tags: static_clod,
                mesh: m_domino.id,
                material: mat_arch_pbr.id,
                ..Default::default()
            })?;
        }
    }

    // =========================================================================
    // DISTRICT 4: NORTH OBSIDIAN & GOLD DRAGON SANCTUM + 3 SPINNING GYROSCOPES (Z = +135m)
    // =========================================================================
    let north_c = DVec3::new(0.0, 0.0, 135.0);
    engine.world().spawn(EntitySpawnDesc {
        name: "North Dragon Sanctum Island".into(),
        world_position: north_c,
        bounds_radius: 52.0,
        tags: static_clod,
        mesh: m_island_north.id,
        material: mat_arch_pbr.id,
        ..Default::default()
    })?;
    spawn_box_collider(
        engine,
        "North Sanctum Floor",
        Vec3::new(0.0, -0.5, 135.0),
        Vec3::new(42.0, 0.5, 42.0),
        Quat::IDENTITY,
    )?;

    // Central Astral Armillary Spire (`.clod` v2)
    let spire_id = engine.world().spawn(EntitySpawnDesc {
        name: "North Sanctum Astral Spire".into(),
        world_position: DVec3::new(0.0, 0.25, 135.0),
        scale: Vec3::splat(1.30),
        bounds_radius: 20.0,
        tags: static_clod,
        mesh: m_spire.id,
        material: mat_arch_pbr.id,
        ..Default::default()
    })?;
    engine.select(spire_id);

    // 3 Nested Counter-Rotating Celestial Gyroscope Rings towering around the North Spire!
    let gyro_center = DVec3::new(0.0, 14.5, 135.0);
    for (idx, (mh, axis, base_r, omega)) in [
        (
            m_gyro_in,
            Vec3::new(0.25, 1.0, 0.35),
            Quat::from_rotation_x(0.45),
            0.55f32,
        ),
        (
            m_gyro_mid,
            Vec3::new(-0.4, 0.85, 0.3),
            Quat::from_rotation_z(0.55),
            -0.38,
        ),
        (
            m_gyro_out,
            Vec3::new(0.15, 0.4, 0.9),
            Quat::from_rotation_x(-0.55),
            0.26,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let gid = engine.world().spawn(EntitySpawnDesc {
            name: format!("Celestial Gyroscope Ring {idx}"),
            world_position: gyro_center,
            rotation: base_r,
            bounds_radius: 20.0,
            tags: static_clod | EntityTags::MOVABLE,
            mesh: mh.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
        engine.add_motor(RotationMotor {
            entity: gid,
            center: gyro_center,
            axis,
            base_rot: base_r,
            omega,
            angle: idx as f32 * 0.9,
            is_kinematic_physics: false,
        });
    }

    // 4 Imperial Jade & Gilded Bronze Stanford Dragons guarding North Sanctum + 8 Runic Obelisk Beacons!
    for k in 0..4usize {
        let a = TAU * k as f32 / 4.0 + FRAC_PI_4;
        let pos = Vec3::new(a.cos() * 21.0, 0.0, 135.0 + a.sin() * 21.0);
        spawn_dragon(
            engine,
            &format!("Sanctum Dragon {k}"),
            pos,
            -a - FRAC_PI_2,
            k % 2 == 0,
        )?;
    }
    for k in 0..8usize {
        let a = TAU * k as f32 / 8.0;
        let pos = Vec3::new(a.cos() * 31.0, 0.0, 135.0 + a.sin() * 31.0);
        engine.world().spawn(EntitySpawnDesc {
            name: format!("Sanctum Runic Obelisk {k}"),
            world_position: pos.as_dvec3(),
            rotation: Quat::from_rotation_y(-a),
            bounds_radius: 5.5,
            tags: static_clod,
            mesh: m_obelisk.id,
            material: if k % 2 == 0 {
                mat_arch_pbr.id
            } else {
                mat_arch_toon.id
            },
            ..Default::default()
        })?;
        let tip = pos + Vec3::Y * 7.78;
        let warm = k % 2 == 0;
        engine.world().spawn(EntitySpawnDesc {
            name: format!("Sanctum Beacon Orb {k}"),
            world_position: tip.as_dvec3(),
            scale: Vec3::splat(0.62),
            tags: EntityTags::VISIBLE | EntityTags::SPATIALLY_LOADED,
            mesh: m_sphere.id,
            material: if warm {
                mat_emit_amber.id
            } else {
                mat_emit_cyan.id
            },
            ..Default::default()
        })?;
        let lid = engine.world().spawn(EntitySpawnDesc {
            name: format!("Sanctum Point Light {k}"),
            world_position: (tip + Vec3::Y * 0.4).as_dvec3(),
            tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
            light: Some(
                LightComponent::point(
                    if warm {
                        [1.0, 0.66, 0.24]
                    } else {
                        [0.22, 0.84, 1.0]
                    },
                    32.0,
                    28.0,
                    0.28,
                )
                .with_casts_shadows(true),
            ),
            ..Default::default()
        })?;
        beacon_entities.push((lid, warm));
    }

    // Sanctuary Shrines, Medallions, Blossom Ferns & Groves on North Sanctum Island
    for &(sx, sz) in &[(-9.5f32, 126.0f32), (9.5, 144.0)] {
        engine.world().spawn(EntitySpawnDesc {
            name: "North Reliquary Shrine".into(),
            world_position: DVec3::new(sx as f64, 0.0, sz as f64),
            tags: static_clod,
            mesh: m_shrine.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
    }
    for f in 0..48usize {
        let a = TAU * f as f32 / 48.0;
        let r = if f % 2 == 0 { 8.4 } else { 11.2 };
        engine.world().spawn(EntitySpawnDesc {
            name: "Sanctum Blossom Fern".into(),
            world_position: DVec3::new((a.cos() * r) as f64, -0.02, (135.0 + a.sin() * r) as f64),
            rotation: Quat::from_rotation_y(a * 2.1),
            scale: Vec3::splat(0.95 + (f % 3) as f32 * 0.15),
            tags: foliage_tags,
            mesh: m_fern.id,
            material: mat_fern.id,
            ..Default::default()
        })?;
    }
    for k in 0..12usize {
        let a = TAU * k as f32 / 12.0 + 0.15;
        let (tx, tz) = (a.cos() * 35.5, 135.0 + a.sin() * 35.5);
        if tz < 112.0 && tx.abs() < 14.0 {
            continue; // keep bridge entry open
        }
        let (w, bm, l, lm) = if k % 2 == 0 {
            (
                m_banyan_wood,
                mat_banyan_bark,
                m_banyan_leaf,
                mat_banyan_leaf,
            )
        } else {
            (m_pine_wood, mat_pine_bark, m_pine_leaf, mat_pine_leaf)
        };
        let rot = Quat::from_rotation_y(a);
        engine.world().spawn(EntitySpawnDesc {
            name: "Sanctum Grove Trunk".into(),
            world_position: DVec3::new(tx as f64, -0.05, tz as f64),
            rotation: rot,
            scale: Vec3::splat(1.0),
            tags: foliage_tags,
            mesh: w.id,
            material: bm.id,
            ..Default::default()
        })?;
        engine.world().spawn(EntitySpawnDesc {
            name: "Sanctum Grove Canopy".into(),
            world_position: DVec3::new(tx as f64, -0.05, tz as f64),
            rotation: rot,
            scale: Vec3::splat(1.0),
            tags: foliage_tags,
            mesh: l.id,
            material: lm.id,
            ..Default::default()
        })?;
    }
    // 4 Relief Medallions around Central Spire + 4 DiskArea Uplights (LightKind::DiskArea!)
    for k in 0..4usize {
        let a = TAU * k as f32 / 4.0;
        let pos = Vec3::new(a.cos() * 5.2, 2.2, 135.0 + a.sin() * 5.2);
        engine.world().spawn(EntitySpawnDesc {
            name: format!("Spire Medallion {k}"),
            world_position: pos.as_dvec3(),
            rotation: Quat::from_rotation_y(FRAC_PI_2 - a),
            scale: Vec3::splat(0.85),
            tags: static_clod,
            mesh: m_medallion.id,
            material: mat_arch_pbr.id,
            ..Default::default()
        })?;
        let lid = engine.world().spawn(EntitySpawnDesc {
            name: format!("Sanctum DiskArea Uplight {k}"),
            world_position: DVec3::new((a.cos() * 6.5) as f64, 4.2, (135.0 + a.sin() * 6.5) as f64),
            rotation: LightComponent::aiming_rotation(Vec3::Y),
            tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
            light: Some(LightComponent {
                kind: LightKind::DiskArea {
                    radius: 2.2,
                    range: 30.0,
                    two_sided: true,
                },
                color: [1.0, 0.78, 0.38],
                intensity: 38.0,
                casts_shadows: false,
            }),
            ..Default::default()
        })?;
        uplight_entities.push(lid);
    }

    // =========================================================================
    // DISTRICT 5: 1.4 KM STREAMED FLOATING SKY-ARCHIPELAGO (128m×128m ChunkBlueprints!)
    // Enlarged 128m chunks stay full `.clod` v2 detail out to 520m (ActiveSim physics/UAF out to 320m),
    // and only downgrade to fully lit & far-shadowed low-poly HLOD proxies beyond 520m!
    // =========================================================================
    let chunk_sz = engine.world().config.chunk_size_m;
    let mut rng = Lcg::new(0x5b71_d6e9);
    for gz in -5i32..=5 {
        for gx in -5i32..=4 {
            let coord = IVec3::new(gx, 0, gz);
            let origin = engine.world().chunk_origin(coord);
            let mut bp = ChunkBlueprint {
                coord,
                ..Default::default()
            };

            // Inner/mid 128m chunks carry 2 well-spaced islands in diagonal quadrants;
            // outer horizon 128m chunks carry 1 grand silhouetted island (with full lighting + far shadows!).
            let is_outer_ring = gx <= -4 || gx >= 3 || gz <= -4 || gz >= 4;
            let island_slots: &[(f32, f32)] = if is_outer_ring {
                &[(0.50, 0.50)]
            } else {
                &[(0.28, 0.28), (0.74, 0.72)]
            };

            for (slot_idx, &(qx, qz)) in island_slots.iter().enumerate() {
                let jitter = if is_outer_ring { 0.24 } else { 0.14 };
                let ix = origin.x as f32 + (qx + (rng.next_f32() - 0.5) * jitter) * chunk_sz;
                let iz = origin.z as f32 + (qz + (rng.next_f32() - 0.5) * jitter) * chunk_sz;

                // World-space clearance around the central Skybridge spine (South Gate .. North Dragon Sanctum)
                if ix.abs() < 56.0 && (-206.0..=206.0).contains(&iz) {
                    continue;
                }

                let iy = -10.0 + rng.next_f32() * 24.0;
                let isc = if is_outer_ring {
                    1.00 + rng.next_f32() * 0.45
                } else {
                    0.78 + rng.next_f32() * 0.48
                };
                let irot = Quat::from_rotation_y(TAU * rng.next_f32());

                let is_spire = (gx + gz + slot_idx as i32).abs() % 2 == 0;
                let is_amber = (gx + gz + slot_idx as i32) % 2 == 0;
                let island_desc = EntitySpawnDesc {
                    name: format!("Streamed Floating Island ({gx},{gz})-{slot_idx}"),
                    world_position: DVec3::new(ix as f64, iy as f64, iz as f64),
                    rotation: irot,
                    scale: Vec3::splat(isc),
                    bounds_radius: 28.0 * isc,
                    tags: static_clod,
                    mesh: m_island_far.id,
                    material: mat_arch_pbr.id,
                    ..Default::default()
                };
                let island_proxy_desc = EntitySpawnDesc {
                    mesh: m_island_proxy.id,
                    ..island_desc.clone()
                };
                let spire_desc = EntitySpawnDesc {
                    name: format!("Streamed Island Monument ({gx},{gz})-{slot_idx}"),
                    world_position: DVec3::new(ix as f64, iy as f64, iz as f64),
                    rotation: irot,
                    scale: Vec3::splat(0.78 * isc),
                    bounds_radius: 14.0 * isc,
                    tags: static_clod,
                    mesh: if is_spire { m_spire.id } else { m_obelisk.id },
                    material: mat_arch_pbr.id,
                    ..Default::default()
                };
                let spire_proxy_desc = EntitySpawnDesc {
                    mesh: if is_spire {
                        m_spire_proxy.id
                    } else {
                        m_obelisk_proxy.id
                    },
                    ..spire_desc.clone()
                };
                let beacon_pos = DVec3::new(ix as f64, (iy + 10.5 * isc) as f64, iz as f64);
                let beacon_desc = EntitySpawnDesc {
                    name: format!("Streamed Island Beacon ({gx},{gz})-{slot_idx}"),
                    world_position: beacon_pos,
                    scale: Vec3::splat(0.80),
                    tags: EntityTags::VISIBLE | EntityTags::SPATIALLY_LOADED,
                    mesh: m_sphere.id,
                    material: if is_amber {
                        mat_emit_amber.id
                    } else {
                        mat_emit_cyan.id
                    },
                    ..Default::default()
                };
                // Real local point light on primary island beacon in BOTH ProxyOnly & FullDetail chunks so
                // low-poly HLOD proxy islands, monuments & trees receive vivid beacon illumination at dusk/night!
                let beacon_light_desc = if slot_idx == 0 {
                    Some(EntitySpawnDesc {
                        name: format!("Streamed Island Beacon Light ({gx},{gz})"),
                        world_position: beacon_pos,
                        tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
                        light: Some(LightComponent::point(
                            if is_amber {
                                [1.0, 0.72, 0.30]
                            } else {
                                [0.28, 0.86, 1.0]
                            },
                            46.0,
                            46.0 * isc.max(1.0),
                            0.85,
                        )),
                        ..Default::default()
                    })
                } else {
                    None
                };

                // Far ProxyOnly ring loads faceted, lit & far-shadow-casting HLOD silhouettes + beacon light!
                bp.proxy_entities.push(island_proxy_desc);
                bp.proxy_entities.push(spire_proxy_desc);
                bp.proxy_entities.push(beacon_desc.clone());
                if let Some(ref bl) = beacon_light_desc {
                    bp.proxy_entities.push(bl.clone());
                }

                // Near LoadedDormant / ActiveSim ring swaps seamlessly to full high-precision `.clod` v2 assets!
                bp.detail_entities.push(island_desc);
                bp.detail_entities.push(spire_desc);
                for t in 0..3usize {
                    let ta = TAU * t as f32 / 3.0 + rng.next_f32();
                    let tr = 10.0 * isc;
                    let (tx, tz) = (ix + ta.cos() * tr, iz + ta.sin() * tr);
                    let is_b = t % 2 == 0;
                    let (wm, bm, lm, fm, vox_m, vox_mat) = if is_b {
                        (
                            m_banyan_wood,
                            mat_banyan_bark,
                            m_banyan_leaf,
                            mat_banyan_leaf,
                            m_banyan_unified,
                            mat_voxel_banyan,
                        )
                    } else {
                        (
                            m_pine_wood,
                            mat_pine_bark,
                            m_pine_leaf,
                            mat_pine_leaf,
                            m_pine_unified,
                            mat_voxel_pine,
                        )
                    };
                    let trot = Quat::from_rotation_y(ta);
                    // Distant 3D Micro-Voxel Tree in `ProxyOnly` (26-neighbor volumetric AO, skeletal wind bones, far shadows & beacon light!)
                    bp.proxy_entities.push(EntitySpawnDesc {
                        name: format!("Voxel Proxy Tree ({gx},{gz})-{slot_idx}-{t}"),
                        world_position: DVec3::new(tx as f64, (iy - 0.05) as f64, tz as f64),
                        rotation: trot,
                        scale: Vec3::splat(0.85 * isc),
                        bounds_radius: 9.0 * isc,
                        tags: foliage_tags | EntityTags::HLOD_PROXY,
                        mesh: vox_m.id,
                        material: vox_mat.id,
                        ..Default::default()
                    });
                    // Full wind-animated `.clod` v2 detail tree in `LoadedDormant` / `ActiveSim`
                    bp.detail_entities.push(EntitySpawnDesc {
                        name: format!("Streamed Island Wood ({gx},{gz})-{slot_idx}-{t}"),
                        world_position: DVec3::new(tx as f64, (iy - 0.05) as f64, tz as f64),
                        rotation: trot,
                        scale: Vec3::splat(0.85 * isc),
                        bounds_radius: 8.0 * isc,
                        tags: foliage_tags,
                        mesh: wm.id,
                        material: bm.id,
                        ..Default::default()
                    });
                    bp.detail_entities.push(EntitySpawnDesc {
                        name: format!("Streamed Island Leaf ({gx},{gz})-{slot_idx}-{t}"),
                        world_position: DVec3::new(tx as f64, (iy - 0.05) as f64, tz as f64),
                        rotation: trot,
                        scale: Vec3::splat(0.85 * isc),
                        bounds_radius: 9.0 * isc,
                        tags: foliage_tags,
                        mesh: lm.id,
                        material: fm.id,
                        ..Default::default()
                    });
                }
                bp.detail_entities.push(beacon_desc);
                if let Some(bl) = beacon_light_desc {
                    bp.detail_entities.push(bl);
                }
            }

            if !bp.detail_entities.is_empty() {
                engine.world().register_chunk_blueprint(bp);
            }
        }
    }

    // =========================================================================
    // 240+ MULTI-ACTION RIGGED SILVER-WOLF NPCs (6 DISTINCT UAF + MOVER COHORTS!)
    // =========================================================================
    if npc_count > 0 {
        let bank = Arc::new(MotionBank::load_from_dir(&assets_root.join("motion"))?);
        let sw_gltf = load_gltf_scene(
            &reg,
            "sky::silver_wolf",
            &assets_root.join("characters/silver-wolf/scene.gltf"),
            ShadingModel::Toon,
        )?;
        let shared_skel = sw_gltf.skeletons.first().copied();
        let skel_id = shared_skel.map(|h| h.id).unwrap_or(AssetId::INVALID);
        let primary = &sw_gltf.instances[0];
        let (_, mesh_root_rot, _) = primary.transform.to_scale_rotation_translation();
        install_locomotion(engine, Arc::clone(&bank), shared_skel);

        for i in 0..npc_count {
            // Divide cleanly across 7 well-spaced cohorts across all 4 Skybridge districts
            // (Cohort 6 = 1/5th of all NPCs -> Mover-controlled arena characters!):
            let cohort = match i % 10 {
                0 | 1 => 6u8, // 20% = Kinetic Arena runners (real gravity + spring pads + sphere/domino collisions!)
                2 => 0,       // Parkour Hurdlers on 4 clean central lanes
                3 => 1,       // Gap Leapers on flanking stepping stones
                4 | 5 => 2, // Outer Viaduct Sidewalk Walkers & Joggers (zero overlap with hurdles!)
                6 => 3,     // North Sanctum Tactical Strafe & Retreat Squad
                7 | 8 => 4, // Clockwork Gear Orbiters cleanly spaced around all 3 spinning gears
                _ => 5,     // South Celestial Gate & North Sanctum Ceremonial Strollers
            };
            let slot = i / 10;
            let (role_kind, origin, dir, reach, upper_overlay, tint, arena_start) = match cohort {
                // Cohort 6: Mover runners right in the Kinetic Proving Grounds!
                // Placed across the 4 Sapphire Spring Catapult Pads, Domino Bowling Lanes & Crystal Plaza!
                6 => {
                    let sub = i % 2;
                    let idx = slot * 2 + sub;
                    let zone = idx % 6;
                    let (kx, kz, kreach) = match zone {
                        0 => (-4.2f32, -74.0f32, 4.8f32), // West-South Spring Pad & Bowling Lane
                        1 => (4.2, -74.0, 4.8),           // East-South Spring Pad & Bowling Lane
                        2 => (-4.2, -46.0, 5.2),          // West-North Spring Pad & Crystal Plaza
                        3 => (4.2, -46.0, 5.2),           // East-North Spring Pad & Crystal Plaza
                        4 => (-8.5, -60.0, 4.0),          // West Domino Cascade Zone
                        _ => (8.5, -60.0, 4.0),           // East Domino Cascade Zone
                    };
                    let ring_a = (idx as f32) * 1.37;
                    let px = kx + ring_a.cos() * 2.2;
                    let pz = kz + ring_a.sin() * 2.2;
                    (
                        6u8,
                        DVec3::new(px as f64, 0.05, pz as f64),
                        Vec3::Z,
                        kreach,
                        false,
                        [1.06, 0.96, 0.92, 1.0],
                        true,
                    )
                }
                // Cohort 0: Parkour Hurdlers cleanly spaced along 4 central Viaduct lanes (no spawn overlap!)
                0 => {
                    let lane = slot % 4;
                    let row = slot / 4;
                    let lx = -7.2 + lane as f32 * 4.8;
                    let lz = 4.0 + (row as f32) * 12.5;
                    let lz = ((lz + 6.0) % 74.0) - 4.0;
                    (
                        0u8,
                        DVec3::new(lx as f64, 0.02, lz as f64),
                        Vec3::Z,
                        34.0,
                        false,
                        [1.0, 1.0, 1.0, 1.0],
                        false,
                    )
                }
                // Cohort 1: Gap Leapers cleanly spaced along Twin Flanking Stepping-Stone Runways
                1 => {
                    let side = if slot % 2 == 0 { 1.0f32 } else { -1.0 };
                    let row = slot / 2;
                    let sz = 2.0 + (row % 9) as f32 * 8.5 + ((row / 9) % 3) as f32 * 0.85;
                    (
                        1u8,
                        DVec3::new((side * 15.8) as f64, 0.025, sz as f64),
                        Vec3::Z,
                        32.0,
                        false,
                        [0.92, 0.98, 1.05, 1.0],
                        false,
                    )
                }
                // Cohort 2: Outer Viaduct Sidewalk Walkers & Runners (x = +-9.2m, completely clear of central lanes!)
                2 => {
                    let side = if i % 2 == 0 { 1.0f32 } else { -1.0 };
                    let idx = slot * 2 + (i % 2);
                    let lx = side * (9.0 + ((idx % 2) as f32) * 0.7);
                    let lz = -16.0 + ((idx as f32) * 5.8) % 108.0;
                    (
                        2u8,
                        DVec3::new(lx as f64, 0.02, lz as f64),
                        Vec3::Z,
                        52.0,
                        false,
                        [1.02, 0.98, 0.94, 1.0],
                        false,
                    )
                }
                // Cohort 3: North Sanctum Tactical Strafe & Retreat Formation (2 crisp orderly ranks!)
                3 => {
                    let col = slot % 6;
                    let row = slot / 6;
                    let sx = -7.5 + col as f32 * 3.0;
                    let sz = 108.0 + row as f32 * 4.5;
                    (
                        3u8,
                        DVec3::new(sx as f64, 0.02, sz as f64),
                        Vec3::Z,
                        4.5,
                        true,
                        [0.90, 1.02, 0.96, 1.0],
                        false,
                    )
                }
                // Cohort 4: Clockwork Gear Orbiters evenly distributed around all 3 spinning gears at exact deck height!
                4 => {
                    let idx = slot * 2 + (i % 2);
                    let gear_idx = idx % 3;
                    let gx = match gear_idx {
                        0 => 0.0f64,
                        1 => -22.2,
                        _ => 22.2,
                    };
                    let orbit_r = if gear_idx == 0 { 9.2 } else { 7.6 };
                    (
                        4u8,
                        DVec3::new(gx, 0.44, -62.0),
                        Vec3::Z,
                        orbit_r,
                        false,
                        [1.05, 0.98, 0.88, 1.0],
                        false,
                    )
                }
                // Cohort 5: South Gate & North Sanctum Ceremonial Plaza Strollers (clean perimeter rings!)
                _ => {
                    let at_north = slot % 2 == 0;
                    let ring_idx = slot / 2;
                    let a = TAU * (ring_idx as f32) / 14.0;
                    let (cz, rad) = if at_north {
                        (135.0f32, 22.0f32)
                    } else {
                        (-150.0, 18.5)
                    };
                    let pos = DVec3::new((a.cos() * rad) as f64, 0.02, (cz + a.sin() * rad) as f64);
                    let tangent = Vec3::new(-a.sin(), 0.0, a.cos());
                    (5u8, pos, tangent, 7.5, true, [0.96, 0.94, 1.04, 1.0], false)
                }
            };

            let phase = if role_kind == 4 {
                TAU * ((i / 3) as f32) / 12.0
            } else {
                i as f32 * 0.73
            };
            let start_pos = if role_kind == 4 {
                origin
                    + DVec3::new(
                        (phase.cos() * reach) as f64,
                        0.0,
                        (phase.sin() * reach) as f64,
                    )
            } else if arena_start {
                origin + DVec3::new(0.0, 0.25, 0.0)
            } else {
                origin
            };
            let start_rot = Quat::from_rotation_y(dir.x.atan2(dir.z));
            let visual_rot = start_rot * mesh_root_rot;

            let root_tags = EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::MOVABLE
                | EntityTags::SPATIALLY_LOADED
                | EntityTags::HAS_SKELETON
                | EntityTags::UAF_ACTIVE
                | EntityTags::MOVER_ENABLED
                | EntityTags::MOTION_MATCHING
                | EntityTags::MOTION_WARPING
                | EntityTags::PHYSICS_CAPABLE
                | EntityTags::PHYSICS_ACTIVE;
            let root_id = engine.world().spawn(EntitySpawnDesc {
                name: format!("Skybridge NPC {i} (Role {role_kind})"),
                world_position: start_pos,
                rotation: visual_rot,
                scale: Vec3::ONE,
                bounds_radius: 1.1,
                tags: root_tags,
                mesh: primary.mesh.id,
                material: primary.material.id,
                skeleton: skel_id,
                tint,
                ..Default::default()
            })?;

            // Attach all 5 remaining character submeshes (hair/dress/glasses/boots) for full visual fidelity!
            for sub in sw_gltf.instances.iter().skip(1) {
                let sub_id = engine.world().spawn(EntitySpawnDesc {
                    name: format!("Skybridge NPC Sub {i}"),
                    world_position: start_pos,
                    rotation: visual_rot,
                    scale: Vec3::ONE,
                    bounds_radius: 1.1,
                    tags: EntityTags::VISIBLE
                        | EntityTags::CAST_SHADOW
                        | EntityTags::MOVABLE
                        | EntityTags::SPATIALLY_LOADED
                        | EntityTags::HAS_SKELETON
                        | EntityTags::UAF_ACTIVE,
                    mesh: sub.mesh.id,
                    material: sub.material.id,
                    skeleton: skel_id,
                    tint,
                    ..Default::default()
                })?;
                engine.world().scene_graph.attach(sub_id, root_id);
            }

            let mut uaf = UafInstance::new(root_id, bank.bone_names.len(), phase, upper_overlay);
            uaf.current_sample = (i * 47) % bank.poses.len().max(1);
            let warp_targets = if role_kind == 0 {
                hurdle_warp_targets.clone()
            } else {
                Vec::new()
            };

            engine.add_agent(NpcAgent {
                entity: root_id,
                mover: MoverComponent::new(root_id, start_pos, start_rot),
                uaf,
                mesh_root_rot,
                behavior: if role_kind == 1 {
                    Box::new(StoneRunner {
                        home: origin,
                        sign: if origin.z > 35. { -1. } else { 1. },
                    })
                } else {
                    Box::new(StudioBehavior::new(role_kind, origin, dir, reach, phase))
                },
                warp_targets,
            });
        }
    }

    // =========================================================================
    // PERSISTENT CELESTIAL & HEMISPHERE LIGHT ENTITIES (All 7 LightKind types active!)
    // =========================================================================
    let sun_entity = engine.world().spawn(EntitySpawnDesc {
        name: "Skybridge golden sun".into(),
        world_position: DVec3::ZERO,
        rotation: LightComponent::aiming_rotation(-Vec3::new(-0.52, 0.76, 0.39).normalize()),
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(
            LightComponent::directional([1.0, 0.90, 0.72], 2.20, 0.30, 0.0)
                .with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    let sky_fill_entity = engine.world().spawn(EntitySpawnDesc {
        name: "Skybridge zenith sky fill".into(),
        world_position: DVec3::ZERO,
        rotation: LightComponent::aiming_rotation(Vec3::new(0.35, -0.86, -0.28).normalize()),
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(LightComponent::directional(
            [0.52, 0.72, 1.0],
            0.45,
            1.0,
            0.80,
        )),
        ..Default::default()
    })?;
    // Hemisphere cloud-bounce fill light (LightKind::Hemisphere!)
    engine.world().spawn(EntitySpawnDesc {
        name: "Skybridge Cloud Bounce Hemisphere".into(),
        world_position: DVec3::ZERO,
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(LightComponent {
            kind: LightKind::Hemisphere {
                ground_color: [0.16, 0.22, 0.34],
            },
            color: [0.45, 0.62, 0.92],
            intensity: 0.40,
            casts_shadows: false,
        }),
        ..Default::default()
    })?;

    Ok(SceneLightRig {
        audit_shots: scene_shared::DEFAULT_AUDIT_SHOTS,
        sun_entity,
        sky_fill_entity,
        uplight_entities,
        beacon_entities,
        hour: 15.2, // Warm Golden Afternoon opening -> Sunset on Viaduct -> Starry Astral Night at North Dragon Sanctum!
        cycle_seconds: 112.0,
        video_cycle_multiplier: 3.6,
        min_video_cycle_seconds: 30.0,
    })
}

/// Register this scene without creating a world or initializing Vulkan.
pub fn register(registry: &mut SceneRegistry<SceneLightRig>) -> Result<()> {
    registry.register("skybridge", build, |eye| eye)
}

/// Jump only when a gap and the far landing have both been observed.
struct StoneRunner {
    home: DVec3,
    sign: f32,
}
impl engine_runtime::runtime::AgentBehavior for StoneRunner {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(
        &mut self,
        agent: engine_runtime::runtime::AgentUpdate<'_>,
    ) -> engine_runtime::runtime::AgentMotion {
        let state = &agent.mover.state;
        let mut jump = false;
        if state.grounded
            && let Some(q) = agent.query
        {
            let supported = |d: f32| {
                q.support(
                    state.position + DVec3::Z * f64::from(self.sign * d),
                    0.15,
                    0.28,
                    agent.mover.entity,
                )
                .is_some()
            };
            if !supported(0.45) {
                if supported(4.35) && state.velocity.z * self.sign > 5.8 {
                    jump = true;
                } else {
                    self.sign = -self.sign;
                }
            }
        }
        let dir = Vec3::Z * self.sign;
        engine_runtime::runtime::AgentMotion {
            input: engine_mover::MoverInputCmd {
                move_intent: dir,
                look_dir: dir,
                jump_pressed: jump,
                sprint_down: true,
                ..Default::default()
            },
            teleport: (state.position.y < self.home.y - 4.).then_some(self.home),
            speeds: Some((1.35, 6.45)),
            ..Default::default()
        }
    }
}
