//! Full Flagship "Astral Botanical Citadel" Scene Builder built natively on the new engine:
//! - All 10 pre-cooked `.clod` v2 monuments & botanical groves + 64 KiB `.pages` GPU streaming
//! - 8 Stanford Dragon Guardians (Imperial Jade Toon / Gilded Bronze PBR)
//! - Carved Stone Plaza, Sunken Moats, 16 Outer Sanctuary Hills, 2 Animated Cascade Waterfalls
//! - Botanical Groves (72 Banyans, 84 Pines, 480 Ferns) + 640m×640m Streamed Estate ChunkBlueprints
//! - 22 Physical Light Entities driven by 24h Continuous Celestial Day-Night Cycle
//! - Full Rapier3D Physics Arena (4 Spinning Bronze Carousels, Spring Chutes, 40 Dynamic Bodies)
//! - 160 Silver-Wolf Animated NPCs driven by Mover 2.0 + UAF (Kimodo Motion Matching + SkewWarp).

use crate::day_night::{CelestialFrame, sample_celestial};
use anyhow::Result;
use engine_assets::{
    ColliderShape, MaterialAsset, MaterialFlags, MeshAsset, ShadingModel, TextureAsset,
    gltf_loader::{load_gltf_scene, load_image_texture},
    load_clod_v2, merge_foliage_wood_canopy, primitives, skin_foliage_mesh,
    skin_foliage_mesh_in_bounds,
};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_runtime::{EngineRuntime, NpcAgent, runtime::TurntableRecord};
use engine_uaf::{MotionBank, UafInstance, WarpTarget};
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent};
use glam::{DVec3, IVec3, Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
use std::path::Path;
use std::sync::Arc;

/// Deterministic PRNG matching `render_lab` foliage scattering.
struct Lcg(u64);
impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as u32) as f32 / ((1u32 << 24) as f32)
    }
    fn signed(&mut self) -> f32 {
        self.next_f32() * 2.0 - 1.0
    }
}

pub fn estate_ground_height(x: f32, z: f32) -> f32 {
    let r = (x * x + z * z).sqrt();
    if r <= 56.0 {
        return 0.0;
    }
    let t = ((r - 56.0) / 38.0).clamp(0.0, 1.0);
    let blend = t * t * (3.0 - 2.0 * t);
    let hills = 2.8
        + 2.4 * (x * 0.028 + z * 0.021).sin()
        + 1.6 * (z * 0.043 - x * 0.019).cos()
        + 0.85 * (x * 0.075).sin() * (z * 0.068).cos();
    blend * hills.max(0.0)
}

pub struct CitadelLightRig {
    pub sun_entity: EntityId,
    pub sky_fill_entity: EntityId,
    pub uplight_entities: Vec<EntityId>,
    pub beacon_entities: Vec<(EntityId, bool /* warm */)>,
    pub hour: f32,
    pub cycle_seconds: f32,
}

impl CitadelLightRig {
    pub fn update_day_night(
        &mut self,
        engine: &mut EngineRuntime,
        dt: f32,
    ) -> CelestialFrame {
        if let Some(ov) = engine.hour_override {
            self.hour = ov;
        } else if engine.day_cycle_enabled {
            self.hour = (self.hour + 24.0 * dt / self.cycle_seconds).rem_euclid(24.0);
        }
        let cel = sample_celestial(self.hour);

        // Update Sun/Moon key directional light entity
        let sun_rot = LightComponent::aiming_rotation(-cel.key_toward_sky);
        engine
            .world
            .set_world_transform(self.sun_entity, DVec3::ZERO, sun_rot, None);
        if let Some(l) = engine.world.lights.get_mut(&self.sun_entity) {
            l.color = cel.key_color;
            l.intensity = 2.15 * cel.key_intensity_scale;
        }

        // Update Zenith Sky Fill light entity
        if let Some(l) = engine.world.lights.get_mut(&self.sky_fill_entity) {
            l.color = cel.sky_fill_color;
            l.intensity = 0.44 * cel.sky_fill_intensity_scale;
        }

        // Modulate 4 Central Spire Uplights & 16 Runic Obelisk Beacon Point Light entities
        for &u in &self.uplight_entities {
            if let Some(l) = engine.world.lights.get_mut(&u) {
                l.intensity = 34.0 * cel.beacon_intensity_scale;
            }
        }
        for &(b, warm) in &self.beacon_entities {
            if let Some(l) = engine.world.lights.get_mut(&b) {
                let base = if warm { 26.0 } else { 24.0 };
                l.intensity = base * cel.beacon_intensity_scale;
            }
        }
        cel
    }
}

/// Citadel architectural 8-material UV LUT palette
/// (Gold, Bronze, Marble, Basalt, Jade, Limestone, Porphyry, Sapphire),
/// authored as scene content on top of the generic `primitives::build_uv_lut_texture` engine API.
pub fn build_citadel_surface_lut(name: &str) -> TextureAsset {
    const CITADEL_SWATCHES: [([f32; 3], f32, f32); 8] = [
        ([0.92, 0.72, 0.28], 0.16, 0.95), // 0: Gold
        ([0.38, 0.27, 0.17], 0.36, 0.86), // 1: Bronze
        ([0.83, 0.80, 0.74], 0.32, 0.00), // 2: Marble
        ([0.10, 0.11, 0.13], 0.44, 0.10), // 3: Basalt
        ([0.13, 0.50, 0.37], 0.24, 0.06), // 4: Jade
        ([0.55, 0.52, 0.45], 0.76, 0.00), // 5: Limestone
        ([0.48, 0.19, 0.17], 0.54, 0.00), // 6: Porphyry
        ([0.12, 0.27, 0.64], 0.20, 0.35), // 7: Sapphire
    ];
    primitives::build_uv_lut_texture(name, &CITADEL_SWATCHES)
}

pub fn build_citadel_scene(
    engine: &mut EngineRuntime,
    assets_root: &Path,
    npc_count: usize,
) -> Result<CitadelLightRig> {
    let reg = Arc::clone(&engine.assets);

    // 1. Materials & Citadel Architectural UV LUT (Gold/Bronze/Marble/Basalt/Jade/Limestone/Porphyry/Sapphire)
    let palette_tex = reg.insert_named(
        "citadel::surface_palette",
        build_citadel_surface_lut("citadel_surface_palette"),
    );
    let rock_tex = load_image_texture(
        &reg,
        "citadel::rock_tex",
        &assets_root.join("environments/rock_face_03_diff_1k.jpg"),
        true,
    )
    .ok();
    let soil_tex = load_image_texture(
        &reg,
        "citadel::soil_tex",
        &assets_root.join("environments/rocky_terrain_diff_1k.jpg"),
        true,
    )
    .ok();

    let mat_monument_pbr = reg.insert_named(
        "mat::monument_pbr",
        MaterialAsset {
            name: "Monument PBR".into(),
            shading: ShadingModel::Pbr,
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            flags: MaterialFlags::UV_LUT,
            uv_lut_tex: Some(palette_tex),
            ..Default::default()
        },
    );
    let mat_monument_toon = reg.insert_named(
        "mat::monument_toon",
        MaterialAsset {
            name: "Monument Toon".into(),
            shading: ShadingModel::Toon,
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            flags: MaterialFlags::UV_LUT,
            uv_lut_tex: Some(palette_tex),
            ..Default::default()
        },
    );
    let mat_dragon_bronze = reg.insert_named(
        "mat::dragon_bronze",
        MaterialAsset {
            name: "Dragon Gilded Bronze".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.88, 0.66, 0.28, 1.0],
            metallic: 0.90,
            roughness: 0.24,
            ..Default::default()
        },
    );
    let mat_dragon_jade = reg.insert_named(
        "mat::dragon_jade",
        MaterialAsset {
            name: "Dragon Imperial Jade".into(),
            shading: ShadingModel::Toon,
            base_color: [0.14, 0.68, 0.48, 1.0],
            metallic: 0.08,
            roughness: 0.26,
            ..Default::default()
        },
    );
    let mat_banyan_bark = reg.insert_named(
        "mat::banyan_bark",
        MaterialAsset {
            name: "Banyan Bark".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.36, 0.28, 0.21, 1.0],
            metallic: 0.0,
            roughness: 0.85,
            ..Default::default()
        },
    );
    let mat_banyan_foliage = reg.insert_named(
        "mat::banyan_foliage",
        MaterialAsset {
            name: "Banyan Foliage".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.16, 0.36, 0.11, 1.0],
            metallic: 0.0,
            roughness: 0.68,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_pine_bark = reg.insert_named(
        "mat::pine_bark",
        MaterialAsset {
            name: "Pine Bark".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.30, 0.20, 0.14, 1.0],
            metallic: 0.0,
            roughness: 0.88,
            ..Default::default()
        },
    );
    let mat_pine_foliage = reg.insert_named(
        "mat::pine_foliage",
        MaterialAsset {
            name: "Pine Needles".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.10, 0.27, 0.09, 1.0],
            metallic: 0.0,
            roughness: 0.72,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_fern_foliage = reg.insert_named(
        "mat::fern_foliage",
        MaterialAsset {
            name: "Blossom Fern".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.22, 0.42, 0.15, 1.0],
            metallic: 0.0,
            roughness: 0.62,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_plaza = reg.insert_named(
        "mat::plaza_stone",
        MaterialAsset {
            name: "Citadel Plaza Stone".into(),
            shading: ShadingModel::Terrain,
            base_color: [0.78, 0.75, 0.70, 1.0],
            metallic: 0.04,
            roughness: 0.68,
            albedo_tex: rock_tex,
            ..Default::default()
        },
    );
    let mat_soil = reg.insert_named(
        "mat::terrain_soil",
        MaterialAsset {
            name: "Sanctuary Woodland Soil".into(),
            shading: ShadingModel::Terrain,
            base_color: [0.62, 0.66, 0.44, 1.0],
            metallic: 0.0,
            roughness: 0.92,
            albedo_tex: soil_tex,
            ..Default::default()
        },
    );
    let mat_water = reg.insert_named(
        "mat::cascade_water",
        MaterialAsset {
            name: "Aerated Cascade Water".into(),
            shading: ShadingModel::Water,
            base_color: [0.03, 0.28, 0.34, 1.0],
            metallic: 0.05,
            roughness: 0.08,
            water_foam_color: [0.88, 0.95, 0.98],
            water_foam_strength: 0.75,
            water_wave_params: [1.0, 0.0, 11.0, 0.045],
            ..Default::default()
        },
    );
    let mat_emit_amber = reg.insert_named(
        "mat::emitter_amber",
        MaterialAsset {
            name: "Beacon Amber Crystal".into(),
            shading: ShadingModel::Emitter,
            base_color: [1.0, 0.68, 0.24, 1.0],
            emissive: [9.0, 4.8, 1.3],
            ..Default::default()
        },
    );
    let mat_emit_cyan = reg.insert_named(
        "mat::emitter_cyan",
        MaterialAsset {
            name: "Beacon Cyan Crystal".into(),
            shading: ShadingModel::Emitter,
            base_color: [0.24, 0.86, 1.0, 1.0],
            emissive: [1.3, 6.4, 9.0],
            ..Default::default()
        },
    );

    // 2. Load ALL 10 pre-cooked Citadel `.clod` v2 assets + register `.pages` with GPU Virtual Page Streamer!
    let mut load_clod_raw = |file: &str, unit_id: u32| -> Result<MeshAsset> {
        let path = assets_root.join("citadel").join(file);
        let arc = load_clod_v2(&path)?;
        if let Some(ref pages) = arc.mesh.pages_path {
            engine
                .render_thread
                .register_virtual_package(unit_id, pages.clone());
            engine.registered_virtual_units.push(unit_id);
        }
        Ok(arc.mesh)
    };
    let mut load_clod = |name: &str, file: &str, unit_id: u32| -> Result<AssetHandle<MeshAsset>> {
        let mesh = load_clod_raw(file, unit_id)?;
        Ok(reg.insert_named(name, mesh))
    };

    let m_spire = load_clod("clod::spire", "astral_spire.clod", 1)?;
    let m_arch = load_clod("clod::arch", "corinthian_arch.clod", 2)?;
    let m_obelisk = load_clod("clod::obelisk", "runic_obelisk.clod", 3)?;
    let m_shrine = load_clod("clod::shrine", "sanctuary_shrine.clod", 4)?;
    let m_medallion = load_clod("clod::medallion", "relief_medallion.clod", 5)?;

    let mut banyan_wood_m = load_clod_raw("sacred_banyan_wood.clod", 6)?;
    let mut banyan_canopy_m = load_clod_raw("sacred_banyan_canopy.clod", 7)?;
    let (b_miny, b_maxy, b_maxr) = [&banyan_wood_m, &banyan_canopy_m]
        .iter()
        .flat_map(|m| m.positions.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY, 0.05f32), |acc, p| {
            (acc.0.min(p[1]), acc.1.max(p[1]), acc.2.max(p[0].hypot(p[2])))
        });
    skin_foliage_mesh_in_bounds(&mut banyan_wood_m, b_miny, b_maxy, b_maxr);
    skin_foliage_mesh_in_bounds(&mut banyan_canopy_m, b_miny, b_maxy, b_maxr);
    let m_banyan_unified = reg.insert_named(
        "clod::banyan_unified",
        merge_foliage_wood_canopy("citadel_banyan_unified", &[&banyan_wood_m], &[&banyan_canopy_m], 0.0),
    );
    let m_banyan_wood = reg.insert_named("clod::banyan_wood", banyan_wood_m);
    let m_banyan_canopy = reg.insert_named("clod::banyan_canopy", banyan_canopy_m);

    let mut pine_wood_m = load_clod_raw("imperial_pine_wood.clod", 8)?;
    let mut pine_canopy_m = load_clod_raw("imperial_pine_canopy.clod", 9)?;
    let (p_miny, p_maxy, p_maxr) = [&pine_wood_m, &pine_canopy_m]
        .iter()
        .flat_map(|m| m.positions.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY, 0.05f32), |acc, p| {
            (acc.0.min(p[1]), acc.1.max(p[1]), acc.2.max(p[0].hypot(p[2])))
        });
    skin_foliage_mesh_in_bounds(&mut pine_wood_m, p_miny, p_maxy, p_maxr);
    skin_foliage_mesh_in_bounds(&mut pine_canopy_m, p_miny, p_maxy, p_maxr);
    let m_pine_unified = reg.insert_named(
        "clod::pine_unified",
        merge_foliage_wood_canopy("citadel_pine_unified", &[&pine_wood_m], &[&pine_canopy_m], 0.0),
    );
    let m_pine_wood = reg.insert_named("clod::pine_wood", pine_wood_m);
    let m_pine_canopy = reg.insert_named("clod::pine_canopy", pine_canopy_m);

    let mut fern_m = load_clod_raw("blossom_fern.clod", 10)?;
    skin_foliage_mesh(&mut fern_m);
    let m_fern = reg.insert_named("clod::fern", fern_m);

    let mat_voxel_banyan = reg.insert_named(
        "mat::voxel_banyan",
        MaterialAsset {
            name: "Citadel Voxel Banyan".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.16, 0.38, 0.11, 1.0],
            roughness: 0.72,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.32, 0.24, 0.17],
            vertex_palette_tip: [0.26, 0.48, 0.16],
            vertex_palette_tip_blend: 0.25,
            vertex_palette_variation: 0.18,
            ..Default::default()
        },
    );
    let mat_voxel_pine = reg.insert_named(
        "mat::voxel_pine",
        MaterialAsset {
            name: "Citadel Voxel Pine".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.11, 0.29, 0.10, 1.0],
            roughness: 0.74,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.26, 0.18, 0.12],
            vertex_palette_tip: [0.18, 0.38, 0.14],
            vertex_palette_tip_blend: 0.20,
            vertex_palette_variation: 0.18,
            ..Default::default()
        },
    );

    let m_cube = reg.insert_named("prim::cube", primitives::unit_cube());
    let m_sphere = reg.insert_named("prim::sphere", primitives::uv_sphere(24, 16));

    // Helper for static physics boxes
    let spawn_static_collider = |eng: &mut EngineRuntime, name: &str, center: Vec3, half: Vec3| -> Result<()> {
        let id = eng.world.spawn(EntitySpawnDesc {
            name: name.into(),
            world_position: center.as_dvec3(),
            tags: EntityTags::SPATIALLY_LOADED | EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE | EntityTags::STATIC_COLLIDER,
            ..Default::default()
        })?;
        eng.register_physics_body(PhysicsBodySpawn {
            entity: id,
            kind: BodyKind::Static,
            position: center.as_dvec3(),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box { half_extents: half.to_array() },
            mass: 0.0,
            friction: 0.6,
            restitution: 0.2,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        Ok(())
    };

    // 3. Monuments: Central Astral Armillary Spire + 8 Medallions + 4 Corner Observatory Spires
    let static_clod = EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD | EntityTags::SPATIALLY_LOADED;
    let spire_ent = engine.world.spawn(EntitySpawnDesc {
        name: "Central Astral Armillary Spire".into(),
        world_position: DVec3::new(0.0, 0.35, 0.0),
        scale: Vec3::splat(1.25),
        bounds_radius: 18.0,
        tags: static_clod,
        mesh: m_spire.id,
        material: mat_monument_pbr.id,
        ..Default::default()
    })?;
    engine.selected_entity = Some(spire_ent);
    spawn_static_collider(engine, "Central Spire Pedestal", Vec3::new(0.0, 1.4, 0.0), Vec3::new(4.2, 1.4, 4.2))?;

    for k in 0..8 {
        let a = TAU * k as f32 / 8.0;
        let rot = Quat::from_rotation_y(a);
        let pos = rot * Vec3::new(0.0, 2.05, 4.45);
        engine.world.spawn(EntitySpawnDesc {
            name: format!("Central Medallion {k}"),
            world_position: pos.as_dvec3(),
            rotation: rot,
            scale: Vec3::splat(0.75),
            tags: static_clod,
            mesh: m_medallion.id,
            material: if k % 4 == 3 { mat_monument_toon.id } else { mat_monument_pbr.id },
            ..Default::default()
        })?;
    }

    for (idx, &(sx, sz)) in [(-44.0f32, -44.0), (44.0, -44.0), (44.0, 44.0), (-44.0, 44.0)].iter().enumerate() {
        engine.world.spawn(EntitySpawnDesc {
            name: format!("Corner Observatory Spire {idx}"),
            world_position: DVec3::new(sx as f64, estate_ground_height(sx, sz) as f64, sz as f64),
            rotation: Quat::from_rotation_y(idx as f32 * 0.8),
            scale: Vec3::splat(0.88),
            bounds_radius: 14.0,
            tags: static_clod,
            mesh: m_spire.id,
            material: mat_monument_pbr.id,
            ..Default::default()
        })?;
    }

    // 12 Corinthian Colonnade Arches + 48 Tympanum Medallions
    for i in 0..12 {
        let angle = TAU * i as f32 / 12.0 + TAU / 24.0;
        let (s, c) = angle.sin_cos();
        let pos = Vec3::new(c * 39.5, 0.0, s * 39.5);
        let rot = Quat::from_rotation_y(FRAC_PI_2 - angle);
        let arch_xf = Mat4::from_rotation_translation(rot, pos);
        engine.world.spawn(EntitySpawnDesc {
            name: format!("Corinthian Colonnade Arch {i}"),
            world_position: pos.as_dvec3(),
            rotation: rot,
            bounds_radius: 8.5,
            tags: static_clod,
            mesh: m_arch.id,
            material: mat_monument_pbr.id,
            ..Default::default()
        })?;
        for col_x in [-3.1f32, 3.1] {
            spawn_static_collider(engine, "Arch Column", arch_xf.transform_point3(Vec3::new(col_x, 2.5, 0.0)), Vec3::new(0.85, 2.5, 0.85))?;
        }
        for (face_z, yaw_add) in [(0.92f32, 0.0f32), (-0.92, PI)] {
            for side_x in [-2.6f32, 2.6] {
                let om = arch_xf
                    * Mat4::from_translation(Vec3::new(side_x, 8.65, face_z))
                    * Mat4::from_rotation_y(yaw_add)
                    * Mat4::from_scale(Vec3::splat(0.72));
                let (sc, rt, tr) = om.to_scale_rotation_translation();
                engine.world.spawn(EntitySpawnDesc {
                    name: format!("Arch {i} Medallion"),
                    world_position: tr.as_dvec3(),
                    rotation: rt,
                    scale: sc,
                    tags: static_clod,
                    mesh: m_medallion.id,
                    material: mat_monument_pbr.id,
                    ..Default::default()
                })?;
            }
        }
    }

    // 16 Helical Runic Obelisks + 16 Emissive Beacon Crystal Orbs + 16 Point Light Entities!
    let mut beacon_entities = Vec::new();
    for (ring, radius, count) in [(0usize, 18.2f32, 8usize), (1, 51.5, 8)] {
        for k in 0..count {
            let angle = TAU * (k as f32 + 0.5 * ring as f32) / count as f32;
            let (s, c) = angle.sin_cos();
            let pos = Vec3::new(c * radius, 0.0, s * radius);
            let is_toon = ring == 0 && !k.is_multiple_of(2);
            let mat = if is_toon { mat_monument_toon } else { mat_monument_pbr };
            let rot = Quat::from_rotation_y(-angle);
            engine.world.spawn(EntitySpawnDesc {
                name: format!("Helical Runic Obelisk {ring}-{k}"),
                world_position: pos.as_dvec3(),
                rotation: rot,
                bounds_radius: 5.0,
                tags: static_clod,
                mesh: m_obelisk.id,
                material: mat.id,
                ..Default::default()
            })?;
            spawn_static_collider(engine, "Obelisk Plinth", pos + Vec3::Y * 1.4, Vec3::new(1.1, 1.4, 1.1))?;

            let tip = pos + Vec3::Y * 7.78;
            let warm = (k + ring).is_multiple_of(2);
            let emit_mat = if warm { mat_emit_amber } else { mat_emit_cyan };
            let light_col = if warm { [1.0, 0.64, 0.22] } else { [0.24, 0.82, 1.0] };
            let light_int = if warm { 26.0 } else { 24.0 };

            engine.world.spawn(EntitySpawnDesc {
                name: format!("Obelisk Crystal {ring}-{k}"),
                world_position: tip.as_dvec3(),
                scale: Vec3::splat(0.56),
                tags: EntityTags::VISIBLE | EntityTags::EMITTER | EntityTags::SPATIALLY_LOADED,
                mesh: m_sphere.id,
                material: emit_mat.id,
                ..Default::default()
            })?;
            // Light as Entity inside spatial chunk!
            let lid = engine.world.spawn(EntitySpawnDesc {
                name: format!("Obelisk Point Light {ring}-{k}"),
                world_position: (tip + Vec3::Y * 0.35).as_dvec3(),
                tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
                light: Some(LightComponent::point(light_col, light_int, 22.0, 0.25)),
                ..Default::default()
            })?;
            beacon_entities.push((lid, warm));
        }
    }

    // 2 Inner Sanctuary Reliquary Shrines
    for (idx, &(sx, sz, is_toon)) in [(-7.2f32, -7.2f32, false), (7.2, 7.2, true)].iter().enumerate() {
        engine.world.spawn(EntitySpawnDesc {
            name: format!("Inner Sanctuary Shrine {idx}"),
            world_position: DVec3::new(sx as f64, 0.0, sz as f64),
            tags: static_clod,
            mesh: m_shrine.id,
            material: if is_toon { mat_monument_toon.id } else { mat_monument_pbr.id },
            ..Default::default()
        })?;
    }

    // 4. 8 Stanford Dragon Guardians (Imperial Jade Toon & Gilded Bronze PBR)
    let dragon_gltf = load_gltf_scene(
        &reg,
        "citadel::dragon",
        &assets_root.join("scenes/dragon/dragon_core.gltf"),
        ShadingModel::Pbr,
    )?;
    let dragon_ext = (dragon_gltf.bounds_max - dragon_gltf.bounds_min).max_element().max(1e-3);
    let dragon_scale = 4.6 / dragon_ext;
    let dragon_pivot = Vec3::new(
        0.5 * (dragon_gltf.bounds_min.x + dragon_gltf.bounds_max.x),
        dragon_gltf.bounds_min.y,
        0.5 * (dragon_gltf.bounds_min.z + dragon_gltf.bounds_max.z),
    );
    for i in 0..8usize {
        let angle = TAU * i as f32 / 8.0 + TAU / 16.0;
        let (s, c) = angle.sin_cos();
        let pos = Vec3::new(c * 24.5, 0.0, s * 24.5);
        // Stepped Pedestal
        engine.world.spawn(EntitySpawnDesc {
            name: format!("Dragon Pedestal {i}"),
            world_position: (pos + Vec3::Y * 0.84).as_dvec3(),
            rotation: Quat::from_rotation_y(-angle),
            scale: Vec3::new(3.0, 1.68, 3.0),
            tags: static_clod,
            mesh: m_cube.id,
            material: mat_plaza.id,
            ..Default::default()
        })?;
        spawn_static_collider(engine, "Dragon Pedestal Collider", pos + Vec3::Y * 0.84, Vec3::new(1.5, 0.84, 1.5))?;

        let dragon_rot = Quat::from_rotation_y(FRAC_PI_2 - angle);
        let dragon_base = pos + Vec3::Y * 1.68 - dragon_rot * (dragon_pivot * dragon_scale);
        let d_mat = if i % 2 == 1 { mat_dragon_jade } else { mat_dragon_bronze };
        let d_tags = if i % 2 == 1 {
            static_clod | EntityTags::TOON_SHADING
        } else {
            static_clod
        };
        for inst in &dragon_gltf.instances {
            let full = Mat4::from_scale_rotation_translation(Vec3::splat(dragon_scale), dragon_rot, dragon_base)
                * inst.transform;
            let (sc, rt, tr) = full.to_scale_rotation_translation();
            engine.world.spawn(EntitySpawnDesc {
                name: format!("Citadel Dragon Guardian {i}"),
                world_position: tr.as_dvec3(),
                rotation: rt,
                scale: sc,
                bounds_radius: 3.5,
                tags: d_tags,
                mesh: inst.mesh.id,
                material: d_mat.id,
                ..Default::default()
            })?;
        }
    }

    // 5. Citadel Plaza Masonry Heightfield + 16 Outer Sanctuary Hills + 2 Cascade Waterfalls
    let plaza_mesh = reg.insert_named("citadel::plaza", build_plaza_mesh());
    engine.world.spawn(EntitySpawnDesc {
        name: "Citadel Plaza Terrace".into(),
        world_position: DVec3::ZERO,
        bounds_radius: 85.0,
        tags: EntityTags::VISIBLE | EntityTags::SPATIALLY_LOADED,
        mesh: plaza_mesh.id,
        material: mat_plaza.id,
        ..Default::default()
    })?;
    spawn_static_collider(engine, "Plaza Main Floor", Vec3::new(0.0, -0.5, 0.0), Vec3::new(64.0, 0.5, 64.0))?;

    for tz in -3..3 {
        for tx in -3..3 {
            let hm = reg.insert_named(
                &format!("citadel::hill_{tx}_{tz}"),
                build_outer_terrain_tile(tx, tz),
            );
            engine.world.spawn(EntitySpawnDesc {
                name: format!("Sanctuary Terrain ({tx},{tz})"),
                world_position: DVec3::ZERO,
                bounds_radius: 120.0,
                tags: EntityTags::VISIBLE | EntityTags::SPATIALLY_LOADED,
                mesh: hm.id,
                material: mat_soil.id,
                ..Default::default()
            })?;
        }
    }

    // 2 Stepped Cascade Waterfalls (z = -15.2 & z = +15.2)
    let water_ribbon = reg.insert_named("citadel::waterfall_ribbon", build_waterfall_ribbon());
    for (idx, &(z_pos, yaw)) in [(-15.2f32, 0.0f32), (15.2, PI)].iter().enumerate() {
        let root_rot = Quat::from_rotation_y(yaw);
        let root_pos = Vec3::new(0.0, -0.18, z_pos);
        engine.world.spawn(EntitySpawnDesc {
            name: format!("Citadel Cascade Waterfall {idx}"),
            world_position: root_pos.as_dvec3(),
            rotation: root_rot,
            tags: EntityTags::VISIBLE | EntityTags::WATER_EFFECT | EntityTags::SPATIALLY_LOADED,
            mesh: water_ribbon.id,
            material: mat_water.id,
            ..Default::default()
        })?;
        for step in 0..5 {
            let top = 0.4 + (5 - step) as f32 * 0.52;
            let z_loc = -4.2 + (step as f32 + 0.5) * 1.45;
            let wp = root_pos + root_rot * Vec3::new(0.0, top * 0.5, z_loc);
            engine.world.spawn(EntitySpawnDesc {
                name: format!("Aqueduct Step {idx}-{step}"),
                world_position: wp.as_dvec3(),
                rotation: root_rot,
                scale: Vec3::new(3.1, top, 1.45),
                tags: static_clod,
                mesh: m_cube.id,
                material: mat_plaza.id,
                ..Default::default()
            })?;
        }
    }

    // 6. Botanical Groves (Sacred Banyans, Imperial Pines, Blossom Ferns) with GPU Wind + Outer Streamed Chunks!
    let mut rng = Lcg::new(0xc17a_de10);
    let foliage_tags = static_clod | EntityTags::VOXEL_FOLIAGE | EntityTags::WIND_ANIMATED;
    let is_arena = |x: f32, z: f32| {
        (x.abs() > 22.0 && x.abs() < 38.0 && z.abs() < 34.0)
            || (x > 13.0 && x < 22.5 && z > -35.5 && z < -12.5)
            || (x > -22.5 && x < -13.0 && z > 12.5 && z < 35.5)
            || (x.abs() < 5.8 && z.abs() > 10.0 && z.abs() < 36.5)
    };
    let mut banyans = 0usize;
    let mut pines = 0usize;
    for ring in 0..6 {
        let base_r = [33.5f32, 44.5, 56.0, 68.0, 80.0, 94.0][ring];
        let slots = [16usize, 24, 28, 30, 32, 34][ring];
        for k in 0..slots {
            let a = TAU * (k as f32 + rng.signed() * 0.22) / slots as f32;
            let r = base_r + rng.signed() * 2.4;
            let (s, c) = a.sin_cos();
            let (x, z) = (c * r, s * r);
            let in_cam = x > 11.0 && x < 31.5 && z > 18.0 && z < 54.0;
            if is_arena(x, z) || in_cam {
                continue;
            }
            let y = estate_ground_height(x, z) - 0.05;
            let scale = Vec3::splat(0.84 + 0.36 * rng.next_f32());
            let rot = Quat::from_rotation_y(TAU * rng.next_f32());
            let (wood, bark, leaf, fol) = if (k + ring).is_multiple_of(2) && banyans < 72 {
                banyans += 1;
                (m_banyan_wood, mat_banyan_bark, m_banyan_canopy, mat_banyan_foliage)
            } else if pines < 84 {
                pines += 1;
                (m_pine_wood, mat_pine_bark, m_pine_canopy, mat_pine_foliage)
            } else {
                continue;
            };
            engine.world.spawn(EntitySpawnDesc {
                name: "Citadel Tree Trunk".into(),
                world_position: DVec3::new(x as f64, y as f64, z as f64),
                rotation: rot,
                scale,
                bounds_radius: 6.0,
                tags: foliage_tags,
                mesh: wood.id,
                material: bark.id,
                ..Default::default()
            })?;
            engine.world.spawn(EntitySpawnDesc {
                name: "Citadel Tree Canopy".into(),
                world_position: DVec3::new(x as f64, y as f64, z as f64),
                rotation: rot,
                scale,
                bounds_radius: 7.5,
                tags: foliage_tags,
                mesh: leaf.id,
                material: fol.id,
                ..Default::default()
            })?;
        }
    }

    for i in 0..320u32 {
        let (r, a) = if i < 100 {
            let bank = if i.is_multiple_of(2) { 7.85 } else { 11.45 };
            (bank + rng.signed() * 0.35, TAU * i as f32 / 100.0)
        } else {
            (31.0 + 55.0 * rng.next_f32(), TAU * rng.next_f32())
        };
        let (s, c) = a.sin_cos();
        let (x, z) = (c * r, s * r);
        if is_arena(x, z) {
            continue;
        }
        let y = estate_ground_height(x, z) - 0.02;
        engine.world.spawn(EntitySpawnDesc {
            name: "Blossom Fern".into(),
            world_position: DVec3::new(x as f64, y as f64, z as f64),
            rotation: Quat::from_rotation_y(TAU * rng.next_f32()),
            scale: Vec3::splat(0.78 + 0.54 * rng.next_f32()),
            bounds_radius: 1.5,
            tags: foliage_tags,
            mesh: m_fern.id,
            material: mat_fern_foliage.id,
            ..Default::default()
        })?;
    }

    // Register Outer Sanctuary Streamed Estate ChunkBlueprints scaled to `chunk_size_m` (128m chunks!)
    let chunk_sz = engine.world.config.chunk_size_m;
    let mut chunk_bps: HashMap<IVec3, ChunkBlueprint> = HashMap::new();
    let mut erng = Lcg::new(0x51c9_a47d);
    for gz in -4i32..=3 {
        for gx in -4i32..=3 {
            let coord = IVec3::new(gx, 0, gz);
            let origin = engine.world.chunk_origin(coord);
            let mut bp = ChunkBlueprint {
                coord,
                ..Default::default()
            };
            // Scatter spires & paired tree trunks + canopies across the full 128m chunk outside the inner 76m sanctuary
            for k in 0..5 {
                let px = origin.x as f32 + 12.0 + erng.next_f32() * (chunk_sz - 24.0);
                let pz = origin.z as f32 + 12.0 + erng.next_f32() * (chunk_sz - 24.0);
                if px.hypot(pz) < 76.0 {
                    continue;
                }
                let py = estate_ground_height(px, pz) - 0.08;
                let rot = Quat::from_rotation_y(TAU * erng.next_f32());
                match k % 3 {
                    0 => {
                        let desc = EntitySpawnDesc {
                            name: format!("Estate Streamed Spire ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(0.72),
                            bounds_radius: 12.0,
                            tags: static_clod,
                            mesh: m_spire.id,
                            material: mat_monument_pbr.id,
                            ..Default::default()
                        };
                        bp.proxy_entities.push(desc.clone());
                        bp.detail_entities.push(desc);
                    }
                    1 => {
                        let trunk = EntitySpawnDesc {
                            name: format!("Estate Streamed Banyan Wood ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(1.10),
                            bounds_radius: 10.0,
                            tags: foliage_tags,
                            mesh: m_banyan_wood.id,
                            material: mat_banyan_bark.id,
                            ..Default::default()
                        };
                        let leaf = EntitySpawnDesc {
                            name: format!("Estate Streamed Banyan Leaf ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(1.10),
                            bounds_radius: 11.0,
                            tags: foliage_tags,
                            mesh: m_banyan_canopy.id,
                            material: mat_banyan_foliage.id,
                            ..Default::default()
                        };
                        bp.proxy_entities.push(EntitySpawnDesc {
                            name: format!("Estate Voxel Banyan ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(1.10),
                            bounds_radius: 11.0,
                            tags: foliage_tags | EntityTags::HLOD_PROXY,
                            mesh: m_banyan_unified.id,
                            material: mat_voxel_banyan.id,
                            ..Default::default()
                        });
                        bp.detail_entities.push(trunk);
                        bp.detail_entities.push(leaf);
                    }
                    _ => {
                        let trunk = EntitySpawnDesc {
                            name: format!("Estate Streamed Pine Wood ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(1.10),
                            bounds_radius: 10.0,
                            tags: foliage_tags,
                            mesh: m_pine_wood.id,
                            material: mat_pine_bark.id,
                            ..Default::default()
                        };
                        let leaf = EntitySpawnDesc {
                            name: format!("Estate Streamed Pine Leaf ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(1.10),
                            bounds_radius: 11.0,
                            tags: foliage_tags,
                            mesh: m_pine_canopy.id,
                            material: mat_pine_foliage.id,
                            ..Default::default()
                        };
                        bp.proxy_entities.push(EntitySpawnDesc {
                            name: format!("Estate Voxel Pine ({gx},{gz})-{k}"),
                            world_position: DVec3::new(px as f64, py as f64, pz as f64),
                            rotation: rot,
                            scale: Vec3::splat(1.10),
                            bounds_radius: 11.0,
                            tags: foliage_tags | EntityTags::HLOD_PROXY,
                            mesh: m_pine_unified.id,
                            material: mat_voxel_pine.id,
                            ..Default::default()
                        });
                        bp.detail_entities.push(trunk);
                        bp.detail_entities.push(leaf);
                    }
                }
            }
            if !bp.detail_entities.is_empty() {
                chunk_bps.insert(coord, bp);
            }
        }
    }
    for bp in chunk_bps.into_values() {
        engine.world.register_chunk_blueprint(bp);
    }

    // 7. Full Rapier3D Physics Arena: 4 Spinning Bronze Carousels + Kinetic Chute Spring Pads + 40 Dynamic Bodies!
    let mat_gold = reg.insert_named(
        "mat::phys_gold",
        MaterialAsset {
            shading: ShadingModel::Pbr,
            base_color: [0.94, 0.74, 0.28, 1.0],
            metallic: 0.94,
            roughness: 0.16,
            ..Default::default()
        },
    );
    let mat_chrome = reg.insert_named(
        "mat::phys_chrome",
        MaterialAsset {
            shading: ShadingModel::Pbr,
            base_color: [0.84, 0.87, 0.92, 1.0],
            metallic: 0.96,
            roughness: 0.12,
            ..Default::default()
        },
    );
    let mat_bronze = reg.insert_named(
        "mat::phys_bronze",
        MaterialAsset {
            shading: ShadingModel::Pbr,
            base_color: [0.42, 0.29, 0.16, 1.0],
            metallic: 0.88,
            roughness: 0.30,
            ..Default::default()
        },
    );
    let mat_toon_sapphire = reg.insert_named(
        "mat::phys_sapphire",
        MaterialAsset {
            shading: ShadingModel::Toon,
            base_color: [0.18, 0.42, 0.88, 1.0],
            metallic: 0.12,
            roughness: 0.24,
            ..Default::default()
        },
    );

    for (idx, &(cx, cz, omega)) in [
        (13.5f32, 13.5f32, 0.42f32),
        (-13.5, 13.5, -0.42),
        (-13.5, -13.5, 0.46),
        (13.5, -13.5, -0.46),
    ]
    .iter()
    .enumerate()
    {
        let center = DVec3::new(cx as f64, -0.10, cz as f64);
        let id = engine.world.spawn(EntitySpawnDesc {
            name: format!("Rotating Astrolabe Carousel {idx}"),
            world_position: center,
            scale: Vec3::new(5.6, 0.40, 5.6),
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED | EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE | EntityTags::KINEMATIC,
            mesh: m_cube.id,
            material: mat_bronze.id,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: id,
            kind: BodyKind::Kinematic,
            position: center,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box { half_extents: [2.8, 0.20, 2.8] },
            mass: 0.0,
            friction: 0.8,
            restitution: 0.1,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        engine.turntables.push(TurntableRecord {
            entity: id,
            center,
            axis: Vec3::Y,
            base_rot: Quat::IDENTITY,
            omega,
            angle: idx as f32 * 0.4,
            is_kinematic_physics: true,
        });
    }

    // Reactive Spring Trampoline Pads in NE & SW Kinetic Chutes
    for (idx, &(sx, sz)) in [(17.5f32, -18.5f32), (17.5, -24.5), (-17.5, 18.5), (-17.5, 24.5)].iter().enumerate() {
        let p = DVec3::new(sx as f64, 0.12, sz as f64);
        let id = engine.world.spawn(EntitySpawnDesc {
            name: format!("Kinetic Spring Trampoline {idx}"),
            world_position: p,
            scale: Vec3::new(3.6, 0.24, 3.6),
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::SPATIALLY_LOADED | EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE,
            mesh: m_cube.id,
            material: mat_toon_sapphire.id,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: id,
            kind: BodyKind::Static,
            position: p,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box { half_extents: [1.8, 0.12, 1.8] },
            mass: 0.0,
            friction: 0.3,
            restitution: 0.85,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        engine.register_trigger_zone(id, Vec3::new(0.0, 8.8, 0.0));
    }

    // 40 Dynamic Rigid Bodies bouncing & tumbling across Kinetic Chutes & Plaza
    let phys_mats = [mat_gold, mat_chrome, mat_dragon_jade, mat_toon_sapphire];
    for i in 0..40usize {
        let ne = i % 2 == 0;
        let lane = (i / 2) % 10;
        let px = if ne { 16.0 + (i % 4) as f32 * 0.9 } else { -16.0 - (i % 4) as f32 * 0.9 };
        let pz = if ne { -16.5 - lane as f32 * 1.1 } else { 16.5 + lane as f32 * 1.1 };
        let py = 2.0 + (i % 6) as f32 * 1.15;
        let is_sphere = i % 3 != 0;
        let m_h = if is_sphere { m_sphere } else { m_cube };
        let sc = if is_sphere { Vec3::splat(0.75) } else { Vec3::splat(0.62) };
        let pos = DVec3::new(px as f64, py as f64, pz as f64);
        let id = engine.world.spawn(EntitySpawnDesc {
            name: format!("Kinetic Rigid Body {i}"),
            world_position: pos,
            scale: sc,
            bounds_radius: 0.5,
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::MOVABLE | EntityTags::SPATIALLY_LOADED | EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE | EntityTags::DYNAMIC_BODY,
            mesh: m_h.id,
            material: phys_mats[i % phys_mats.len()].id,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: id,
            kind: BodyKind::Dynamic,
            position: pos,
            rotation: Quat::from_rotation_y(i as f32 * 0.5),
            shape: if is_sphere {
                ColliderShape::Sphere { radius: 0.38 }
            } else {
                ColliderShape::Box { half_extents: [0.31, 0.31, 0.31] }
            },
            mass: 2.5,
            friction: 0.35,
            restitution: 0.65,
            linear_velocity: Vec3::new(if ne { -0.4 } else { 0.4 }, 0.0, if ne { 0.8 } else { -0.8 }),
            angular_velocity: Vec3::new(1.2, 0.8, -0.9),
        });
    }

    // 8. 160 Silver-Wolf Animated NPCs (glTF skeleton + Kimodo Motion Matching + SkewWarp Motion Warping + Mover 2.0)
    if npc_count > 0 {
        let bank = Arc::new(MotionBank::load_from_dir(&assets_root.join("motion"))?);
        let sw_gltf = load_gltf_scene(
            &reg,
            "citadel::silver_wolf",
            &assets_root.join("characters/silver-wolf/scene.gltf"),
            ShadingModel::Toon,
        )?;
        let shared_skel = sw_gltf.skeletons.first().copied();
        let skel_id = shared_skel.map(|h| h.id).unwrap_or(AssetId::INVALID);
        engine.motion_bank = Some(Arc::clone(&bank));
        engine.shared_skeleton = shared_skel;

        let n_parkour = (npc_count / 5).max(1);
        let n_bridge = (npc_count.saturating_sub(n_parkour)) / 4;

        for i in 0..npc_count {
            let (role_kind, origin, dir, reach, upper_overlay) = if i < n_parkour {
                let east = i % 2 == 0;
                let slot = i / 2;
                let per_side = n_parkour.div_ceil(2).max(1);
                let z_off = (slot as f32 - (per_side - 1) as f32 * 0.5) * 3.85;
                let x_base = if east { 29.0 } else { -29.0 };
                (0u8, DVec3::new(x_base as f64, 0.0, z_off as f64), Vec3::Z, 6.5, false)
            } else if i < n_parkour + n_bridge {
                let bi = i - n_parkour;
                let radius = if bi % 2 == 0 { 9.8 } else { 15.4 };
                let a = TAU * (bi as f32 + 0.25) / n_bridge.max(1) as f32;
                let (s, c) = a.sin_cos();
                let tangent = Vec3::new(-s, 0.0, c);
                (1u8, DVec3::new((c * radius) as f64, 0.0, (s * radius) as f64), tangent, 4.5, false)
            } else {
                let pi = i - n_parkour - n_bridge;
                let avenue = pi % 8;
                let a = TAU * avenue as f32 / 8.0;
                let (s, c) = a.sin_cos();
                let r = if (pi / 8) % 2 == 0 { 13.5 } else { 25.0 };
                let reach = if (pi / 8) % 2 == 0 { 11.5 } else { 9.5 };
                let dir = Vec3::new(-s, 0.0, c);
                (2u8, DVec3::new((c * r) as f64, 0.0, (s * r) as f64), dir, reach, pi % 3 == 0)
            };

            let phase = i as f32 * 0.73;
            let start_pos = origin + (dir * (phase.sin() * reach * 0.5)).as_dvec3();
            let start_rot = Quat::from_rotation_y(dir.x.atan2(dir.z));

            // Extract Armature Z-up -> World Y-up root rotation (-90 deg X) from glTF node transform
            let primary = &sw_gltf.instances[0];
            let (_, mesh_root_rot, _) = primary.transform.to_scale_rotation_translation();
            let visual_rot = start_rot * mesh_root_rot;

            // Spawn Silver-Wolf root mesh primitive (all 6 submeshes share the same entity transform/skeleton via SceneGraph)
            let root_id = engine.world.spawn(EntitySpawnDesc {
                name: format!("SilverWolf NPC {i}"),
                world_position: start_pos,
                rotation: visual_rot,
                scale: Vec3::ONE,
                bounds_radius: 1.1,
                tags: EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::MOVABLE
                    | EntityTags::SPATIALLY_LOADED
                    | EntityTags::HAS_SKELETON
                    | EntityTags::UAF_ACTIVE
                    | EntityTags::MOVER_ENABLED
                    | EntityTags::MOTION_MATCHING
                    | EntityTags::MOTION_WARPING
                    | EntityTags::TOON_SHADING,
                mesh: primary.mesh.id,
                material: primary.material.id,
                skeleton: skel_id,
                ..Default::default()
            })?;

            // Attach all remaining character submeshes (hair/dress/glasses/boots) for every NPC
            for sub in sw_gltf.instances.iter().skip(1) {
                let sub_id = engine.world.spawn(EntitySpawnDesc {
                    name: format!("SilverWolf Sub {i}"),
                    world_position: start_pos,
                    rotation: visual_rot,
                    scale: Vec3::ONE,
                    bounds_radius: 1.1,
                    tags: EntityTags::VISIBLE
                        | EntityTags::CAST_SHADOW
                        | EntityTags::MOVABLE
                        | EntityTags::SPATIALLY_LOADED
                        | EntityTags::HAS_SKELETON
                        | EntityTags::UAF_ACTIVE
                        | EntityTags::TOON_SHADING,
                    mesh: sub.mesh.id,
                    material: sub.material.id,
                    skeleton: skel_id,
                    ..Default::default()
                })?;
                engine.world.scene_graph.attach(sub_id, root_id);
            }

            let mut uaf = UafInstance::new(root_id, bank.bone_names.len(), phase, upper_overlay);
            uaf.current_sample = (i * 53) % bank.poses.len().max(1);
            let warp_targets = if role_kind == 0 {
                vec![WarpTarget::new(
                    "VaultApex",
                    origin + DVec3::new(0.0, 1.15, 0.0),
                    start_rot,
                )]
            } else {
                Vec::new()
            };

            let is_dyn = role_kind == 1;
            engine.register_physics_body(PhysicsBodySpawn {
                entity: root_id,
                kind: if is_dyn {
                    BodyKind::DynamicCharacter
                } else {
                    BodyKind::Kinematic
                },
                position: start_pos + DVec3::new(0.0, 0.85, 0.0),
                rotation: start_rot,
                shape: ColliderShape::CapsuleY {
                    half_height: 0.55,
                    radius: 0.30,
                },
                mass: if is_dyn { 48.0 } else { 0.0 },
                friction: 0.30,
                restitution: if is_dyn { 0.55 } else { 0.25 },
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            });

            engine.npcs.push(NpcAgent {
                entity: root_id,
                mover: MoverComponent::new(root_id, start_pos, start_rot),
                uaf,
                mesh_root_rot,
                role_kind,
                lane_origin: origin,
                lane_dir: dir,
                reach,
                phase,
                warp_targets,
                is_dynamic_physics: is_dyn,
            });
        }
    }

    // 9. Persistent Celestial Light Entities (Sun/Moon Directional + Zenith Sky Fill) + 4 Central Spire Uplights
    let sun_entity = engine.world.spawn(EntitySpawnDesc {
        name: "Citadel golden sun".into(),
        world_position: DVec3::ZERO,
        rotation: LightComponent::aiming_rotation(-Vec3::new(-0.52, 0.76, 0.39).normalize()),
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(LightComponent::directional([1.0, 0.88, 0.68], 2.15, 0.30, 0.0)),
        ..Default::default()
    })?;
    let sky_fill_entity = engine.world.spawn(EntitySpawnDesc {
        name: "Citadel zenith sky fill".into(),
        world_position: DVec3::ZERO,
        rotation: LightComponent::aiming_rotation(Vec3::new(0.35, -0.86, -0.28).normalize()),
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(LightComponent::directional([0.52, 0.70, 1.0], 0.44, 1.0, 0.80)),
        ..Default::default()
    })?;

    let mut uplight_entities = Vec::new();
    for k in 0..4 {
        let a = TAU * k as f32 / 4.0 + FRAC_PI_4;
        let id = engine.world.spawn(EntitySpawnDesc {
            name: format!("Central spire uplight {k}"),
            world_position: DVec3::new((a.cos() * 4.8) as f64, 3.8, (a.sin() * 4.8) as f64),
            tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
            light: Some(LightComponent::point([1.0, 0.76, 0.36], 34.0, 26.0, 0.3)),
            ..Default::default()
        })?;
        uplight_entities.push(id);
    }

    // Sync submesh children with parent NPCs each frame via helper in main loop
    Ok(CitadelLightRig {
        sun_entity,
        sky_fill_entity,
        uplight_entities,
        beacon_entities,
        hour: 15.8, // Golden Hour opening vista matching config/citadel.json!
        cycle_seconds: 72.0,
    })
}

fn build_heightfield(
    name: &str,
    origin: [f32; 2],
    span: f32,
    subdiv: u32,
    uv_scale: f32,
    normal_step: f32,
    height_at: impl Fn(f32, f32) -> f32,
    normal_height: impl Fn(f32, f32) -> f32,
) -> MeshAsset {
    let verts = ((subdiv + 1) * (subdiv + 1)) as usize;
    let mut positions = Vec::with_capacity(verts);
    let mut normals = Vec::with_capacity(verts);
    let mut uvs = Vec::with_capacity(verts);
    let mut indices = Vec::with_capacity((subdiv * subdiv * 6) as usize);
    let ny = 2.0 * normal_step;

    for iz in 0..=subdiv {
        let z = origin[1] + span * iz as f32 / subdiv as f32;
        for ix in 0..=subdiv {
            let x = origin[0] + span * ix as f32 / subdiv as f32;
            let y = height_at(x, z);
            let hx = normal_height(x + normal_step, z) - normal_height(x - normal_step, z);
            let hz = normal_height(x, z + normal_step) - normal_height(x, z - normal_step);
            let n = Vec3::new(-hx, ny, -hz).normalize();
            positions.push([x, y, z]);
            normals.push(n.to_array());
            uvs.push([x * uv_scale, z * uv_scale]);
        }
    }
    let stride = subdiv + 1;
    for iz in 0..subdiv {
        for ix in 0..subdiv {
            let a = iz * stride + ix;
            let b = a + 1;
            let c = a + stride + 1;
            let d = a + stride;
            indices.extend_from_slice(&[a, d, c, a, c, b]);
        }
    }
    let mut m = MeshAsset {
        name: name.into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: span,
        flags: engine_assets::MeshFlags::EXPLICIT_SET
            | engine_assets::MeshFlags::TERRAIN_TRADITIONAL,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    m.compute_bounds();
    m
}

fn build_plaza_mesh() -> MeshAsset {
    let smooth = |u: f32| {
        let t = u.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let height_at = |x: f32, z: f32| -> f32 {
        let r = (x * x + z * z).sqrt();
        if r > 58.5 {
            return -0.75 * smooth((r - 58.5) / 1.5);
        }
        if r < 6.2 {
            return 0.36 * (1.0 - (r - 5.2).max(0.0));
        }
        for moat_r in [9.8f32, 15.4f32] {
            let dist = (r - moat_r).abs();
            if dist < 1.45 {
                return -0.40 * smooth(1.0 - dist / 1.45);
            }
        }
        let ax = x.abs();
        let az = z.abs();
        if (23.6..34.5).contains(&ax) && az < 32.3 {
            let wx = smooth((ax - 23.6) / 0.65) * smooth((34.5 - ax) / 0.65);
            let wz = smooth((32.3 - az) / 0.65);
            return -1.12 * wx * wz;
        }
        0.0
    };
    build_heightfield("plaza", [-60.0, -60.0], 120.0, 144, 0.14, 0.35, height_at, height_at)
}

fn build_outer_terrain_tile(tx: i32, tz: i32) -> MeshAsset {
    let tile_size = 90.0f32;
    let origin = [tx as f32 * tile_size, tz as f32 * tile_size];
    let height_at = |x: f32, z: f32| {
        let r = (x * x + z * z).sqrt();
        if r < 57.5 {
            -0.65 * (1.0 - ((r - 53.0) / 4.5).clamp(0.0, 1.0))
        } else {
            estate_ground_height(x, z)
        }
    };
    build_heightfield(
        "outer_hill",
        origin,
        tile_size,
        48,
        0.08,
        0.6,
        height_at,
        estate_ground_height,
    )
}

fn build_waterfall_ribbon() -> MeshAsset {
    let cols = 16u32;
    let rows = 48u32;
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    for r in 0..=rows {
        let v = r as f32 / rows as f32;
        let z = -4.2 + v * 7.5;
        let y = (3.08 * (1.0 - v) + 0.12 * (v * PI * 10.0).sin()).max(0.05);
        for c in 0..=cols {
            let u = c as f32 / cols as f32;
            let x = (u - 0.5) * 2.85;
            positions.push([x, y, z]);
            normals.push([0.0, 0.72, 0.69]);
            uvs.push([u, v]);
        }
    }
    let stride = cols + 1;
    for r in 0..rows {
        for c in 0..cols {
            let a = r * stride + c;
            let b = a + 1;
            let d = a + stride;
            let e = d + 1;
            indices.extend_from_slice(&[a, d, e, a, e, b]);
        }
    }
    let mut m = MeshAsset {
        name: "cascade_waterfall".into(),
        positions,
        normals,
        uvs,
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        bounds_center: [0.0; 3],
        bounds_radius: 6.0,
        flags: engine_assets::MeshFlags::EXPLICIT_SET | engine_assets::MeshFlags::WATER,
        clod_streams: None,
        clod_paging: None,
        pages_path: None,
        plant: None,
    };
    m.compute_bounds();
    m
}
