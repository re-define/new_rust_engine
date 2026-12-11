//! Flagship Open-World Showcase: "Kovir Alpine Fjord & Valdrest Port" (3.2 km × 3.2 km)
//! Inspired by UE5.6 / Witcher 4 Kovir Tech Demo, exercising every subsystem of `new_rust_engine` at scale:
//! - 625 × 128m spatial chunks (`25 × 25 = 3,200 m × 3,200 m`) with live 4-state World Partition streaming
//!   (`Unloaded <-> ProxyOnly <-> LoadedDormant <-> ActiveSim`) + anti-crack perimeter terrain skirts
//! - 14 real CC0 Poly Haven photogrammetry glTF models + 7 1K PBR (Diffuse + NormalGL + ARM) texture sets
//!   + 4 GPU-streamed `.clod` v2 virtual geometry archives (`imperial_pine`, `blossom_fern`, `boulder_01`, `tree_stump_01`)
//! - Zero Vertex WPO Foliage: ALL near/mid trees use 4-bone hierarchical GPU skeletal wind rigging
//!   (`TrunkBase -> LowerTrunk -> UpperTrunk -> CrownTip`), while ALL distant forests (`ProxyOnly`) use
//!   real 3D Micro-Voxel Conifer Assemblies (26-neighbor volumetric AO, snow-dusted tops, far shadows!)
//! - GPU-Driven Compute Frustum & 2-Cascade Shadow Culling (`cull_frustum.slang` + `vkCmdDrawIndexedIndirect`)
//! - Alpine Valley Atmosphere: Cold blue-teal exponential height fog + depth-aware 8-step ray-marched
//!   drifting cliffside mountain cloud mist (`alpine_atmosphere = true`)
//! - Living Valdrest Port Town: 36 sculpted Nordic slate/timber cottages with warm hearth windows & street
//!   lanterns, `modular_fort_01` keep & distant Peninsula Citadel, `modular_wooden_pier` docks, 3 rigged
//!   `dutch_ship_medium` sailing ships, Arched Stone River Bridge, 120 UAF NPCs & Rapier3D physics props!

use crate::citadel::CitadelLightRig;
use crate::kovir_assets::{
    build_kovir_terrain_chunk, build_nordic_cottage, build_proxy_cottage_mesh,
    build_proxy_fortress_mesh, build_stone_bridge_mesh, fbm2, kovir_height, kovir_normal,
    peninsula_fort_blend, river_center_x, river_half_width, river_signed_dist, valdrest_town_blend,
};
use anyhow::Result;
use engine_assets::{
    ColliderShape, GltfSceneData, GpuWorldSurfaceParams, MaterialAsset, MaterialFlags, MeshAsset,
    NaniteAssemblyAsset, NaniteAssemblyPart, ShadingModel,
    gltf_loader::{load_gltf_scene, load_gltf_scene_with_options, load_image_texture},
    load_clod_v2, merge_foliage_wood_canopy, primitives, skin_foliage_mesh,
    skin_foliage_mesh_in_bounds,
};
use engine_core::{AssetHandle, AssetId, EntityTags};
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_procgen::{
    BiomeLayerRule, FoliageRecipe, GeologyRecipe, bake_cluster_lod_and_voxels, evaluate_pcg_chunk,
    generate_conifer_assembly, generate_high_precision_rock, generate_high_precision_tree,
    write_virtual_pages_package,
};
use engine_runtime::{EngineRuntime, NpcAgent};
use engine_uaf::{MotionBank, UafInstance};
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent, LightKind};
use glam::{DVec3, IVec3, Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::Path;
use std::sync::Arc;

pub const KOVIR_TOUR_SECONDS: f32 = 34.0;

struct Lcg(u64);
impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as u32) as f32 / ((1u32 << 24) as f32)
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

#[derive(Clone, Copy)]
struct TourKey {
    t: f32,
    eye: Vec3,
    target: Vec3,
}

/// 1.4+ km continuous Witcher-4-inspired alpine fly-through:
/// Starts high on the East-South-East rocky cliff overlook gazing down over a sweeping dense spruce canopy,
/// Valdrest snowy port town, red ironstone alpine cliffs & fjord bay -> plunges over swaying skeletal spruces ->
/// glides along Valdrest harbor, wooden piers & Dutch sailing ships -> crosses the arched stone bridge ->
/// flies out over the glacial fjord as the Distant Peninsula Citadel streams from ProxyOnly -> FullDetail!
const KOVIR_KEYS: &[TourKey] = &[
    // Shot 0: Iconic High Rocky Cliff Overlook matching Witcher 4 Kovir vista!
    // Eye sits cleanly ABOVE the foreground snowy rock ledge (`+16m` above local terrain) looking NW down valley!
    TourKey {
        t: 0.00,
        eye: Vec3::new(198.0, 128.0, 276.0),
        target: Vec3::new(-32.0, 32.0, -135.0),
    },
    // Gentle drift forward over the cliff rim past tall skeletal foreground firs
    TourKey {
        t: 0.15,
        eye: Vec3::new(164.0, 104.0, 224.0),
        target: Vec3::new(-28.0, 22.0, -110.0),
    },
    // Shot 1: Sweeping cleanly over the dense swaying skeletal spruce forest toward Valdrest Port
    TourKey {
        t: 0.30,
        eye: Vec3::new(82.0, 52.0, 102.0),
        target: Vec3::new(8.0, 12.0, -35.0),
    },
    // Shot 2: Low cinematic pass through Valdrest's snowy port streets, piers, fire pit & moored Dutch ships
    TourKey {
        t: 0.48,
        eye: Vec3::new(14.0, 19.0, 28.0),
        target: Vec3::new(-52.0, 8.0, -82.0),
    },
    // Shot 3: Gliding past the Dutch sailing ships & right over the Arched Stone River Bridge
    TourKey {
        t: 0.64,
        eye: Vec3::new(-64.0, 22.0, -96.0),
        target: Vec3::new(-215.0, 20.0, -245.0),
    },
    // Shot 4: Sweeping across the sparkling glacial Fjord Bay as Peninsula Citadel streams Proxy -> FullDetail!
    TourKey {
        t: 0.80,
        eye: Vec3::new(-285.0, 48.0, -335.0),
        target: Vec3::new(-455.0, 32.0, -490.0),
    },
    // Clean high outer-orbit arc skirting outside the Peninsula Citadel towers (never clipping masonry!)
    TourKey {
        t: 0.90,
        eye: Vec3::new(-385.0, 74.0, -605.0),
        target: Vec3::new(-455.0, 28.0, -490.0),
    },
    // Shot 5: Grand Golden-Hour Panorama orbiting the Peninsula Citadel looking back across the 3.2km valley
    TourKey {
        t: 1.00,
        eye: Vec3::new(-548.0, 74.0, -568.0),
        target: Vec3::new(-42.0, 46.0, -110.0),
    },
];

fn catmull_rom(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, u: f32) -> Vec3 {
    let u2 = u * u;
    let u3 = u2 * u;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * u
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * u2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * u3)
}

pub fn sample_kovir_tour(progress: f32) -> (DVec3, DVec3) {
    let t = progress.clamp(0.0, 1.0);
    let last = KOVIR_KEYS.len() - 1;
    let seg = KOVIR_KEYS
        .windows(2)
        .position(|w| t <= w[1].t)
        .unwrap_or(last - 1);
    let k0 = KOVIR_KEYS[seg.saturating_sub(1)];
    let k1 = KOVIR_KEYS[seg];
    let k2 = KOVIR_KEYS[(seg + 1).min(last)];
    let k3 = KOVIR_KEYS[(seg + 2).min(last)];
    let span = (k2.t - k1.t).max(1e-5);
    let u = ((t - k1.t) / span).clamp(0.0, 1.0);
    let mut eye = catmull_rom(k0.eye, k1.eye, k2.eye, k3.eye, u);
    let target = catmull_rom(k0.target, k1.target, k2.target, k3.target, u);
    // Guarantee camera always maintains safe clearance above rugged alpine terrain & cliff outcrops!
    let ground_y = kovir_height(eye.x, eye.z).max(0.0);
    eye.y = eye.y.max(ground_y + 15.0);
    (eye.as_dvec3(), target.as_dvec3())
}

/// Helper: insert an entity into the `ChunkBlueprint` owning `pos` (strictly keeping all entities
/// inside their exact spatial chunk so 4-state `Unloaded <-> ProxyOnly <-> LoadedDormant <-> ActiveSim`
/// transitions stay 100% deterministic with zero orphaned entities!).
fn push_bp_detail(
    world_chunk_sz: f32,
    bps: &mut HashMap<IVec3, ChunkBlueprint>,
    desc: EntitySpawnDesc,
) {
    let coord = IVec3::new(
        (desc.world_position.x / world_chunk_sz as f64).floor() as i32,
        0,
        (desc.world_position.z / world_chunk_sz as f64).floor() as i32,
    );
    if coord.x.abs() > 12 || coord.z.abs() > 12 {
        return;
    }
    bps.entry(coord)
        .or_insert_with(|| ChunkBlueprint {
            coord,
            ..Default::default()
        })
        .detail_entities
        .push(desc);
}

fn push_bp_proxy(
    world_chunk_sz: f32,
    bps: &mut HashMap<IVec3, ChunkBlueprint>,
    desc: EntitySpawnDesc,
) {
    let coord = IVec3::new(
        (desc.world_position.x / world_chunk_sz as f64).floor() as i32,
        0,
        (desc.world_position.z / world_chunk_sz as f64).floor() as i32,
    );
    if coord.x.abs() > 12 || coord.z.abs() > 12 {
        return;
    }
    bps.entry(coord)
        .or_insert_with(|| ChunkBlueprint {
            coord,
            ..Default::default()
        })
        .proxy_entities
        .push(desc);
}

/// Push all primitives of a unified glTF model (origin `[0, 0, 0]`, e.g. `dutch_ship_medium`,
/// `namaqualand_cliff_02`, `coastal_cliff_01`, `mountainside`, `wooden_crate_01`, `wooden_lantern_01`)
/// into the owning ChunkBlueprint's detail list (and optionally proxy list).
#[allow(clippy::too_many_arguments)]
fn push_gltf_unified(
    chunk_sz: f32,
    bps: &mut HashMap<IVec3, ChunkBlueprint>,
    gltf: &GltfSceneData,
    label: &str,
    pos: Vec3,
    rot: Quat,
    scale: Vec3,
    bounds_radius: f32,
    tags: EntityTags,
    also_proxy: bool,
) {
    let base_xf = Mat4::from_scale_rotation_translation(scale, rot, pos);
    for inst in &gltf.instances {
        let full = base_xf * inst.transform;
        let (sc, rt, tr) = full.to_scale_rotation_translation();
        let desc = EntitySpawnDesc {
            name: label.into(),
            world_position: tr.as_dvec3(),
            rotation: rt,
            scale: sc,
            bounds_radius,
            tags,
            mesh: inst.mesh.id,
            material: inst.material.id,
            ..Default::default()
        };
        if also_proxy {
            push_bp_proxy(chunk_sz, bps, desc.clone());
        }
        push_bp_detail(chunk_sz, bps, desc);
    }
}

/// Build the complete 3.2 km × 3.2 km Kovir Alpine Valley & Valdrest Port scene!
pub fn build_kovir_scene(
    engine: &mut EngineRuntime,
    assets_root: &Path,
    npc_count: usize,
) -> Result<CitadelLightRig> {
    let reg = Arc::clone(&engine.assets);

    // Configure World Partition streaming radii for a sweeping 3.2 km open alpine valley:
    // - ActiveSim (Physics + UAF + full skeletal forest): 460m
    // - FullDetail (`LoadedDormant`, full `.clod`/photogrammetry/cottages): 660m
    // - ProxyHorizon (`ProxyOnly`, 3D Micro-Voxel Conifer Forest + Low-Poly Terrain + Proxy Citadel): 2,050m
    // - Unloaded outer corners beyond 2,050m stream smoothly in/out as camera traverses 1.4+ km!
    engine.world.config.chunk_size_m = 128.0;
    engine.world.config.active_radius_m = 460.0;
    engine.world.config.prefetch_radius_m = 660.0;
    engine.world.config.proxy_radius_m = 2050.0;
    engine.world.config.ring_hysteresis_m = 32.0;
    engine.render_config.alpine_atmosphere = true;
    engine.render_config.enable_aerial_fog = true;
    engine.render_config.world_surface = GpuWorldSurfaceParams {
        triplanar_scales: [0.055, 0.085, 0.070, 0.050],
        coat_altitude: [45.0, 185.0, 1.0, 1.05],
        coat_tint_rough: [0.92, 0.95, 1.00, 0.34],
        strata_tint_strength: [1.22, 0.50, 0.38, 0.86],
        strata_mask_params: [14.0, 56.0, 0.50, 0.86],
        ground_mask_params: [145.0, 235.0, 0.64, 0.88],
        ground_tint_prop_alt: [0.68, 0.74, 0.62, 2.0],
        weather_and_globals: [0.0, 20.0, 0.0, 1.0 / 60.0],
    };

    let chunk_sz = engine.world.config.chunk_size_m;
    let kovir_root = assets_root.join("kovir");
    let tex_root = kovir_root.join("textures");
    let mod_root = kovir_root.join("models");

    // =========================================================================
    // 1. REAL CC0 1K PBR TEXTURES (Diffuse + NormalGL + ARM) & MATERIALS
    // =========================================================================
    let load_tex = |key: &str, rel: &str, srgb: bool| {
        load_image_texture(&reg, key, &tex_root.join(rel), srgb).ok()
    };

    let t_cliff_diff = load_tex("kovir::cliff_diff", "cliff_side/diffuse.jpg", true);
    let t_cliff_nor = load_tex("kovir::cliff_nor", "cliff_side/nor_gl.jpg", false);
    let t_cliff_arm = load_tex("kovir::cliff_arm", "cliff_side/arm.jpg", false);
    let t_snow_diff = load_tex("kovir::snow_diff", "snow_02/diffuse.jpg", true);
    let t_red_diff = load_tex("kovir::red_diff", "terrain_red_01/diffuse.jpg", true);
    let t_forest_diff = load_tex("kovir::forest_diff", "forest_ground_04/diffuse.jpg", true);
    let t_roof_diff = load_tex("kovir::roof_diff", "roof_slates_02/diffuse.jpg", true);
    let t_roof_nor = load_tex("kovir::roof_nor", "roof_slates_02/nor_gl.jpg", false);
    let t_blocks_diff = load_tex("kovir::blocks_diff", "medieval_blocks_05/diffuse.jpg", true);
    let t_blocks_nor = load_tex("kovir::blocks_nor", "medieval_blocks_05/nor_gl.jpg", false);
    let t_planks_diff = load_tex("kovir::planks_diff", "weathered_brown_planks/diffuse.jpg", true);
    let t_planks_nor = load_tex("kovir::planks_nor", "weathered_brown_planks/nor_gl.jpg", false);

    // Tri-Planar 4-Layer Terrain Material (Basalt + Crimson Ironstone Strata + Snow Coat + Forest Floor)
    let mat_alpine_terrain = reg.insert_named(
        "kovir::mat_terrain",
        MaterialAsset {
            name: "Kovir Tri-Planar Alpine Terrain".into(),
            shading: ShadingModel::Terrain,
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 0.02,
            roughness: 0.86,
            flags: MaterialFlags::TRIPLANAR_LAYERS,
            albedo_tex: t_cliff_diff,
            normal_tex: t_cliff_nor,
            orm_tex: t_cliff_arm,
            detail_tex_a: t_snow_diff,
            detail_tex_b: t_red_diff,
            detail_tex_c: t_forest_diff,
            ..Default::default()
        },
    );
    let mat_glacial_water = reg.insert_named(
        "kovir::mat_water",
        MaterialAsset {
            name: "Kovir Glacial Fjord Water".into(),
            shading: ShadingModel::Water,
            base_color: [0.025, 0.115, 0.165, 1.0],
            metallic: 0.04,
            roughness: 0.07,
            water_foam_color: [0.58, 0.70, 0.78],
            water_foam_strength: 0.28,
            water_wave_params: [1.0, 1.0, 0.0, 0.0],
            ..Default::default()
        },
    );
    let mat_medieval_stone = reg.insert_named(
        "kovir::mat_stone",
        MaterialAsset {
            name: "Valdrest Medieval Stone".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.88, 0.87, 0.85, 1.0],
            metallic: 0.02,
            roughness: 0.78,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: t_blocks_diff,
            normal_tex: t_blocks_nor,
            ..Default::default()
        },
    );
    let mat_nordic_timber = reg.insert_named(
        "kovir::mat_timber",
        MaterialAsset {
            name: "Valdrest Weathered Timber".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.76, 0.68, 0.58, 1.0],
            metallic: 0.0,
            roughness: 0.82,
            albedo_tex: t_planks_diff,
            normal_tex: t_planks_nor,
            ..Default::default()
        },
    );
    let mat_slate_roof = reg.insert_named(
        "kovir::mat_roof",
        MaterialAsset {
            name: "Valdrest Snow-Dusted Slate Roof".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.68, 0.72, 0.78, 1.0],
            metallic: 0.05,
            roughness: 0.62,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: t_roof_diff,
            normal_tex: t_roof_nor,
            ..Default::default()
        },
    );
    let mat_hearth_window = reg.insert_named(
        "kovir::mat_window",
        MaterialAsset {
            name: "Valdrest Warm Hearth Window".into(),
            shading: ShadingModel::Emitter,
            base_color: [1.0, 0.74, 0.34, 1.0],
            emissive: [9.0, 5.0, 1.45],
            ..Default::default()
        },
    );
    let mat_fire_ember = reg.insert_named(
        "kovir::mat_fire",
        MaterialAsset {
            name: "Harbor Fire Pit Embers".into(),
            shading: ShadingModel::Emitter,
            base_color: [1.0, 0.46, 0.12, 1.0],
            emissive: [14.4, 5.8, 1.12],
            ..Default::default()
        },
    );
    let mat_pine_bark = reg.insert_named(
        "kovir::mat_pine_bark",
        MaterialAsset {
            name: "Kovir Conifer Bark".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.24, 0.16, 0.11, 1.0],
            roughness: 0.90,
            ..Default::default()
        },
    );
    let mat_pine_needle = reg.insert_named(
        "kovir::mat_pine_needle",
        MaterialAsset {
            name: "Kovir Evergreen Conifer Needles".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.09, 0.22, 0.08, 1.0],
            roughness: 0.76,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let mat_fern = reg.insert_named(
        "kovir::mat_fern",
        MaterialAsset {
            name: "Alpine Forest Fern".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.16, 0.31, 0.11, 1.0],
            roughness: 0.68,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    // Distant 3D Micro-Voxel Conifer Material for `.clod` Ancient Imperial Pine accent proxies
    let mat_voxel_pine = reg.insert_named(
        "kovir::mat_voxel_pine",
        MaterialAsset {
            name: "Kovir 3D Micro-Voxel Pine".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.10, 0.23, 0.09, 1.0],
            roughness: 0.76,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.15, 0.10, 0.065],
            vertex_palette_tip: [0.55, 0.63, 0.71],
            vertex_palette_tip_blend: 0.48,
            vertex_palette_variation: 0.28,
            ..Default::default()
        },
    );

    // Local `.clod` boulder_01 & tree_stump_01 PBR materials (Diffuse + NormalGL + ARM)
    let mat_boulder_clod = reg.insert_named(
        "kovir::mat_boulder_clod",
        MaterialAsset {
            name: "Photoscanned Granite Boulder".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.85, 0.84, 0.82, 1.0],
            roughness: 0.85,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: load_image_texture(
                &reg,
                "kovir::boulder_diff",
                &assets_root.join("environments/boulder_01/textures/boulder_01_diff_1k.jpg"),
                true,
            )
            .ok(),
            normal_tex: load_image_texture(
                &reg,
                "kovir::boulder_nor",
                &assets_root.join("environments/boulder_01/textures/boulder_01_nor_gl_1k.jpg"),
                false,
            )
            .ok(),
            orm_tex: load_image_texture(
                &reg,
                "kovir::boulder_arm",
                &assets_root.join("environments/boulder_01/textures/boulder_01_arm_1k.jpg"),
                false,
            )
            .ok(),
            ..Default::default()
        },
    );
    let mat_stump_clod = reg.insert_named(
        "kovir::mat_stump_clod",
        MaterialAsset {
            name: "Photoscanned Alpine Tree Stump".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.82, 0.78, 0.74, 1.0],
            roughness: 0.88,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: load_image_texture(
                &reg,
                "kovir::stump_diff",
                &assets_root.join("environments/tree_stump_01/textures/tree_stump_01_diff_1k.jpg"),
                true,
            )
            .ok(),
            normal_tex: load_image_texture(
                &reg,
                "kovir::stump_nor",
                &assets_root.join("environments/tree_stump_01/textures/tree_stump_01_nor_gl_1k.jpg"),
                false,
            )
            .ok(),
            orm_tex: load_image_texture(
                &reg,
                "kovir::stump_arm",
                &assets_root.join("environments/tree_stump_01/textures/tree_stump_01_arm_1k.jpg"),
                false,
            )
            .ok(),
            ..Default::default()
        },
    );

    // =========================================================================
    // 2. LOAD `.clod` V2 VIRTUAL ASSETS + ALL 14 POLY HAVEN CC0 PHOTOGRAMMETRY glTFs
    // =========================================================================
    let mut load_clod_raw = |rel: &str, unit_id: u32| -> Result<MeshAsset> {
        let arc = load_clod_v2(&assets_root.join(rel))?;
        if let Some(ref pages) = arc.mesh.pages_path {
            engine
                .render_thread
                .register_virtual_package(unit_id, pages.clone());
            engine.registered_virtual_units.push(unit_id);
        }
        Ok(arc.mesh)
    };

    // Procedural foliage materials used by UE5-PCG rocky-ridge botanical conifers & Nanite Assembly hero showcase trees
    let mat_spruce_emerald = reg.insert_named(
        "kovir::mat_spruce_emerald",
        MaterialAsset {
            name: "Kovir Dark Emerald Skeletal Spruce".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.065, 0.175, 0.060, 1.0],
            roughness: 0.78,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.15, 0.10, 0.065],
            vertex_palette_tip: [0.55, 0.63, 0.71],
            vertex_palette_tip_blend: 0.48,
            vertex_palette_variation: 0.28,
            ..Default::default()
        },
    );
    let mat_spruce_olive = reg.insert_named(
        "kovir::mat_spruce_olive",
        MaterialAsset {
            name: "Kovir Olive Skeletal Alpine Fir".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.115, 0.225, 0.068, 1.0],
            roughness: 0.74,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.15, 0.10, 0.065],
            vertex_palette_tip: [0.55, 0.63, 0.71],
            vertex_palette_tip_blend: 0.48,
            vertex_palette_variation: 0.28,
            ..Default::default()
        },
    );
    let mat_voxel_spruce = reg.insert_named(
        "kovir::mat_voxel_spruce",
        MaterialAsset {
            name: "Kovir 3D Micro-Voxel Spruce Grove".into(),
            shading: ShadingModel::Foliage,
            base_color: [0.075, 0.185, 0.065, 1.0],
            roughness: 0.78,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::VERTEX_PALETTE,
            vertex_palette_secondary: [0.15, 0.10, 0.065],
            vertex_palette_tip: [0.55, 0.63, 0.71],
            vertex_palette_tip_blend: 0.48,
            vertex_palette_variation: 0.28,
            ..Default::default()
        },
    );

    // =========================================================================
    // 2B. HIGH-PRECISION `engine-procgen` BOTANICAL 3D TREES, 3D VORONOI CLIFFS & `.pages` BAKER!
    //     UE5.6/5.7-style zero-alpha-card botanical fronds + 4-bone skeletal rigging + 3D Voronoi
    //     brittle-fractured Crimson Ironstone & Basalt Crags + Morton Meshlets + 64 KiB `.pages`!
    // =========================================================================
    let mut r_spruce = FoliageRecipe::alpine_spruce("kovir_proc_spruce", 18.0, 0x51a7_3001);
    r_spruce.whorl_count = 10;
    r_spruce.branches_per_whorl = 5;
    r_spruce.shoots_per_branch = 4;
    let proc_spruce = generate_high_precision_tree(&r_spruce);

    let mut r_pine = FoliageRecipe::scots_pine("kovir_proc_pine", 15.5, 0x51a7_3002);
    r_pine.whorl_count = 8;
    r_pine.branches_per_whorl = 5;
    r_pine.shoots_per_branch = 4;
    let proc_pine = generate_high_precision_tree(&r_pine);

    let mut r_fir = FoliageRecipe::subalpine_fir("kovir_proc_fir", 16.5, 0x51a7_3003);
    r_fir.whorl_count = 11;
    r_fir.branches_per_whorl = 4;
    r_fir.shoots_per_branch = 3;
    let proc_fir = generate_high_precision_tree(&r_fir);

    // UE 5.7 Nanite Assembly Hero Conifer: 1 trunk + 3 reusable 3D branch cluster parts micro-instanced
    // via golden-angle phyllotaxis with skeletal bone bindings (> 6x unique geometry compression!).
    let mut r_asm = FoliageRecipe::alpine_spruce("kovir_nanite_asm_spruce", 19.5, 0x51a7_A531);
    r_asm.whorl_count = 11;
    r_asm.branches_per_whorl = 5;
    let hero_asm_gen = generate_conifer_assembly(&r_asm);
    let mut hero_asm_parts: Vec<NaniteAssemblyPart> = Vec::with_capacity(hero_asm_gen.part_meshes.len());
    for (pi, part_mesh) in hero_asm_gen.part_meshes.into_iter().enumerate() {
        let part_name = part_mesh.name.clone();
        let tri_cnt = (part_mesh.indices.len() / 3) as u32;
        let mh = reg.insert_named(&format!("kovir::nanite_asm_part_{pi}"), part_mesh);
        hero_asm_parts.push(NaniteAssemblyPart {
            name: part_name,
            mesh: mh,
            material: if pi == 0 { mat_spruce_olive } else { mat_spruce_emerald },
            is_foliage: true,
            triangle_count: tri_cnt,
        });
    }
    let hero_asm_asset = reg.insert_named(
        "kovir::nanite_assembly_spruce",
        NaniteAssemblyAsset {
            name: hero_asm_gen.name,
            parts: hero_asm_parts,
            placements: hero_asm_gen.placements,
            bounds_radius: hero_asm_gen.bounds_radius,
        },
    );

    let proc_crimson_crag = generate_high_precision_rock(&GeologyRecipe::crimson_ironstone_cliff(
        "kovir_voronoi_crimson_crag",
        [15.0, 22.0, 13.0],
        0x9910_0001,
    ));
    let proc_basalt_crag = generate_high_precision_rock(&GeologyRecipe::dark_basalt_crag(
        "kovir_voronoi_basalt_crag",
        [12.0, 18.0, 11.0],
        0x9910_0002,
    ));
    let proc_granite_boulder = generate_high_precision_rock(&GeologyRecipe::granite_boulder(
        "kovir_voronoi_granite_boulder",
        2.4,
        0x9910_0003,
    ));

    // Persist Unified Tri+SGGX Voxel DAG 64 KiB `.pages` into `assets/baked_dag/` (built once offline;
    // zero runtime re-baking on subsequent launches!) and register with `GpuVirtualPageStreamer`.
    let baked_dag_dir = assets_root.join("baked_dag");
    let _ = std::fs::create_dir_all(&baked_dag_dir);
    let mut proc_virtual_pkgs: Vec<(u32, std::path::PathBuf)> = Vec::new();
    let tree_pages = baked_dag_dir.join("proc_spruce.pages");
    let tree_index = baked_dag_dir.join("proc_spruce.index");
    if tree_pages.exists() && tree_index.exists() {
        proc_virtual_pkgs.push((10, tree_pages));
    } else if let Some(baked_tree) =
        bake_cluster_lod_and_voxels(&proc_spruce.unified_mesh, true, Some(&baked_dag_dir))
        && write_virtual_pages_package(&baked_tree, &tree_pages, &tree_index).is_ok()
    {
        proc_virtual_pkgs.push((10, tree_pages));
    }
    let crag_pages = baked_dag_dir.join("proc_crimson_crag.pages");
    let crag_index = baked_dag_dir.join("proc_crimson_crag.index");
    if crag_pages.exists() && crag_index.exists() {
        proc_virtual_pkgs.push((11, crag_pages));
    } else if let Some(baked_crag) =
        bake_cluster_lod_and_voxels(&proc_crimson_crag.mesh, false, Some(&baked_dag_dir))
        && write_virtual_pages_package(&baked_crag, &crag_pages, &crag_index).is_ok()
    {
        proc_virtual_pkgs.push((11, crag_pages));
    }

    let proc_tree_meshes = [
        reg.insert_named("kovir::proc_spruce", proc_spruce.unified_mesh),
        reg.insert_named("kovir::proc_pine", proc_pine.unified_mesh),
        reg.insert_named("kovir::proc_fir", proc_fir.unified_mesh),
    ];

    let t_vcrim_alb = reg.insert_named("kovir::vcrim_alb", proc_crimson_crag.albedo_tex);
    let t_vcrim_nor = reg.insert_named("kovir::vcrim_nor", proc_crimson_crag.normal_tex);
    let t_vcrim_orm = reg.insert_named("kovir::vcrim_orm", proc_crimson_crag.orm_tex);
    let mat_voronoi_crimson = reg.insert_named(
        "kovir::mat_voronoi_crimson",
        MaterialAsset {
            name: "Voronoi Crimson Ironstone Crag".into(),
            shading: ShadingModel::Pbr,
            base_color: [1.05, 0.88, 0.85, 1.0],
            roughness: 0.82,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: Some(t_vcrim_alb),
            normal_tex: Some(t_vcrim_nor),
            orm_tex: Some(t_vcrim_orm),
            ..Default::default()
        },
    );
    let t_vbas_alb = reg.insert_named("kovir::vbas_alb", proc_basalt_crag.albedo_tex);
    let t_vbas_nor = reg.insert_named("kovir::vbas_nor", proc_basalt_crag.normal_tex);
    let t_vbas_orm = reg.insert_named("kovir::vbas_orm", proc_basalt_crag.orm_tex);
    let mat_voronoi_basalt = reg.insert_named(
        "kovir::mat_voronoi_basalt",
        MaterialAsset {
            name: "Voronoi Dark Alpine Basalt Crag".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.82, 0.85, 0.90, 1.0],
            roughness: 0.85,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: Some(t_vbas_alb),
            normal_tex: Some(t_vbas_nor),
            orm_tex: Some(t_vbas_orm),
            ..Default::default()
        },
    );
    let t_vgran_alb = reg.insert_named("kovir::vgran_alb", proc_granite_boulder.albedo_tex);
    let t_vgran_nor = reg.insert_named("kovir::vgran_nor", proc_granite_boulder.normal_tex);
    let t_vgran_orm = reg.insert_named("kovir::vgran_orm", proc_granite_boulder.orm_tex);
    let mat_voronoi_granite = reg.insert_named(
        "kovir::mat_voronoi_granite",
        MaterialAsset {
            name: "Voronoi Alpine Granite Talus".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.86, 0.86, 0.88, 1.0],
            roughness: 0.84,
            flags: MaterialFlags::TOP_COAT,
            albedo_tex: Some(t_vgran_alb),
            normal_tex: Some(t_vgran_nor),
            orm_tex: Some(t_vgran_orm),
            ..Default::default()
        },
    );
    let m_voronoi_crimson = reg.insert_named("kovir::m_voronoi_crimson", proc_crimson_crag.mesh);
    let m_voronoi_basalt = reg.insert_named("kovir::m_voronoi_basalt", proc_basalt_crag.mesh);
    let m_voronoi_granite = reg.insert_named("kovir::m_voronoi_granite", proc_granite_boulder.mesh);

    // Skeletal 4-Bone `.clod` v2 Imperial Pine (accent ancient pines) + Blossom Fern + Boulder + Tree Stump!
    let mut pine_wood_m = load_clod_raw("citadel/imperial_pine_wood.clod", 1)?;
    let mut pine_leaf_m = load_clod_raw("citadel/imperial_pine_canopy.clod", 2)?;
    let (p_miny, p_maxy, p_maxr) = [&pine_wood_m, &pine_leaf_m]
        .iter()
        .flat_map(|m| m.positions.iter())
        .fold((f32::INFINITY, f32::NEG_INFINITY, 0.05f32), |acc, p| {
            (acc.0.min(p[1]), acc.1.max(p[1]), acc.2.max(p[0].hypot(p[2])))
        });
    skin_foliage_mesh_in_bounds(&mut pine_wood_m, p_miny, p_maxy, p_maxr);
    skin_foliage_mesh_in_bounds(&mut pine_leaf_m, p_miny, p_maxy, p_maxr);
    let m_pine_unified = reg.insert_named(
        "kovir::pine_unified",
        merge_foliage_wood_canopy("kovir_pine_unified", &[&pine_wood_m], &[&pine_leaf_m], 0.22),
    );
    let m_pine_wood = reg.insert_named("kovir::pine_wood", pine_wood_m);
    let m_pine_leaf = reg.insert_named("kovir::pine_leaf", pine_leaf_m);

    let mut fern_m = load_clod_raw("citadel/blossom_fern.clod", 3)?;
    skin_foliage_mesh(&mut fern_m);
    let m_fern = reg.insert_named("kovir::fern", fern_m);

    let m_boulder_clod = reg.insert_named(
        "kovir::boulder_clod",
        load_clod_raw("environments/boulder_01/boulder_01.clod", 4)?,
    );
    let m_stump_clod = reg.insert_named(
        "kovir::stump_clod",
        load_clod_raw("environments/tree_stump_01/tree_stump_01.clod", 5)?,
    );
    drop(load_clod_raw);
    for (uid, ppath) in proc_virtual_pkgs {
        engine.render_thread.register_virtual_package(uid, ppath);
        engine.registered_virtual_units.push(uid);
    }

    // Load 3 Poly Haven CC0 High-Precision Photogrammetry 3D Conifer Kits (9 distinct species/variants:
    // 122k–685k 100%-opaque 3D needle triangles each! Zero alpha cutout cards, per-variant 12-bone
    // Nanite Skinning wind rigging, and Unified Tri+SGGX Voxel Cluster DAGs for seamless ProxyOnly LOD!):
    //   1. `fir_sapling_medium` (`_a`: 685k tris / 8.74m, `_b`: 421k tris / 7.68m, `_c`: 428k tris / 5.75m)
    //   2. `pine_sapling_small` (`_a`: 142k tris / 1.28m, `_b`: 122k tris / 1.05m, `_c`: 133k tris / 0.96m)
    //   3. `fir_sapling`        (`_a`: 157k tris / 1.29m, `_b`: 151k tris / 1.08m, `_c`: 125k tris / 0.74m)
    struct PhotoConiferKit {
        hero_prims: Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>,
        valley_prims: Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>,
        proxy_crown: (AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>),
        norm_scale: f32,
        local_radius: f32,
    }
    let collect_conifer_variants = |scene: &GltfSceneData,
                                    norm_scales: [f32; 3],
                                    local_radii: [f32; 3]|
     -> Vec<PhotoConiferKit> {
        let mut grouped: [Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>; 3] =
            [Vec::new(), Vec::new(), Vec::new()];
        for inst in &scene.instances {
            let slot = if inst.name.contains("_a") {
                0
            } else if inst.name.contains("_b") {
                1
            } else {
                2
            };
            grouped[slot].push((inst.mesh, inst.material));
        }
        let mut out = Vec::with_capacity(3);
        for (slot, prims) in grouped.into_iter().enumerate() {
            if prims.is_empty() {
                continue;
            }
            // In all 3 Poly Haven conifer kits: `prim[0]` = bark/branches, `prim[1]` = dense 3D needles/twigs,
            // optional `prim[2]` = dead branches. Keep `(branches + needles)` in valley and all prims on hero trees!
            let valley_prims = if prims.len() >= 2 {
                prims[..2].to_vec()
            } else {
                prims.clone()
            };
            let proxy_crown = prims.get(1).copied().unwrap_or(prims[0]);
            out.push(PhotoConiferKit {
                hero_prims: prims,
                valley_prims,
                proxy_crown,
                norm_scale: norm_scales[slot],
                local_radius: local_radii[slot],
            });
        }
        out
    };

    let fir_med_gltf = load_gltf_scene_with_options(
        &reg,
        "kovir::fir_sapling_medium",
        &mod_root.join("fir_sapling_medium/fir_sapling_medium_1k.gltf"),
        ShadingModel::Foliage,
        true,
        MaterialFlags::TOP_COAT,
    )?;
    let pine_sm_gltf = load_gltf_scene_with_options(
        &reg,
        "kovir::pine_sapling_small",
        &mod_root.join("pine_sapling_small/pine_sapling_small_1k.gltf"),
        ShadingModel::Foliage,
        true,
        MaterialFlags::TOP_COAT,
    )?;
    let fir_gltf = load_gltf_scene_with_options(
        &reg,
        "kovir::fir_sapling",
        &mod_root.join("fir_sapling/fir_sapling_1k.gltf"),
        ShadingModel::Foliage,
        true,
        MaterialFlags::TOP_COAT,
    )?;

    let mut photo_conifers: Vec<PhotoConiferKit> = Vec::with_capacity(9);
    photo_conifers.extend(collect_conifer_variants(
        &fir_med_gltf,
        [2.28, 2.48, 2.90],
        [5.4, 4.7, 4.1],
    ));
    photo_conifers.extend(collect_conifer_variants(
        &pine_sm_gltf,
        [13.8, 15.8, 17.0],
        [0.86, 0.82, 0.80],
    ));
    photo_conifers.extend(collect_conifer_variants(
        &fir_gltf,
        [14.2, 16.2, 20.2],
        [0.86, 0.82, 0.78],
    ));
    // Weighted valley species mix: 50% towering 420k–685k `fir_sapling_medium`, 25% `pine_sapling_small`, 25% `fir_sapling`!
    let valley_species_lut: [usize; 12] = [0, 1, 2, 0, 1, 2, 3, 4, 5, 6, 7, 8];

    // Photoscanned Cliffs, Mountains & Rocks (with `MaterialFlags::TOP_COAT` for generic world coat deposition!)
    let g_cliff_red1 = load_gltf_scene_with_options(
        &reg,
        "kovir::cliff_red1",
        &mod_root.join("namaqualand_cliff_01/namaqualand_cliff_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;
    let g_cliff_red2 = load_gltf_scene_with_options(
        &reg,
        "kovir::cliff_red2",
        &mod_root.join("namaqualand_cliff_02/namaqualand_cliff_02_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;
    let g_mountainside = load_gltf_scene_with_options(
        &reg,
        "kovir::mountainside",
        &mod_root.join("mountainside/mountainside_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;
    let g_rock_face = load_gltf_scene_with_options(
        &reg,
        "kovir::rock_face",
        &mod_root.join("rock_face_01/rock_face_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;
    let g_rock_moss = load_gltf_scene_with_options(
        &reg,
        "kovir::rock_moss",
        &mod_root.join("rock_moss_set_01/rock_moss_set_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;

    // Medieval Port Town, Harbor, Fortress & Sailing Ship Photogrammetry Kits
    let g_fort = load_gltf_scene_with_options(
        &reg,
        "kovir::fort",
        &mod_root.join("modular_fort_01/modular_fort_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;
    let g_pier = load_gltf_scene_with_options(
        &reg,
        "kovir::pier",
        &mod_root.join("modular_wooden_pier/modular_wooden_pier_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::TOP_COAT,
    )?;
    let g_ship = load_gltf_scene_with_options(
        &reg,
        "kovir::ship",
        &mod_root.join("dutch_ship_medium/dutch_ship_medium_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::NONE,
    )?;
    let g_barrels = load_gltf_scene_with_options(
        &reg,
        "kovir::barrels",
        &mod_root.join("wooden_barrels_01/wooden_barrels_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::NONE,
    )?;
    let g_crate = load_gltf_scene_with_options(
        &reg,
        "kovir::crate",
        &mod_root.join("wooden_crate_01/wooden_crate_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::NONE,
    )?;
    let g_lantern = load_gltf_scene_with_options(
        &reg,
        "kovir::lantern",
        &mod_root.join("wooden_lantern_01/wooden_lantern_01_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::NONE,
    )?;
    let g_fire_pit = load_gltf_scene_with_options(
        &reg,
        "kovir::fire_pit",
        &mod_root.join("stone_fire_pit/stone_fire_pit_1k.gltf"),
        ShadingModel::Pbr,
        false,
        MaterialFlags::NONE,
    )?;

    // Extract named modular kit parts (centered at local origin by ignoring showcase layout offsets!)
    let find_parts = |scene: &GltfSceneData, needle: &str| -> Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)> {
        scene
            .instances
            .iter()
            .filter(|i| i.name.contains(needle))
            .map(|i| (i.mesh, i.material))
            .collect()
    };
    let fort_tower = find_parts(&g_fort, "tower_round");
    let fort_wall_thick = find_parts(&g_fort, "wall_thick_straight_01");
    let fort_wall_thin = find_parts(&g_fort, "wall_thin_straight_01");
    let fort_gate = find_parts(&g_fort, "wall_thin_gate_01");
    let pier_sec1 = find_parts(&g_pier, "section_01");
    let pier_sec2 = find_parts(&g_pier, "section_02");
    let pier_sec3 = find_parts(&g_pier, "section_03");
    let intact_barrels: Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)> = g_barrels
        .instances
        .iter()
        .filter(|i| i.name.contains("barrel01") || i.name.contains("barrel02"))
        .map(|i| (i.mesh, i.material))
        .collect();
    let moss_rocks: Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)> = g_rock_moss
        .instances
        .iter()
        .map(|i| (i.mesh, i.material))
        .collect();

    // Sculpted Nordic Architecture Kits (3 Cottage variants + Arched Stone Bridge + HLOD Proxies!)
    let cot_sm = build_nordic_cottage("kovir_cot_sm", 6.2, 8.8, 4.0, 4.2);
    let cot_tall = build_nordic_cottage("kovir_cot_tall", 7.4, 10.6, 5.4, 5.2);
    let cot_hall = build_nordic_cottage("kovir_cot_hall", 9.6, 15.8, 5.0, 5.4);
    let cot_kits: [(AssetHandle<MeshAsset>, AssetHandle<MeshAsset>, AssetHandle<MeshAsset>, AssetHandle<MeshAsset>, AssetHandle<MeshAsset>); 3] = [
        (
            reg.insert_named("kovir::cot_sm_st", cot_sm.stone),
            reg.insert_named("kovir::cot_sm_tm", cot_sm.timber),
            reg.insert_named("kovir::cot_sm_rf", cot_sm.roof),
            reg.insert_named("kovir::cot_sm_wn", cot_sm.windows),
            reg.insert_named("kovir::cot_sm_px", build_proxy_cottage_mesh("cot_sm_px", 6.2, 8.8, 4.0, 4.2)),
        ),
        (
            reg.insert_named("kovir::cot_tl_st", cot_tall.stone),
            reg.insert_named("kovir::cot_tl_tm", cot_tall.timber),
            reg.insert_named("kovir::cot_tl_rf", cot_tall.roof),
            reg.insert_named("kovir::cot_tl_wn", cot_tall.windows),
            reg.insert_named("kovir::cot_tl_px", build_proxy_cottage_mesh("cot_tl_px", 7.4, 10.6, 5.4, 5.2)),
        ),
        (
            reg.insert_named("kovir::cot_hl_st", cot_hall.stone),
            reg.insert_named("kovir::cot_hl_tm", cot_hall.timber),
            reg.insert_named("kovir::cot_hl_rf", cot_hall.roof),
            reg.insert_named("kovir::cot_hl_wn", cot_hall.windows),
            reg.insert_named("kovir::cot_hl_px", build_proxy_cottage_mesh("cot_hl_px", 9.6, 15.8, 5.0, 5.4)),
        ),
    ];
    let m_stone_bridge = reg.insert_named(
        "kovir::stone_bridge",
        build_stone_bridge_mesh("kovir_stone_bridge", 104.0, 9.6, 5),
    );
    let m_proxy_fortress = reg.insert_named(
        "kovir::proxy_fortress",
        build_proxy_fortress_mesh("kovir_proxy_fortress"),
    );
    let m_cube = reg.insert_named("kovir::cube", primitives::unit_cube());
    let m_sphere = reg.insert_named("kovir::sphere", primitives::uv_sphere(18, 12));

    let static_tags = EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::SPATIALLY_LOADED;
    let foliage_tags = EntityTags::VISIBLE
        | EntityTags::CAST_SHADOW
        | EntityTags::CLUSTER_LOD
        | EntityTags::WIND_ANIMATED
        | EntityTags::SPATIALLY_LOADED;
    let voxel_tags = EntityTags::VISIBLE
        | EntityTags::CAST_SHADOW
        | EntityTags::CLUSTER_LOD
        | EntityTags::VOXEL_FOLIAGE
        | EntityTags::WIND_ANIMATED
        | EntityTags::HLOD_PROXY
        | EntityTags::SPATIALLY_LOADED;

    // =========================================================================
    // 3. PERSISTENT GLACIAL FJORD & RIVER WATER SURFACE (3.4 km × 3.4 km at y = 0.0)
    // =========================================================================
    engine.world.spawn(EntitySpawnDesc {
        name: "Kovir Glacial River & Fjord Water".into(),
        world_position: DVec3::new(0.0, -0.5, 0.0),
        scale: Vec3::new(3400.0, 1.0, 3400.0),
        bounds_radius: 2500.0,
        tags: EntityTags::VISIBLE | EntityTags::PERSISTENT,
        mesh: m_cube.id,
        material: mat_glacial_water.id,
        ..Default::default()
    })?;

    // =========================================================================
    // 4. 625 STREAMED SPATIAL CHUNKS (25 × 25 = 3.2 km × 3.2 km):
    //    Terrain (`17×17` FullDetail vs `9×9` ProxyOnly w/ Skirts) + Dense Conifer Forests
    //    (Skeletal Near/Mid `.clod` Pines + 3D Micro-Voxel Far Forests!)
    // =========================================================================
    let mut bps: HashMap<IVec3, ChunkBlueprint> = HashMap::with_capacity(625);
    let mut rng = Lcg::new(0x4b0f_7e3a_9c12_55d1);

    for gz in -12i32..=12 {
        for gx in -12i32..=12 {
            let coord = IVec3::new(gx, 0, gz);
            let origin = engine.world.chunk_origin(coord);
            let ox = origin.x as f32;
            let oz = origin.z as f32;
            let cx = ox + chunk_sz * 0.5;
            let cz = oz + chunk_sz * 0.5;

            // Detail terrain chunk (`17×17` = 8m resolution) & Proxy terrain chunk (`9×9` = 16m resolution), both with 14m anti-crack skirts!
            let m_terr_hi = reg.insert_named(
                &format!("kovir::terr_hi_{gx}_{gz}"),
                build_kovir_terrain_chunk(&format!("terr_hi_{gx}_{gz}"), ox, oz, chunk_sz, 16, 14.0),
            );
            let m_terr_lo = reg.insert_named(
                &format!("kovir::terr_lo_{gx}_{gz}"),
                build_kovir_terrain_chunk(&format!("terr_lo_{gx}_{gz}"), ox, oz, chunk_sz, 8, 14.0),
            );

            let bp = bps.entry(coord).or_insert_with(|| ChunkBlueprint {
                coord,
                ..Default::default()
            });
            let center_y = kovir_height(cx, cz);
            bp.detail_entities.push(EntitySpawnDesc {
                name: format!("Kovir Terrain Hi ({gx},{gz})"),
                world_position: DVec3::new(cx as f64, 0.0, cz as f64),
                bounds_radius: 185.0 + center_y.abs() * 0.45,
                tags: static_tags,
                mesh: m_terr_hi.id,
                material: mat_alpine_terrain.id,
                ..Default::default()
            });
            bp.proxy_entities.push(EntitySpawnDesc {
                name: format!("Kovir Terrain Lo ({gx},{gz})"),
                world_position: DVec3::new(cx as f64, 0.0, cz as f64),
                bounds_radius: 185.0 + center_y.abs() * 0.45,
                tags: static_tags | EntityTags::HLOD_PROXY,
                mesh: m_terr_lo.id,
                material: mat_alpine_terrain.id,
                ..Default::default()
            });

            // HIGH-PRECISION Photogrammetry Conifer Forest Blanket across the entire 3.2 km valley!
            // - Near/Mid (`detail_entities`): up to 260 interlocking 12-bone Nanite-Skinned Poly Haven CC0
            //   photogrammetry conifers per 128m chunk (122k–685k 3D needle tris each -> billions of source tris!)
            // - Far (`proxy_entities`): up to 130 matching Unified DAG Root SGGX Voxel Conifers per chunk
            //   using the EXACT same photogrammetry crown assets & 1K PBR needle textures for pop-free transitions!
            let is_core_valley = gx.abs() <= 5 && gz.abs() <= 5;
            let is_mid_valley = gx.abs() <= 8 && gz.abs() <= 8;
            let detail_attempts = if is_core_valley {
                310
            } else if is_mid_valley {
                175
            } else {
                84
            };
            let proxy_attempts = if is_core_valley {
                145
            } else if is_mid_valley {
                100
            } else {
                60
            };

            // Jittered stratified grid inside each 128m chunk for ultra-even continuous canopy coverage!
            let grid_side = ((detail_attempts as f32).sqrt().ceil() as usize).max(4);
            let cell_w = (chunk_sz - 3.0) / grid_side as f32;
            let mut placed_proxy = 0usize;

            for k in 0..detail_attempts {
                let gx_i = k % grid_side;
                let gz_i = (k / grid_side) % grid_side;
                let tx = ox + 1.5 + (gx_i as f32 + rng.range(0.08, 0.92)) * cell_w;
                let tz = oz + 1.5 + (gz_i as f32 + rng.range(0.08, 0.92)) * cell_w;
                let ty = kovir_height(tx, tz);
                // Organic wavy alpine treeline (conifer fingers climbing sheltered snowy gullies up to 168m!)
                let treeline_y = 122.0 + 48.0 * fbm2(tx * 0.0065, tz * 0.0065, 3);
                if ty < 2.2 || ty > treeline_y {
                    continue;
                }
                if river_signed_dist(tx, tz) < 2.5
                    || valdrest_town_blend(tx, tz) > 0.34
                    || peninsula_fort_blend(tx, tz) > 0.72
                {
                    continue;
                }
                // Keep Valdrest Keep immediate footprint (`76, -68`) and Peninsula Citadel inner court clear
                if (tx - 78.0).hypot(tz + 68.0) < 20.0 || (tx + 455.0).hypot(tz + 490.0) < 32.0 {
                    continue;
                }
                // Keep camera overlook eye spot `(198, *, 276)` & fly-through descent `(82, 102)` clear right around lens
                if (tx - 198.0).hypot(tz - 276.0) < 15.0 || (tx - 82.0).hypot(tz - 102.0) < 13.0 {
                    continue;
                }
                // Keep bridge approaches clear around `z = -128`
                if (tz + 128.0).abs() < 13.0 && (tx - river_center_x(-128.0)).abs() < 72.0 {
                    continue;
                }
                let n = kovir_normal(tx, tz);
                if n.y < 0.52 {
                    continue; // Exposed sheer dark basalt & crimson ironstone crags!
                }
                let alt_shrink = 1.0 - ((ty - 52.0).max(0.0) / 165.0) * 0.40;
                let sc = rng.range(0.85, 1.62) * alt_shrink;
                let rot = Quat::from_rotation_y(rng.range(0.0, TAU));
                let pos = DVec3::new(tx as f64, (ty - 0.55) as f64, tz as f64);

                // Subtle organic conifer color tint tapestry (deep pine green / sunlit olive / cool blue-spruce!)
                let tint = match (k + (gx * 7 + gz * 13).unsigned_abs() as usize) % 4 {
                    0 => [0.80, 0.92, 0.82, 1.0],
                    1 => [1.14, 1.16, 0.82, 1.0],
                    2 => [0.76, 0.94, 0.96, 1.0],
                    _ => [0.96, 1.02, 0.88, 1.0],
                };

                let species_slot = valley_species_lut
                    [(k + (gx * 5 + gz * 11).unsigned_abs() as usize) % valley_species_lut.len()]
                    % photo_conifers.len();
                let kit = &photo_conifers[species_slot];
                let tree_sc = sc * kit.norm_scale;

                let use_clod_pine = is_core_valley && k % 47 == 0;
                if use_clod_pine {
                    bp.detail_entities.push(EntitySpawnDesc {
                        name: format!("Kovir Ancient Pine Trunk ({gx},{gz})-{k}"),
                        world_position: pos,
                        rotation: rot,
                        scale: Vec3::splat(sc * 1.12),
                        bounds_radius: 9.0 * sc,
                        tags: foliage_tags,
                        mesh: m_pine_wood.id,
                        material: mat_pine_bark.id,
                        ..Default::default()
                    });
                    bp.detail_entities.push(EntitySpawnDesc {
                        name: format!("Kovir Ancient Pine Crown ({gx},{gz})-{k}"),
                        world_position: pos,
                        rotation: rot,
                        scale: Vec3::splat(sc * 1.12),
                        bounds_radius: 10.5 * sc,
                        tags: foliage_tags,
                        mesh: m_pine_leaf.id,
                        material: mat_pine_needle.id,
                        tint,
                        ..Default::default()
                    });
                } else {
                    // High-precision 12-bone Nanite-Skinned Poly Haven photogrammetry conifer (branches + 3D needles!)
                    for &(mh, mat_h) in &kit.valley_prims {
                        bp.detail_entities.push(EntitySpawnDesc {
                            name: format!("Kovir Photogrammetry Conifer ({gx},{gz})-{k}"),
                            world_position: pos,
                            rotation: rot,
                            scale: Vec3::splat(tree_sc),
                            bounds_radius: kit.local_radius * tree_sc,
                            tags: foliage_tags,
                            mesh: mh.id,
                            material: mat_h.id,
                            tint,
                            ..Default::default()
                        });
                    }
                }

                // Matching Unified DAG Root SGGX Voxel Conifer in `proxy_entities` (exact same photogrammetry
                // 3D crown asset + 1K PBR needle texture -> zero color/silhouette pop at the 660m streaming ring!)
                let proxy_stride = (detail_attempts / proxy_attempts.max(1)).max(1);
                if k % proxy_stride == 0 && placed_proxy < proxy_attempts {
                    placed_proxy += 1;
                    let (vox_mesh, vox_mat, vox_sc, vox_rad) = if placed_proxy % 12 == 0 {
                        (m_pine_unified, mat_voxel_pine, sc * 1.24, 13.5 * sc)
                    } else {
                        (
                            kit.proxy_crown.0,
                            kit.proxy_crown.1,
                            tree_sc * 1.12,
                            kit.local_radius * tree_sc * 1.15,
                        )
                    };
                    bp.proxy_entities.push(EntitySpawnDesc {
                        name: format!("Kovir Photogrammetry SGGX Voxel ({gx},{gz})-{k}"),
                        world_position: pos,
                        rotation: rot,
                        scale: Vec3::splat(vox_sc),
                        bounds_radius: vox_rad,
                        tags: voxel_tags,
                        mesh: vox_mesh.id,
                        material: vox_mat.id,
                        tint,
                        ..Default::default()
                    });
                }

                // Dense skeletal alpine undergrowth ferns & occasional granite boulders / stumps!
                if is_core_valley && k % 4 == 0 {
                    let fx = (tx + rng.range(-3.5, 3.5)).clamp(ox + 2.0, ox + chunk_sz - 2.0);
                    let fz = (tz + rng.range(-3.5, 3.5)).clamp(oz + 2.0, oz + chunk_sz - 2.0);
                    let fy = kovir_height(fx, fz);
                    if fy > 2.4 {
                        bp.detail_entities.push(EntitySpawnDesc {
                            name: format!("Kovir Alpine Fern ({gx},{gz})-{k}"),
                            world_position: DVec3::new(fx as f64, (fy - 0.12) as f64, fz as f64),
                            rotation: Quat::from_rotation_y(rng.range(0.0, TAU)),
                            scale: Vec3::splat(rng.range(1.05, 2.15)),
                            bounds_radius: 2.5,
                            tags: foliage_tags,
                            mesh: m_fern.id,
                            material: mat_fern.id,
                            ..Default::default()
                        });
                    }
                }
                if is_core_valley && k % 55 == 0 {
                    let bx = (tx + rng.range(-5.0, 5.0)).clamp(ox + 3.0, ox + chunk_sz - 3.0);
                    let bz = (tz + rng.range(-5.0, 5.0)).clamp(oz + 3.0, oz + chunk_sz - 3.0);
                    let by = kovir_height(bx, bz);
                    if by > 3.0 {
                        let is_stump = k % 110 == 0;
                        bp.detail_entities.push(EntitySpawnDesc {
                            name: if is_stump { "Kovir Tree Stump" } else { "Kovir Alpine Boulder" }.into(),
                            world_position: DVec3::new(bx as f64, (by - 0.30) as f64, bz as f64),
                            rotation: Quat::from_rotation_y(rng.range(0.0, TAU)),
                            scale: Vec3::splat(if is_stump { rng.range(1.2, 2.0) } else { rng.range(1.4, 3.2) }),
                            bounds_radius: 4.0,
                            tags: static_tags | EntityTags::CLUSTER_LOD,
                            mesh: if is_stump { m_stump_clod.id } else { m_boulder_clod.id },
                            material: if is_stump { mat_stump_clod.id } else { mat_boulder_clod.id },
                            ..Default::default()
                        });
                    }
                }
            }

            // UE5-PCG Ecological Biome Scatter (`engine_procgen::evaluate_pcg_chunk`):
            // Places high-precision 3D botanical Scots Pines & Alpine Spruces on rocky ridges +
            // Voronoi brittle-fractured Granite Talus boulders at cliff feet across the core valley!
            if gx.abs() <= 4 && gz.abs() <= 4 {
                let pcg_rules = [
                    BiomeLayerRule {
                        layer_id: 0, // Rocky ridge high-precision 3D botanical conifer
                        min_altitude: 16.0,
                        max_altitude: 138.0,
                        min_normal_y: 0.44,
                        max_normal_y: 0.78,
                        min_shore_dist: 6.0,
                        competition_radius: 26.0,
                        scale_range: [0.85, 1.25],
                        candidates_per_chunk: 12,
                    },
                    BiomeLayerRule {
                        layer_id: 1, // Cliff-base Voronoi fractured granite talus boulder
                        min_altitude: 3.0,
                        max_altitude: 160.0,
                        min_normal_y: 0.36,
                        max_normal_y: 0.72,
                        min_shore_dist: 1.5,
                        competition_radius: 20.0,
                        scale_range: [0.75, 1.85],
                        candidates_per_chunk: 12,
                    },
                ];
                let chunk_seed = ((gx as i64 as u64).wrapping_mul(73_856_093))
                    ^ ((gz as i64 as u64).wrapping_mul(19_349_663))
                    ^ 0x7a1c_beef;
                let placements = evaluate_pcg_chunk(
                    ox,
                    oz,
                    chunk_sz,
                    &pcg_rules,
                    chunk_seed,
                    kovir_height,
                    kovir_normal,
                    river_signed_dist,
                    |x, z| {
                        valdrest_town_blend(x, z) > 0.30
                            || peninsula_fort_blend(x, z) > 0.65
                            || (x - 198.0).hypot(z - 276.0) < 16.0
                            || ((z + 128.0).abs() < 14.0 && (x - river_center_x(-128.0)).abs() < 72.0)
                    },
                );
                for pl in placements {
                    let rot = Quat::from_rotation_y(pl.yaw);
                    if pl.layer_id == 0 {
                        let vi = pl.variant % proc_tree_meshes.len();
                        let pos = DVec3::new(pl.position.x as f64, (pl.position.y - 0.5) as f64, pl.position.z as f64);
                        bp.detail_entities.push(EntitySpawnDesc {
                            name: format!("Kovir ProcGen Botanical Tree ({gx},{gz})"),
                            world_position: pos,
                            rotation: rot,
                            scale: Vec3::splat(pl.scale),
                            bounds_radius: 11.0 * pl.scale,
                            tags: foliage_tags,
                            mesh: proc_tree_meshes[vi].id,
                            material: if vi == 1 { mat_spruce_olive.id } else { mat_spruce_emerald.id },
                            ..Default::default()
                        });
                        bp.proxy_entities.push(EntitySpawnDesc {
                            name: format!("Kovir ProcGen SGGX Voxel Tree ({gx},{gz})"),
                            world_position: pos,
                            rotation: rot,
                            scale: Vec3::splat(pl.scale),
                            bounds_radius: 11.0 * pl.scale,
                            tags: voxel_tags,
                            mesh: proc_tree_meshes[vi].id,
                            material: mat_voxel_spruce.id,
                            ..Default::default()
                        });
                    } else {
                        bp.detail_entities.push(EntitySpawnDesc {
                            name: format!("Kovir Voronoi Granite Talus ({gx},{gz})"),
                            world_position: DVec3::new(pl.position.x as f64, (pl.position.y - 0.55) as f64, pl.position.z as f64),
                            rotation: rot,
                            scale: Vec3::splat(pl.scale),
                            bounds_radius: 3.4 * pl.scale,
                            tags: static_tags | EntityTags::CLUSTER_LOD,
                            mesh: m_voronoi_granite.id,
                            material: mat_voronoi_granite.id,
                            ..Default::default()
                        });
                    }
                }
            }
        }
    }

    // =========================================================================
    // 5. HERO FOREGROUND PHOTOGRAMMETRY CONIFERS (685k-tri `fir_sapling_medium_a/b/c` +
    //    `pine_sapling_small` + `fir_sapling`, 12-bone Nanite Skinning!)
    //    Framing the iconic rocky cliff overlook edge (bottom-right of Frame 0!) & Valdrest edges!
    // =========================================================================
    let hero_firs: &[(f32, f32, f32, usize)] = &[
        // Right cliff edge & canyon drop-off right in front of Frame 0 overlook (`eye=(198, *, 276)`)!
        (178.0, 232.0, 1.18, 0),
        (194.0, 236.0, 1.28, 1),
        (164.0, 224.0, 1.12, 2),
        (152.0, 238.0, 1.22, 0),
        (184.0, 212.0, 1.15, 3),
        (162.0, 200.0, 1.24, 0),
        (142.0, 208.0, 1.18, 1),
        (170.0, 184.0, 1.14, 6),
        (134.0, 180.0, 1.25, 0),
        (198.0, 204.0, 1.16, 2),
        (118.0, 158.0, 1.12, 1),
        (102.0, 136.0, 1.10, 4),
        // Forest edges framing Valdrest village & harbor
        (98.0, 56.0, 1.04, 0),
        (114.0, 24.0, 1.12, 1),
        (118.0, -22.0, 1.16, 2),
        (110.0, -78.0, 1.06, 5),
        (78.0, -110.0, 1.02, 7),
        (-18.0, 92.0, 1.08, 0),
        (-92.0, -16.0, 1.12, 1),
        (-102.0, -76.0, 1.05, 3),
        // Around the Arched Stone Bridge approaches
        (-62.0, -152.0, 1.04, 0),
        (-174.0, -148.0, 1.10, 1),
        (-182.0, -106.0, 1.08, 2),
    ];
    for (idx, &(fx, fz, rel_scale, variant)) in hero_firs.iter().enumerate() {
        let fy = kovir_height(fx, fz);
        if fy < 3.0 {
            continue;
        }
        let rot = Quat::from_rotation_y(idx as f32 * 1.37);
        let pos = DVec3::new(fx as f64, (fy - 0.5) as f64, fz as f64);
        let kit = &photo_conifers[variant % photo_conifers.len()];
        let fscale = rel_scale * kit.norm_scale;
        for &(mh, mat_h) in &kit.hero_prims {
            push_bp_detail(
                chunk_sz,
                &mut bps,
                EntitySpawnDesc {
                    name: format!("Hero Skeletal Photogrammetry Conifer {idx}"),
                    world_position: pos,
                    rotation: rot,
                    scale: Vec3::splat(fscale),
                    bounds_radius: kit.local_radius * fscale,
                    tags: foliage_tags,
                    mesh: mh.id,
                    material: mat_h.id,
                    ..Default::default()
                },
            );
        }
        push_bp_proxy(
            chunk_sz,
            &mut bps,
            EntitySpawnDesc {
                name: format!("Hero Voxel Conifer Proxy {idx}"),
                world_position: pos,
                rotation: rot,
                scale: Vec3::splat(fscale * 1.06),
                bounds_radius: kit.local_radius * fscale * 1.10,
                tags: voxel_tags,
                mesh: kit.proxy_crown.0.id,
                material: kit.proxy_crown.1.id,
                ..Default::default()
            },
        );
    }

    // UE 5.7 Nanite Assembly Hero Conifers (1 trunk + 3 reusable 3D branch cluster parts micro-instanced
    // across 50+ skeletal-bone-bound placements per tree -> ~6x-10x unique geometry compression!)
    if let Some(asm) = reg.get(hero_asm_asset) {
        let asm_spots: &[(f32, f32, f32)] = &[
            (188.0, 222.0, 1.15),
            (156.0, 214.0, 1.08),
            (128.0, 168.0, 1.12),
            (92.0, 74.0, 1.05),
            (108.0, -48.0, 1.10),
            (-76.0, -144.0, 1.04),
        ];
        for (ai, &(ax, az, ascale)) in asm_spots.iter().enumerate() {
            let ay = kovir_height(ax, az);
            if ay < 3.0 {
                continue;
            }
            let tree_rot = Quat::from_rotation_y(ai as f32 * 1.19 + 0.4);
            let tree_xform = Mat4::from_scale_rotation_translation(
                Vec3::splat(ascale),
                tree_rot,
                Vec3::new(ax, ay - 0.5, az),
            );
            for (pi, pl) in asm.placements.iter().enumerate() {
                let Some(part) = asm.parts.get(pl.part_index as usize) else {
                    continue;
                };
                let world_m = tree_xform * pl.local_transform;
                let (s, r, t) = world_m.to_scale_rotation_translation();
                push_bp_detail(
                    chunk_sz,
                    &mut bps,
                    EntitySpawnDesc {
                        name: format!("Kovir Nanite Assembly Conifer {ai} Part {pi}"),
                        world_position: t.as_dvec3(),
                        rotation: r,
                        scale: s,
                        bounds_radius: (s.max_element() * 2.2).max(3.5),
                        tags: foliage_tags,
                        mesh: part.mesh.id,
                        material: part.material.id,
                        tint: pl.tint,
                        ..Default::default()
                    },
                );
            }
        }
    }

    // =========================================================================
    // 6. HERO PHOTOGRAMMETRY CLIFFS & FOREGROUND OVERLOOK ROCK LEDGE (deeply embedded — ZERO floating!)
    // =========================================================================
    // Bottom-right snowy rocky overlook cliff ledge framing Frame 0 (`eye=(198, *, 276)`)
    // plus embedded crimson ironstone crags anchored deep into the East mountainside!
    for &(rx, rz, yaw, sc, sink, kind) in &[
        (214.0f32, 264.0f32, -0.75f32, 3.6f32, 3.2f32, 0usize),
        (206.0, 250.0, 0.65, 3.2, 2.8, 1),
        (222.0, 276.0, 1.95, 3.8, 3.5, 0),
        (196.0, 254.0, -1.3, 2.6, 2.4, 1),
        // Deeply seated crimson Namaqualand ironstone outcrops embedded along East mountain foot & mid-spurs
        (275.0, 120.0, -1.35, 6.2, 12.0, 3),
        (295.0, -15.0, -1.55, 6.8, 14.0, 3),
        (268.0, -145.0, -1.75, 6.5, 14.0, 3),
        (185.0, -245.0, -2.15, 7.2, 16.0, 4),
        (55.0, -310.0, -2.55, 7.5, 16.0, 4),
        // Deeply grounded coastal boulders flanking the Peninsula Citadel headland shoreline!
        (-396.0, -458.0, 0.4, 2.4, 3.2, 0),
        (-505.0, -454.0, 2.1, 2.6, 3.5, 0),
        (-452.0, -546.0, -1.2, 2.4, 3.2, 1),
    ] {
        let ry = kovir_height(rx, rz);
        let rot = Quat::from_rotation_y(yaw);
        let pos = Vec3::new(rx, ry - sink, rz);
        let (gltf, b_rad, also_px) = match kind {
            0 => (&g_cliff_red1, 6.0 * sc, true),
            1 => (&g_rock_face, 4.0 * sc, false),
            3 => (&g_cliff_red2, 12.0 * sc, true),
            _ => (&g_mountainside, 8.5 * sc, true),
        };
        push_gltf_unified(
            chunk_sz,
            &mut bps,
            gltf,
            "Kovir Photogrammetry Cliff",
            pos,
            rot,
            Vec3::splat(sc),
            b_rad,
            static_tags,
            also_px,
        );
    }
    // High-Precision 3D Voronoi Brittle-Fractured Crimson Ironstone & Dark Basalt Hero Crags
    // generated by `engine-procgen::generate_high_precision_rock` (5,120 crisp faceted tris + procedural PBR!)
    for (ci, &(cx, cz, yaw, sc, is_crimson)) in [
        (242.0f32, 168.0f32, 0.42f32, 1.35f32, true),
        (264.0, 52.0, 1.25, 1.55, true),
        (252.0, -76.0, 2.08, 1.65, true),
        (216.0, -192.0, -0.88, 1.50, true),
        (124.0, -278.0, 0.64, 1.75, true),
        (-28.0, -334.0, 1.92, 1.80, false),
        (-188.0, -312.0, -1.42, 1.65, false),
        (192.0, 246.0, 0.78, 0.55, true),  // Sharp crimson outcrop near foreground cliff overlook!
        (-236.0, -84.0, 2.35, 1.45, false),
        (-268.0, 74.0, -0.52, 1.50, false),
    ]
    .iter()
    .enumerate()
    {
        let cy = kovir_height(cx, cz);
        let mesh_id = if is_crimson {
            m_voronoi_crimson.id
        } else {
            m_voronoi_basalt.id
        };
        let mat_id = if is_crimson {
            mat_voronoi_crimson.id
        } else {
            mat_voronoi_basalt.id
        };
        let desc = EntitySpawnDesc {
            name: format!("Kovir Voronoi ProcGen Crag {ci}"),
            world_position: DVec3::new(cx as f64, (cy - 4.0 * sc) as f64, cz as f64),
            rotation: Quat::from_rotation_y(yaw),
            scale: Vec3::splat(sc),
            bounds_radius: 26.0 * sc,
            tags: static_tags | EntityTags::CLUSTER_LOD,
            mesh: mesh_id,
            material: mat_id,
            ..Default::default()
        };
        push_bp_proxy(chunk_sz, &mut bps, desc.clone());
        push_bp_detail(chunk_sz, &mut bps, desc);
    }
    // Scatter mossy alpine rocks around the foreground cliff ledge & river shoreline
    for k in 0..24usize {
        let (rx, rz) = if k < 8 {
            (200.0 + rng.range(-8.0, 24.0), 262.0 + rng.range(-18.0, 14.0))
        } else {
            let z = rng.range(-120.0, 120.0);
            let side = if k % 2 == 0 { 1.0 } else { -1.0 };
            (river_center_x(z) + side * (river_half_width(z) + rng.range(1.5, 9.0)), z)
        };
        let ry = kovir_height(rx, rz);
        if ry < -0.5 {
            continue;
        }
        let (mh, mat_h) = moss_rocks[k % moss_rocks.len()];
        let sc = rng.range(1.0, 2.4);
        push_bp_detail(
            chunk_sz,
            &mut bps,
            EntitySpawnDesc {
                name: format!("Kovir Mossy Boulder {k}"),
                world_position: DVec3::new(rx as f64, (ry - 0.35) as f64, rz as f64),
                rotation: Quat::from_rotation_y(rng.range(0.0, TAU)),
                scale: Vec3::splat(sc),
                bounds_radius: 2.5 * sc,
                tags: static_tags,
                mesh: mh.id,
                material: mat_h.id,
                ..Default::default()
            },
        );
    }

    // =========================================================================
    // 7. VALDREST MEDIEVAL PORT TOWN (36 Nordic Timber/Slate Cottages, Harbor Keep,
    //    3 Wooden Piers, 3 Rigged Dutch Sailing Ships, Arched Stone Bridge & Lanterns!)
    // =========================================================================
    let mut beacon_entities: Vec<(engine_core::EntityId, bool)> = Vec::new();
    let mut uplight_entities = Vec::new();

    // Helper: spawn a complete 4-layer Nordic cottage + matching single-mesh HLOD proxy
    let spawn_cottage = |bps: &mut HashMap<IVec3, ChunkBlueprint>,
                         idx: usize,
                         x: f32,
                         z: f32,
                         yaw: f32,
                         kit_idx: usize,
                         sc: f32,
                         add_light: bool| {
        let y = kovir_height(x, z);
        if y < 2.2 {
            return;
        }
        let (st, tm, rf, wn, px) = cot_kits[kit_idx % cot_kits.len()];
        let pos = DVec3::new(x as f64, (y - 0.15) as f64, z as f64);
        let rot = Quat::from_rotation_y(yaw);
        let scale = Vec3::splat(sc);
        for (mh, mat_h, tags, suffix) in [
            (st, mat_medieval_stone, static_tags, "Stone"),
            (tm, mat_nordic_timber, static_tags, "Timber"),
            (rf, mat_slate_roof, static_tags, "Roof"),
            (wn, mat_hearth_window, EntityTags::VISIBLE | EntityTags::EMITTER | EntityTags::SPATIALLY_LOADED, "Windows"),
        ] {
            push_bp_detail(
                chunk_sz,
                bps,
                EntitySpawnDesc {
                    name: format!("Valdrest Cottage {idx} {suffix}"),
                    world_position: pos,
                    rotation: rot,
                    scale,
                    bounds_radius: 12.0 * sc,
                    tags,
                    mesh: mh.id,
                    material: mat_h.id,
                    ..Default::default()
                },
            );
        }
        push_bp_proxy(
            chunk_sz,
            bps,
            EntitySpawnDesc {
                name: format!("Valdrest Cottage Proxy {idx}"),
                world_position: pos,
                rotation: rot,
                scale,
                bounds_radius: 12.0 * sc,
                tags: static_tags | EntityTags::HLOD_PROXY,
                mesh: px.id,
                material: mat_slate_roof.id,
                ..Default::default()
            },
        );
        if add_light {
            let lpos = DVec3::new(x as f64, (y + 3.6 * sc) as f64, z as f64);
            let light_desc = EntitySpawnDesc {
                name: format!("Valdrest Street Lantern Light {idx}"),
                world_position: lpos,
                tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
                light: Some(LightComponent::point([1.0, 0.68, 0.28], 34.0, 32.0, 0.45)),
                ..Default::default()
            };
            push_bp_detail(chunk_sz, bps, light_desc.clone());
            push_bp_proxy(chunk_sz, bps, light_desc);
        }
    };

    // Place 36 organically terraced Nordic cottages & longhouses in 4 tiers along Valdrest's riverbank!
    let mut cot_idx = 0usize;
    for row in 0..4usize {
        let count = [11usize, 10, 8, 7][row];
        let x_offset = [14.0f32, 34.0, 56.0, 78.0][row];
        for c in 0..count {
            let z = -98.0 + (c as f32 + 0.5) * (148.0 / count as f32) + rng.range(-3.5, 3.5);
            let rx_bank = river_center_x(z) + river_half_width(z);
            let x = rx_bank + x_offset + rng.range(-3.5, 3.5);
            // Leave central harbor plaza open around `(20, -25)` for fire pit & market crates!
            if (x - 16.0).hypot(z + 24.0) < 13.0 {
                continue;
            }
            let yaw = if (c + row) % 3 == 0 {
                FRAC_PI_2 + rng.range(-0.22, 0.22)
            } else {
                rng.range(-0.24, 0.24)
            };
            let kit = if row == 0 && c % 4 == 1 {
                2 // Waterfront trading longhouse warehouse
            } else if (c + row) % 2 == 0 {
                1
            } else {
                0
            };
            let sc = rng.range(0.86, 1.18);
            spawn_cottage(&mut bps, cot_idx, x, z, yaw, kit, sc, cot_idx % 4 == 0);
            cot_idx += 1;
        }
    }

    // Helper: spawn a modular fortress kit part at world `(x, y, z, yaw, scale)`
    let spawn_fort_parts = |bps: &mut HashMap<IVec3, ChunkBlueprint>,
                            label: &str,
                            parts: &[(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)],
                            x: f32,
                            y: f32,
                            z: f32,
                            yaw: f32,
                            sc: f32,
                            also_proxy: bool| {
        let pos = DVec3::new(x as f64, y as f64, z as f64);
        let rot = Quat::from_rotation_y(yaw);
        for &(mh, mat_h) in parts {
            let desc = EntitySpawnDesc {
                name: label.into(),
                world_position: pos,
                rotation: rot,
                scale: Vec3::splat(sc),
                bounds_radius: 16.0 * sc,
                tags: static_tags,
                mesh: mh.id,
                material: mat_h.id,
                ..Default::default()
            };
            if also_proxy {
                push_bp_proxy(chunk_sz, bps, desc.clone());
            }
            push_bp_detail(chunk_sz, bps, desc);
        }
    };

    // Valdrest Upper Stone Citadel Bastion overlooking the town (`x ≈ +78, z ≈ -76`), deeply anchored!
    let vk_x = 76.0f32;
    let vk_z = -78.0f32;
    let vk_y = kovir_height(vk_x, vk_z) - 2.6;
    spawn_fort_parts(&mut bps, "Valdrest Keep North Tower", &fort_tower, vk_x, vk_y, vk_z, 0.2, 1.15, true);
    spawn_fort_parts(&mut bps, "Valdrest Keep South Tower", &fort_tower, vk_x + 4.0, kovir_height(vk_x + 4.0, vk_z + 20.0) - 2.6, vk_z + 20.0, 1.2, 1.05, true);
    spawn_fort_parts(&mut bps, "Valdrest Keep Curtain Wall", &fort_wall_thick, vk_x + 2.0, vk_y - 0.5, vk_z + 10.0, 0.20, 1.25, true);
    spawn_fort_parts(&mut bps, "Valdrest Town Gatehouse", &fort_gate, 26.0, kovir_height(26.0, -96.0) - 1.2, -96.0, FRAC_PI_2, 1.1, false);

    // 3 Wooden Harbor Piers built from Poly Haven `modular_wooden_pier` jutting into the glacial river!
    for (pidx, &pz) in [-62.0f32, -24.0, 14.0].iter().enumerate() {
        let bank_x = river_center_x(pz) + river_half_width(pz);
        for seg in 0..6usize {
            let px = bank_x + 2.0 - seg as f32 * 3.4;
            let parts = match seg % 3 {
                0 => &pier_sec1,
                1 => &pier_sec2,
                _ => &pier_sec3,
            };
            let pos = DVec3::new(px as f64, -0.35, pz as f64);
            let rot = Quat::from_rotation_y(FRAC_PI_2);
            for &(mh, mat_h) in parts {
                push_bp_detail(
                    chunk_sz,
                    &mut bps,
                    EntitySpawnDesc {
                        name: format!("Valdrest Wooden Pier {pidx}-{seg}"),
                        world_position: pos,
                        rotation: rot,
                        scale: Vec3::splat(1.15),
                        bounds_radius: 5.5,
                        tags: static_tags,
                        mesh: mh.id,
                        material: mat_h.id,
                        ..Default::default()
                    },
                );
            }
        }
        // Lantern & warm light at pier end!
        let end_x = bank_x - 16.5;
        push_gltf_unified(
            chunk_sz,
            &mut bps,
            &g_lantern,
            "Harbor Pier Lantern",
            Vec3::new(end_x, 2.75, pz),
            Quat::IDENTITY,
            Vec3::splat(2.1),
            1.5,
            static_tags,
            false,
        );
        let lpos = DVec3::new(end_x as f64, 3.25, pz as f64);
        push_bp_detail(
            chunk_sz,
            &mut bps,
            EntitySpawnDesc {
                name: format!("Harbor Pier Warm Light {pidx}"),
                world_position: lpos,
                tags: EntityTags::LIGHT | EntityTags::SPATIALLY_LOADED,
                light: Some(LightComponent::point([1.0, 0.70, 0.30], 28.0, 26.0, 0.35)),
                ..Default::default()
            },
        );
    }

    // 3 Rigged Medieval Dutch Sailing Ships (`dutch_ship_medium`) moored in the harbor & fjord bay!
    for (sidx, &(sx, sz, syaw, ssc)) in [
        (river_center_x(-44.0) + 12.0, -44.0f32, 0.25f32, 1.05f32),
        (river_center_x(2.0) + 8.0, 2.0, -0.45, 0.95),
        (-285.0, -345.0, 2.25, 1.25),
    ]
    .iter()
    .enumerate()
    {
        push_gltf_unified(
            chunk_sz,
            &mut bps,
            &g_ship,
            &format!("Kovir Sailing Ship {sidx}"),
            Vec3::new(sx, -0.15, sz),
            Quat::from_rotation_y(syaw),
            Vec3::splat(ssc),
            20.0 * ssc,
            static_tags,
            true,
        );
    }

    // Arched Medieval Stone Bridge spanning the glacial river at `z = -128`!
    let br_z = -128.0f32;
    let br_x = river_center_x(br_z);
    let bridge_desc = EntitySpawnDesc {
        name: "Valdrest Arched Stone River Bridge".into(),
        world_position: DVec3::new(br_x as f64, 0.0, br_z as f64),
        rotation: Quat::from_rotation_y(-0.18),
        scale: Vec3::ONE,
        bounds_radius: 62.0,
        tags: static_tags,
        mesh: m_stone_bridge.id,
        material: mat_medieval_stone.id,
        ..Default::default()
    };
    push_bp_detail(chunk_sz, &mut bps, bridge_desc.clone());
    push_bp_proxy(chunk_sz, &mut bps, EntitySpawnDesc {
        tags: static_tags | EntityTags::HLOD_PROXY,
        ..bridge_desc
    });

    // Harbor Stone Fire Pit + Glowing Embers + Flickering Bonfire Light in Valdrest Plaza!
    let fp_x = 16.0f32;
    let fp_z = -24.0f32;
    let fp_y = kovir_height(fp_x, fp_z);
    push_gltf_unified(
        chunk_sz,
        &mut bps,
        &g_fire_pit,
        "Valdrest Harbor Fire Pit",
        Vec3::new(fp_x, fp_y + 0.15, fp_z),
        Quat::IDENTITY,
        Vec3::splat(1.85),
        2.5,
        static_tags,
        false,
    );
    push_bp_detail(
        chunk_sz,
        &mut bps,
        EntitySpawnDesc {
            name: "Valdrest Fire Pit Embers".into(),
            world_position: DVec3::new(fp_x as f64, (fp_y + 0.55) as f64, fp_z as f64),
            scale: Vec3::new(1.15, 0.55, 1.15),
            bounds_radius: 1.5,
            tags: EntityTags::VISIBLE | EntityTags::EMITTER | EntityTags::SPATIALLY_LOADED,
            mesh: m_sphere.id,
            material: mat_fire_ember.id,
            ..Default::default()
        },
    );
    let fire_lid = engine.world.spawn(EntitySpawnDesc {
        name: "Valdrest Plaza Bonfire Light".into(),
        world_position: DVec3::new(fp_x as f64, (fp_y + 1.8) as f64, fp_z as f64),
        tags: EntityTags::LIGHT | EntityTags::PERSISTENT,
        light: Some(LightComponent::point([1.0, 0.52, 0.16], 58.0, 36.0, 0.55)),
        ..Default::default()
    })?;
    beacon_entities.push((fire_lid, true));

    // =========================================================================
    // 8. DISTANT NORTH-WEST PENINSULA CITADEL (`(-455, -490)`, ~1.1 km from Frame 0!)
    //    Starts in `ProxyOnly` (shows lit/shadowed HLOD Proxy Fortress across the misty fjord!),
    //    and streams live into full high-precision `modular_fort_01` walls, towers, gate & cottages!
    // =========================================================================
    let pf_x = -455.0f32;
    let pf_z = -490.0f32;
    let pf_y = kovir_height(pf_x, pf_z) - 1.0;
    // HLOD Proxy Fortress visible across the fjord bay at > 660m
    push_bp_proxy(
        chunk_sz,
        &mut bps,
        EntitySpawnDesc {
            name: "Peninsula Citadel HLOD Proxy".into(),
            world_position: DVec3::new(pf_x as f64, pf_y as f64, pf_z as f64),
            rotation: Quat::from_rotation_y(0.65),
            scale: Vec3::splat(1.25),
            bounds_radius: 46.0,
            tags: static_tags | EntityTags::HLOD_PROXY,
            mesh: m_proxy_fortress.id,
            material: mat_medieval_stone.id,
            ..Default::default()
        },
    );
    // Full High-Precision Poly Haven `modular_fort_01` Fortress Ring tightly enclosing the Peninsula Citadel!
    for &(dx, dz, yaw) in &[
        (-15.0f32, -14.0f32, 0.0f32),
        (15.0, -14.0, 1.5),
        (15.0, 14.0, 3.0),
        (-15.0, 14.0, 4.5),
    ] {
        let tx = pf_x + dx;
        let tz = pf_z + dz;
        spawn_fort_parts(&mut bps, "Peninsula Citadel Tower", &fort_tower, tx, kovir_height(tx, tz) - 2.6, tz, yaw, 1.15, false);
    }
    for &(dx, dz, yaw) in &[
        (0.0f32, -14.0f32, FRAC_PI_2),
        (0.0, 14.0, FRAC_PI_2),
        (-15.0, 0.0, 0.0),
        (15.0, 0.0, 0.0),
    ] {
        let wx = pf_x + dx;
        let wz = pf_z + dz;
        spawn_fort_parts(&mut bps, "Peninsula Citadel Curtain Wall", &fort_wall_thin, wx, kovir_height(wx, wz) - 2.6, wz, yaw, 1.85, false);
    }
    spawn_fort_parts(&mut bps, "Peninsula Citadel Gatehouse", &fort_gate, pf_x + 15.0, pf_y - 1.6, pf_z + 1.0, 0.0, 1.2, false);
    // Inner keep hall & beacon lighthouse torch!
    spawn_cottage(&mut bps, 90, pf_x, pf_z, 0.6, 2, 1.35, true);
    spawn_cottage(&mut bps, 91, pf_x - 8.0, pf_z + 8.0, -0.4, 1, 1.0, false);

    // Register all 625 spatial ChunkBlueprints into the World Partition manager!
    for bp in bps.into_values() {
        engine.world.register_chunk_blueprint(bp);
    }

    // =========================================================================
    // 9. RAPIER3D DYNAMIC PHYSICS PROPS IN VALDREST HARBOR (Barrels & Cargo Crates!)
    // =========================================================================
    // Ground static collider slabs under Valdrest harbor plaza so stacked crates & barrels bounce crisply!
    for &(cx, cz) in &[(16.0f32, -24.0f32), (2.0, -24.0), (2.0, -60.0)] {
        let gy = kovir_height(cx, cz);
        let id = engine.world.spawn(EntitySpawnDesc {
            name: "Valdrest Plaza Physics Floor".into(),
            world_position: DVec3::new(cx as f64, (gy - 0.5) as f64, cz as f64),
            tags: EntityTags::PERSISTENT | EntityTags::PHYSICS_CAPABLE | EntityTags::PHYSICS_ACTIVE | EntityTags::STATIC_COLLIDER,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: id,
            kind: BodyKind::Static,
            position: DVec3::new(cx as f64, (gy - 0.5) as f64, cz as f64),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box { half_extents: [16.0, 0.5, 16.0] },
            mass: 0.0,
            friction: 0.65,
            restitution: 0.25,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
    }
    // 24 Dynamic Rapier3D Wooden Harbor Barrels & Cargo Crates near Valdrest Plaza & Piers!
    for i in 0..24usize {
        let cluster = i / 8;
        let slot = i % 8;
        let base_xz = [(10.0f32, -16.0f32), (4.0, -32.0), (6.0, -56.0)][cluster];
        let bx = base_xz.0 + ((slot % 3) as f32 - 1.0) * 1.15;
        let bz = base_xz.1 + ((slot / 3) as f32 - 1.0) * 1.15;
        let by = kovir_height(bx, bz) + 0.6 + (slot / 6) as f32 * 1.1;
        let is_barrel = !intact_barrels.is_empty() && i % 2 == 0;
        let (mh, mat_h, sc, half) = if is_barrel {
            let (bm, bmat) = intact_barrels[i % intact_barrels.len()];
            (bm.id, bmat.id, Vec3::splat(1.15), [0.42f32, 0.52, 0.42])
        } else {
            let inst = &g_crate.instances[1.min(g_crate.instances.len() - 1)];
            (inst.mesh.id, inst.material.id, Vec3::splat(1.75), [0.70, 0.28, 0.36])
        };
        let bpos = DVec3::new(bx as f64, by as f64, bz as f64);
        let bid = engine.world.spawn(EntitySpawnDesc {
            name: format!("Harbor Physics Cargo {i}"),
            world_position: bpos,
            rotation: Quat::from_rotation_y(i as f32 * 0.7),
            scale: sc,
            bounds_radius: 1.0,
            tags: EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::MOVABLE
                | EntityTags::PERSISTENT
                | EntityTags::PHYSICS_CAPABLE
                | EntityTags::PHYSICS_ACTIVE
                | EntityTags::DYNAMIC_BODY,
            mesh: mh,
            material: mat_h,
            ..Default::default()
        })?;
        engine.register_physics_body(PhysicsBodySpawn {
            entity: bid,
            kind: BodyKind::Dynamic,
            position: bpos,
            rotation: Quat::from_rotation_y(i as f32 * 0.7),
            shape: ColliderShape::Box { half_extents: half },
            mass: 18.0,
            friction: 0.55,
            restitution: 0.22,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
    }

    // =========================================================================
    // 10. LIVING VALDREST CITIZENS & BRIDGE GUARDS (UAF Motion Matching NPCs!)
    // =========================================================================
    if npc_count > 0 {
        let bank = Arc::new(MotionBank::load_from_dir(&assets_root.join("motion"))?);
        let sw_gltf = load_gltf_scene(
            &reg,
            "kovir::silver_wolf",
            &assets_root.join("characters/silver-wolf/scene.gltf"),
            ShadingModel::Toon,
        )?;
        let shared_skel = sw_gltf.skeletons.first().copied();
        let skel_id = shared_skel.map(|h| h.id).unwrap_or(AssetId::INVALID);
        let primary = &sw_gltf.instances[0];
        let (_, mesh_root_rot, _) = primary.transform.to_scale_rotation_translation();
        engine.motion_bank = Some(Arc::clone(&bank));
        engine.shared_skeleton = shared_skel;

        let active_npcs = npc_count.min(120);
        for idx in 0..active_npcs {
            // Patrol routes across Valdrest's snowy harbor promenade, central bonfire plaza, & Stone Bridge!
            let (origin, dir, reach, role_kind, tint) = match idx % 4 {
                0 => {
                    // Harbor Quay Promenade walkers (flat riverbank terrace)
                    let t = (idx / 4) as f32 / (active_npcs / 4).max(1) as f32;
                    let z = -84.0 + t * 124.0;
                    let x = river_center_x(z) + river_half_width(z) + 9.0 + (idx % 3) as f32 * 2.2;
                    let y = kovir_height(x, z).max(2.6);
                    (DVec3::new(x as f64, y as f64, z as f64), Vec3::Z, 12.0, 2u8, [1.0, 1.0, 1.0, 1.0])
                }
                1 => {
                    // Valdrest Bonfire Plaza strollers
                    let a = TAU * (idx as f32) / active_npcs.max(1) as f32;
                    let x = 16.0 + a.cos() * (5.5 + (idx % 4) as f32 * 2.4);
                    let z = -24.0 + a.sin() * (5.5 + (idx % 4) as f32 * 2.4);
                    let y = kovir_height(x, z).max(2.8);
                    let dir = Vec3::new(-a.sin(), 0.0, a.cos());
                    (DVec3::new(x as f64, y as f64, z as f64), dir, 5.5, 5u8, [0.96, 0.98, 1.04, 1.0])
                }
                2 => {
                    // Arched Stone River Bridge patrolling guards (exact deck elevation y = 6.22m!)
                    let u = ((idx / 4) % 8) as f32 / 7.0 - 0.5;
                    let rot_b = Quat::from_rotation_y(-0.18);
                    let bridge_axis = (rot_b * Vec3::X).normalize();
                    let offset = rot_b * Vec3::new(u * 68.0, 0.0, ((idx % 2) as f32 - 0.5) * 3.4);
                    let pos = DVec3::new((br_x + offset.x) as f64, 6.22, (br_z + offset.z) as f64);
                    (pos, bridge_axis, 18.0, 2u8, [1.04, 0.98, 0.92, 1.0])
                }
                _ => {
                    // Upper Village Harbor Lane citizens
                    let z = -66.0 + ((idx * 17) % 106) as f32;
                    let x = river_center_x(z) + river_half_width(z) + 26.0 + (idx % 3) as f32 * 3.5;
                    let y = kovir_height(x, z).max(3.0);
                    (DVec3::new(x as f64, y as f64, z as f64), Vec3::Z, 10.0, 5u8, [0.94, 0.96, 1.02, 1.0])
                }
            };

            let phase = idx as f32 * 0.73;
            let start_rot = Quat::from_rotation_y(dir.x.atan2(dir.z));
            let visual_rot = start_rot * mesh_root_rot;
            let root_tags = EntityTags::VISIBLE
                | EntityTags::CAST_SHADOW
                | EntityTags::MOVABLE
                | EntityTags::PERSISTENT
                | EntityTags::HAS_SKELETON
                | EntityTags::UAF_ACTIVE
                | EntityTags::MOVER_ENABLED
                | EntityTags::MOTION_MATCHING
                | EntityTags::TOON_SHADING;

            let root_id = engine.world.spawn(EntitySpawnDesc {
                name: format!("Valdrest Citizen {idx}"),
                world_position: origin,
                rotation: visual_rot,
                scale: Vec3::ONE,
                bounds_radius: 1.2,
                tags: root_tags,
                mesh: primary.mesh.id,
                material: primary.material.id,
                skeleton: skel_id,
                tint,
                ..Default::default()
            })?;

            for sub in sw_gltf.instances.iter().skip(1) {
                let sub_id = engine.world.spawn(EntitySpawnDesc {
                    name: format!("Valdrest Citizen Sub {idx}"),
                    world_position: origin,
                    rotation: visual_rot,
                    scale: Vec3::ONE,
                    bounds_radius: 1.2,
                    tags: EntityTags::VISIBLE
                        | EntityTags::CAST_SHADOW
                        | EntityTags::MOVABLE
                        | EntityTags::PERSISTENT
                        | EntityTags::HAS_SKELETON
                        | EntityTags::UAF_ACTIVE
                        | EntityTags::TOON_SHADING,
                    mesh: sub.mesh.id,
                    material: sub.material.id,
                    skeleton: skel_id,
                    tint,
                    ..Default::default()
                })?;
                engine.world.scene_graph.attach(sub_id, root_id);
            }

            let mut uaf = UafInstance::new(root_id, bank.bone_names.len(), phase, role_kind == 5);
            uaf.current_sample = (idx * 47) % bank.poses.len().max(1);
            engine.npcs.push(NpcAgent {
                entity: root_id,
                mover: MoverComponent::new(root_id, origin, start_rot),
                uaf,
                mesh_root_rot,
                role_kind,
                lane_origin: origin,
                lane_dir: dir,
                reach,
                phase,
                warp_targets: Vec::new(),
                is_dynamic_physics: false,
            });
        }
    }

    // =========================================================================
    // 11. ALPINE SUN, COLD SKY HEMISPHERE FILL & UPLIGHT RIG
    // =========================================================================
    let sun_entity = engine.world.spawn(EntitySpawnDesc {
        name: "Kovir Alpine Sun Key".into(),
        world_position: DVec3::ZERO,
        rotation: LightComponent::aiming_rotation(Vec3::new(0.68, -0.58, 0.44).normalize()),
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(LightComponent::directional([1.0, 0.94, 0.86], 2.25, 0.55, 1.0)),
        ..Default::default()
    })?;
    let sky_fill_entity = engine.world.spawn(EntitySpawnDesc {
        name: "Kovir Cold Alpine Sky Fill".into(),
        world_position: DVec3::ZERO,
        rotation: LightComponent::aiming_rotation(Vec3::NEG_Y),
        tags: EntityTags::LIGHT | EntityTags::LIGHT_INFINITE | EntityTags::PERSISTENT,
        light: Some(LightComponent {
            kind: LightKind::Hemisphere {
                ground_color: [0.14, 0.19, 0.24],
            },
            color: [0.46, 0.72, 1.0],
            intensity: 0.48,
        }),
        ..Default::default()
    })?;

    // Warm fortress beacon uplight over Valdrest Keep
    let keep_lid = engine.world.spawn(EntitySpawnDesc {
        name: "Valdrest Keep Torch Light".into(),
        world_position: DVec3::new(vk_x as f64, (vk_y + 15.0) as f64, vk_z as f64),
        tags: EntityTags::LIGHT | EntityTags::PERSISTENT,
        light: Some(LightComponent::point([1.0, 0.64, 0.24], 52.0, 48.0, 0.8)),
        ..Default::default()
    })?;
    uplight_entities.push(keep_lid);

    Ok(CitadelLightRig {
        sun_entity,
        sky_fill_entity,
        uplight_entities,
        beacon_entities,
        // Start at 14.9h (crisp West-North-West alpine afternoon sunlight blazing across East crimson ironstone cliffs!)
        hour: 14.9,
        cycle_seconds: 190.0,
    })
}
