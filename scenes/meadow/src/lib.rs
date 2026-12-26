//! Stylized Diving Bell Meadow (`--scene meadow`):
//! Faithful Rust + Vulkan + Slang recreation of the UE5 stylized full-pipeline workflow
//! (`BV1FHCczFEpZ`): painterly soft-cel shading, Saturated Penumbra post-process,
//! Ramp-shaded towering Ghibli cumulus clouds, unified-normal leaf canopies with 3-stage
//! seasonal shedding, world-space grass color patches, real-time character grass flattening
//! & winter snow footprints, and GPU Niagara seasonal weather VFX.

mod assets;
mod season;
mod terrain;
mod textures;

use anyhow::{Context, Result};
use engine_assets::{
    AssetRegistry, GpuWorldSurfaceParams, MaterialAsset, MaterialFlags, ShadingModel,
    foliage::skin_foliage_mesh, load_gltf_scene,
};
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_mover::MoverComponent;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_procgen::{BiomeEvaluationOptions, BiomeLayerRule, HiGenConfig, HiGenTier};
use engine_render_core::{
    GpuAtmosphereParams, GpuStylizedParams, RvtConfig, RvtMaterialType, RvtVolumeDesc, RvtWorld,
};
use engine_runtime::{
    AgentPart, HiGenAssetSpec, HiGenRuntime, HiGenSurface, NpcAgent,
    scene::{CelestialFrame, SceneBuilder, SceneClock, SceneRegistry},
};
use engine_uaf::{MotionBank, TraitStack, UafInstance};
use engine_vfx::VfxWorld;
use engine_world::{
    BoneSocketAttachment, DataLayerEntry, DataLayerState, DrawDistance, EntitySpawnDesc,
    FastGeoInstance, FastGeoPage, FastGeoTransformMode, LightComponent, Phase, SkinComponent,
};
use glam::{DVec3, IVec3, Mat4, Quat, Vec3};
use season::{
    HangingGarment, MEADOW_GRASS_LAYER, MeadowClock, MeadowRunnerBehavior, SeasonController,
    SeasonControllerDesc, SeasonalMaterials, SeasonalProp,
};
use std::{f32::consts::TAU, path::Path, sync::Arc};
use terrain::{build_meadow_terrain_mesh, terrain_height, terrain_normal};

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
    // Dramatic 3/4 upper-left raking sunlight casting broad cool shadows right-back
    // across the Diving Bell, boulders, and snowfield (exact lighting mood of `BV1FHCczFEpZ`!)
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
fn spawn_mesh(
    builder: &mut SceneBuilder,
    name: &str,
    pos: DVec3,
    rot: Quat,
    scale: Vec3,
    mesh: AssetId,
    material: AssetId,
    cast_shadow: bool,
    bounds_radius: f32,
) -> Result<EntityId> {
    let mut tags = T::VISIBLE | T::TRADITIONAL_MESH | T::MOVABLE | T::PERSISTENT;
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

#[allow(clippy::too_many_arguments)]
fn spawn_dag_mesh(
    builder: &mut SceneBuilder,
    name: &str,
    pos: DVec3,
    rot: Quat,
    scale: Vec3,
    mesh: AssetId,
    material: AssetId,
    cast_shadow: bool,
    bounds_radius: f32,
) -> Result<EntityId> {
    let mut tags = T::VISIBLE | T::CLUSTER_LOD | T::PERSISTENT;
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

fn spawn_stylized_runner(
    builder: &mut SceneBuilder,
    assets_root: &Path,
    clock: Arc<MeadowClock>,
) -> Result<EntityId> {
    let glb_path = assets_root.join("afterlight").join("dispatch.glb");
    let staged = AssetRegistry::new();
    let data = load_gltf_scene(&staged, "meadow_runner", &glb_path, ShadingModel::TOON)
        .with_context(|| format!("loading runner rig from {}", glb_path.display()))?;

    let assets = builder.assets();
    let rig_staged = *data.skeletons.first().context("missing runner skeleton")?;
    let rig_skel = staged
        .get(rig_staged)
        .context("missing staged skeleton asset")?;
    let spine_idx = rig_skel
        .joint_names
        .iter()
        .position(|n| n == "spine")
        .unwrap_or(1) as u16;
    let rig = assets.insert_named("meadow/runner/skeleton", (*rig_skel).clone());

    let bank = Arc::new(MotionBank::load_from_dir(
        &assets_root.join("afterlight").join("dispatch"),
    )?);
    builder.set_locomotion_for_skeleton(rig, Arc::clone(&bank), TraitStack::default());

    let start_x = 5.6_f32;
    let start_z = 3.2_f32;
    let start_pos = DVec3::new(start_x as f64, terrain_height(start_x, start_z) as f64, start_z as f64);
    let draw = DrawDistance::new(200.0, 300.0).unwrap();

    // Spawn all skinned parts of the explorer character with stylized TOON shading!
    let mut owner: Option<EntityId> = None;
    for (idx, inst) in data.instances.iter().enumerate() {
        let mesh = (*staged.get(inst.mesh).context("missing runner mesh")?).clone();
        let mesh_id = assets
            .insert_named(&format!("meadow/runner/mesh_{idx}"), mesh)
            .id;
        let mut mat = (*staged
            .get(inst.material)
            .context("missing runner material")?)
        .clone();
        mat.name = format!("meadow_runner_mat_{idx}");
        mat.shading = ShadingModel::TOON;
        mat.albedo_tex = None;
        mat.orm_tex = None;
        mat.normal_tex = None;
        mat.roughness = 0.68;
        mat.metallic = 0.06;
        // Sleek stylized crimson-burgundy / charcoal / ivory anime traveler palette
        mat.base_color = match idx % 4 {
            0 => [0.46, 0.12, 0.16, 1.0], // Crimson cloak/jacket
            1 => [0.14, 0.15, 0.20, 1.0], // Dark charcoal tactical trim
            2 => [0.92, 0.86, 0.80, 1.0], // Warm ivory highlights
            _ => [0.24, 0.22, 0.26, 1.0], // Slate boots/gear
        };
        let mat_name = mat.name.clone();
        let mat_id = assets.insert_named(&mat_name, mat).id;

        let id = builder.world().spawn(EntitySpawnDesc {
            name: format!("MeadowExplorer_{idx}"),
            world_position: start_pos,
            rotation: Quat::from_rotation_y(-1.2),
            scale: Vec3::splat(1.16),
            mesh: mesh_id,
            material: mat_id,
            skeleton: rig.id,
            tags: T::VISIBLE
                | T::TRADITIONAL_MESH
                | T::CAST_SHADOW
                | T::HAS_SKELETON
                | T::MOVABLE
                | T::PERSISTENT,
            bounds_radius: 1.8,
            ..Default::default()
        })?;
        builder.world().insert_component(id, draw);
        if let Some(parent) = owner {
            builder.world().insert_bundle(
                id,
                (
                    AgentPart(parent),
                    SkinComponent {
                        pose_source: parent,
                    },
                ),
            );
        } else {
            owner = Some(id);
        }
    }
    let runner_ent = owner.context("empty runner glb")?;

    // Attach stylized dark tactical rifle/gun-case diagonally on back (`spine` socket)!
    let guncase_mesh = assets.insert_named("meadow/guncase_mesh", assets::build_character_guncase_mesh());
    let guncase_mat = assets.insert_named(
        "meadow/guncase_mat",
        MaterialAsset {
            name: "meadow/guncase_mat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.10, 0.11, 0.14, 1.0],
            roughness: 0.45,
            metallic: 0.25,
            flags: MaterialFlags::TOP_COAT,
            coat_strength: 0.5,
            ..Default::default()
        },
    );
    let guncase_ent = spawn_mesh(
        builder,
        "MeadowExplorer_GunCase",
        start_pos + DVec3::Y * 1.1,
        Quat::IDENTITY,
        Vec3::splat(1.16),
        guncase_mesh.id,
        guncase_mat.id,
        true,
        1.2,
    )?;
    builder.world().insert_component(
        guncase_ent,
        BoneSocketAttachment {
            parent: runner_ent,
            bone_index: spine_idx,
            local_transform: Mat4::from_rotation_translation(
                Quat::from_rotation_z(0.32),
                Vec3::new(0.04, 0.22, -0.22),
            ),
        },
    );

    let mut mover = MoverComponent::new(runner_ent, start_pos, Quat::from_rotation_y(-1.2));
    mover.capsule_radius = 0.34;
    mover.capsule_half_height = 0.48;
    builder.add_agent(NpcAgent {
        entity: runner_ent,
        mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(runner_ent, bank.bone_names.len(), 0.0, false),
        warp_targets: Vec::new(),
        behavior: Box::new(MeadowRunnerBehavior { clock }),
    });

    Ok(runner_ent)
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
    builder.render_config().options.particles = engine_runtime::ParticleMode::Off;
    builder.render_config().options.pcg = engine_runtime::PcgMode::Off;
    builder.render_config().options.clouds = engine_runtime::CloudMode::Clear;

    // 2. Dramatic 3/4 upper-left raking directional sunlight casting crisp rich cool shadows!
    let sun_dir = Vec3::new(-0.78, 0.46, 0.42).normalize();
    builder.world().spawn(EntitySpawnDesc {
        name: "MeadowSun".into(),
        tags: T::PERSISTENT | T::LIGHT | T::LIGHT_INFINITE,
        rotation: LightComponent::aiming_rotation(-sun_dir),
        light: Some(
            LightComponent::directional([1.0, 0.94, 0.84], 9.5, 0.55, 0.0).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;

    // Static flat physics arena floor so the UAF runner moves smoothly (height snapped to terrain_height!)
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

    // 3. Procedural Textures & Materials
    let rust_tex = assets.insert_named("meadow/tex/rust_metal", textures::build_rusted_metal_texture());
    let warn_tex = assets.insert_named("meadow/tex/warn_sign", textures::build_warning_sign_texture());
    let nowalk_tex = assets.insert_named("meadow/tex/nowalk_sign", textures::build_no_walk_sign_texture());
    let fence_tex = assets.insert_named("meadow/tex/chainlink", textures::build_chainlink_fence_texture());
    let leaf_cluster_tex = assets.insert_named("meadow/tex/leaf_sdf", textures::build_leaf_cluster_alpha_texture());
    let rock_disp_tex = assets.insert_named("meadow/tex/rock_height", textures::build_rock_displacement_texture());

    // Register UE6-modeled systematic Runtime Virtual Texture (`256m × 256m`, `8192²` -> `3.125 cm/texel`!)
    // unifying O(1) terrain caching, zero-overdraw footpaths, RVT grass fusion, boulder contact blending,
    // and infinite-range GPU height/displacement winter snow footprints!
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
    // Zero-overdraw painterly worn-earth footpath decals baked directly into RVT Surface tiles!
    for stamp in season::meadow_footpath_stamps(rvt_vol) {
        rvt_world.add_static_stamp(rvt_vol, stamp);
    }
    // Proactively warm up crisp Mip-0 tiles around the Diving Bell & foreground runner clearing.
    rvt_world.request_preload(rvt_vol, [0.0, 1.0], 14.0, 0);
    builder.world().insert_resource(rvt_world);

    let terrain_base = MaterialAsset {
        name: "MeadowTerrainMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.13, 0.36, 0.07, 1.0],
        vertex_palette_secondary: [0.34, 0.50, 0.08],
        vertex_palette_tip: [0.48, 0.64, 0.12],
        vertex_palette_tip_blend: 0.25,
        vertex_palette_variation: 0.92,
        roughness: 0.90,
        metallic: 0.0,
        flags: MaterialFlags::VERTEX_PALETTE
            | MaterialFlags::TOP_COAT
            | MaterialFlags::RVT_WRITER
            | MaterialFlags::RVT_SAMPLE_SURFACE
            | MaterialFlags::RVT_SAMPLE_HEIGHT
            | MaterialFlags::TESSELLATE_DISPLACE
            | MaterialFlags::TESSELLATE_PN,
        coat_strength: 1.0,
        max_world_offset: 0.45,
        displacement_fade_px: 0.75,
        tessellation_pn_strength: 0.35,
        tessellation_dice_rate: 2.0,
        ..Default::default()
    };
    let terrain_mat = assets.insert_named("meadow/mat/terrain", terrain_base.clone());

    let grass_base = MaterialAsset {
        name: "MeadowGrassMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.13, 0.36, 0.07, 1.0],
        vertex_palette_secondary: [0.34, 0.50, 0.08],
        vertex_palette_tip: [0.48, 0.64, 0.12],
        vertex_palette_tip_blend: 0.58,
        vertex_palette_variation: 0.92,
        roughness: 0.85,
        metallic: 0.0,
        flags: MaterialFlags::VERTEX_PALETTE
            | MaterialFlags::DOUBLE_SIDED
            | MaterialFlags::TOP_COAT
            | MaterialFlags::RVT_SAMPLE_SURFACE
            | MaterialFlags::RVT_SAMPLE_HEIGHT,
        coat_strength: 1.0,
        ..Default::default()
    };
    let grass_mat = assets.insert_named("meadow/mat/grass", grass_base.clone());

    let canopy_base = MaterialAsset {
        name: "MeadowCanopyMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.24, 0.56, 0.14, 1.0],
        albedo_tex: Some(leaf_cluster_tex),
        alpha_cutoff: 0.48,
        roughness: 0.82,
        metallic: 0.0,
        flags: MaterialFlags::DOUBLE_SIDED,
        coat_strength: 0.0,
        ..Default::default()
    };
    let canopy_mat = assets.insert_named("meadow/mat/canopy", canopy_base.clone());

    let bush_base = MaterialAsset {
        name: "MeadowBushMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.16, 0.44, 0.11, 1.0],
        albedo_tex: Some(leaf_cluster_tex),
        alpha_cutoff: 0.48,
        roughness: 0.84,
        metallic: 0.0,
        flags: MaterialFlags::DOUBLE_SIDED,
        coat_strength: 0.0,
        ..Default::default()
    };
    let bush_mat = assets.insert_named("meadow/mat/bush", bush_base.clone());

    let bell_mat = assets.insert_named(
        "meadow/mat/diving_bell",
        MaterialAsset {
            name: "DivingBellRustMat".into(),
            shading: ShadingModel::TOON,
            base_color: [1.0, 1.0, 1.0, 1.0],
            albedo_tex: Some(rust_tex),
            roughness: 0.54,
            metallic: 0.28,
            flags: MaterialFlags::TOP_COAT | MaterialFlags::DOUBLE_SIDED,
            coat_strength: 1.0,
            ..Default::default()
        },
    );
    let cavity_mat = assets.insert_named(
        "meadow/mat/cavity",
        MaterialAsset {
            name: "DivingBellCavityMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.04, 0.035, 0.04, 1.0],
            roughness: 0.95,
            ..Default::default()
        },
    );
    let glass_mat = assets.insert_named(
        "meadow/mat/porthole_glass",
        MaterialAsset {
            name: "PortholeGlassMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.16, 0.28, 0.34, 1.0],
            roughness: 0.14,
            metallic: 0.42,
            ..Default::default()
        },
    );
    let bark_mat = assets.insert_named(
        "meadow/mat/bark",
        MaterialAsset {
            name: "MeadowBarkMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.14, 0.10, 0.08, 1.0],
            roughness: 0.88,
            flags: MaterialFlags::TOP_COAT,
            coat_strength: 0.90,
            ..Default::default()
        },
    );
    let rock_mat = assets.insert_named(
        "meadow/mat/rock",
        MaterialAsset {
            name: "MeadowRockMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.34, 0.36, 0.40, 1.0],
            roughness: 0.82,
            displacement_tex: Some(rock_disp_tex),
            flags: MaterialFlags::TOP_COAT
                | MaterialFlags::RVT_SAMPLE_SURFACE
                | MaterialFlags::RVT_SAMPLE_HEIGHT
                | MaterialFlags::TESSELLATE_DISPLACE
                | MaterialFlags::TESSELLATE_PN
                | MaterialFlags::TESSELLATE_HEIGHT_MAP,
            coat_strength: 1.0,
            max_local_displacement: 0.11,
            displacement_center: 0.5,
            displacement_fade_px: 1.0,
            tessellation_pn_strength: 0.60,
            displacement_uv_scale: 2.0,
            tessellation_dice_rate: 2.5,
            ..Default::default()
        },
    );
    let fence_pipe_mat = assets.insert_named(
        "meadow/mat/fence_pipe",
        MaterialAsset {
            name: "MeadowFencePipeMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.28, 0.24, 0.22, 1.0],
            roughness: 0.65,
            metallic: 0.35,
            flags: MaterialFlags::TOP_COAT,
            coat_strength: 0.95,
            ..Default::default()
        },
    );
    let fence_wire_mat = assets.insert_named(
        "meadow/mat/fence_wire",
        MaterialAsset {
            name: "MeadowFenceWireMat".into(),
            shading: ShadingModel::TOON,
            base_color: [1.0, 1.0, 1.0, 1.0],
            albedo_tex: Some(fence_tex),
            alpha_cutoff: 0.45,
            roughness: 0.55,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let warn_mat = assets.insert_named(
        "meadow/mat/warn_sign",
        MaterialAsset {
            name: "WarningSignMat".into(),
            shading: ShadingModel::TOON,
            base_color: [1.0, 1.0, 1.0, 1.0],
            albedo_tex: Some(warn_tex),
            alpha_cutoff: 0.45,
            roughness: 0.48,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::TOP_COAT,
            coat_strength: 0.75,
            ..Default::default()
        },
    );
    let nowalk_mat = assets.insert_named(
        "meadow/mat/nowalk_sign",
        MaterialAsset {
            name: "NoWalkSignMat".into(),
            shading: ShadingModel::TOON,
            base_color: [1.0, 1.0, 1.0, 1.0],
            albedo_tex: Some(nowalk_tex),
            alpha_cutoff: 0.45,
            roughness: 0.48,
            flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::TOP_COAT,
            coat_strength: 0.75,
            ..Default::default()
        },
    );
    let flower_blue_mat = assets.insert_named(
        "meadow/mat/flower_blue",
        MaterialAsset {
            name: "WildflowerBlue".into(),
            shading: ShadingModel::TOON,
            base_color: [0.36, 0.56, 0.96, 1.0],
            roughness: 0.7,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let flower_yellow_mat = assets.insert_named(
        "meadow/mat/flower_yellow",
        MaterialAsset {
            name: "WildflowerYellow".into(),
            shading: ShadingModel::TOON,
            base_color: [0.96, 0.86, 0.24, 1.0],
            roughness: 0.7,
            flags: MaterialFlags::DOUBLE_SIDED,
            ..Default::default()
        },
    );
    let snow_mat = assets.insert_named(
        "meadow/mat/snowman",
        MaterialAsset {
            name: "SnowmanBodyMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.95, 0.97, 1.0, 1.0],
            roughness: 0.42,
            ..Default::default()
        },
    );
    let scarf_mat = assets.insert_named(
        "meadow/mat/scarf",
        MaterialAsset {
            name: "SnowmanScarfMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.84, 0.16, 0.12, 1.0],
            roughness: 0.72,
            ..Default::default()
        },
    );
    let pack_mat = assets.insert_named(
        "meadow/mat/backpack",
        MaterialAsset {
            name: "TravelerPackMat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.56, 0.34, 0.15, 1.0],
            roughness: 0.68,
            flags: MaterialFlags::TOP_COAT,
            coat_strength: 0.85,
            ..Default::default()
        },
    );

    // 4. Spawn Lightweight Uniform `64×64` NDAG Terrain driven by UE6 Nanite Tessellation + RVT!
    let terrain_mesh = assets.insert_named("meadow/mesh/terrain", build_meadow_terrain_mesh());
    spawn_dag_mesh(
        builder,
        "MeadowTerrain",
        DVec3::ZERO,
        Quat::IDENTITY,
        Vec3::ONE,
        terrain_mesh.id,
        terrain_mat.id,
        false,
        190.0,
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
    let branches_mesh = assets.insert_named("meadow/mesh/canopy_branches", assets::build_canopy_branches_mesh());
    let [leaf_s0, leaf_s1, leaf_s2] = assets::build_canopy_leaf_stages();
    let leaf_m0 = assets.insert_named("meadow/mesh/canopy_s0", leaf_s0);
    let leaf_m1 = assets.insert_named("meadow/mesh/canopy_s1", leaf_s1);
    let leaf_m2 = assets.insert_named("meadow/mesh/canopy_s2", leaf_s2);

    spawn_mesh(builder, "DivingBell_Hull", bell_pos, bell_rot, Vec3::ONE, bell_mesh.id, bell_mat.id, true, 8.0)?;
    spawn_mesh(builder, "DivingBell_Cavity", bell_pos, bell_rot, Vec3::ONE, cav_mesh.id, cavity_mat.id, false, 4.0)?;
    spawn_mesh(builder, "DivingBell_Glass", bell_pos, bell_rot, Vec3::ONE, glass_mesh.id, glass_mat.id, false, 4.0)?;
    spawn_mesh(builder, "DivingBell_Branches", bell_pos, bell_rot, Vec3::ONE, branches_mesh.id, bark_mat.id, true, 9.0)?;

    let canopy_e0 = spawn_mesh(builder, "DivingBell_Leaves0", bell_pos, bell_rot, Vec3::ONE, leaf_m0.id, canopy_mat.id, true, 9.0)?;
    let canopy_e1 = spawn_mesh(builder, "DivingBell_Leaves1", bell_pos, bell_rot, Vec3::ONE, leaf_m1.id, canopy_mat.id, true, 9.0)?;
    let canopy_e2 = spawn_mesh(builder, "DivingBell_Leaves2", bell_pos, bell_rot, Vec3::ONE, leaf_m2.id, canopy_mat.id, true, 9.0)?;
    let canopy_stages = [
        SeasonalProp { entity: canopy_e0, base_pos: bell_pos, base_rot: bell_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: canopy_e1, base_pos: bell_pos, base_rot: bell_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: canopy_e2, base_pos: bell_pos, base_rot: bell_rot, base_scale: Vec3::ONE },
    ];

    // Secondary half-buried rusted hull dome peeking out of the lower-right foreground hill!
    let hatch_mesh = assets.insert_named("meadow/mesh/buried_hatch", assets::build_buried_hatch_mesh());
    let hx = 5.4_f32;
    let hz = 5.4_f32;
    let hy = terrain_height(hx, hz) - 0.42;
    spawn_mesh(
        builder,
        "BuriedHullHatch",
        DVec3::new(hx as f64, hy as f64, hz as f64),
        Quat::from_euler(glam::EulerRot::YXZ, -0.5, 0.25, 0.35),
        Vec3::ONE,
        hatch_mesh.id,
        bell_mat.id,
        true,
        4.0,
    )?;

    // 6. Clothesline & 4 Colorful Fluttering Garments (left of Diving Bell!)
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
    spawn_mesh(builder, "Clothesline_PoleRope", pole_base, Quat::IDENTITY, Vec3::ONE, line_mesh.id, bark_mat.id, true, 6.0)?;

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
        let ent = spawn_mesh(
            builder,
            gname,
            gpos,
            garment_yaw,
            Vec3::ONE,
            if is_pants { pants_mesh.id } else { shirt_mesh.id },
            gmat.id,
            true,
            1.4,
        )?;
        garments.push(HangingGarment {
            entity: ent,
            base_pos: gpos,
            base_rot: garment_yaw,
            phase: idx as f32 * 1.4,
        });
    }

    // 7. Foreground Right Warning Signs (`!` Yellow Triangle + Red No-Walk Circle)
    let sx = 3.85_f32;
    let sz = 5.45_f32;
    let sy = terrain_height(sx, sz);
    let sign_base = DVec3::new(sx as f64, sy as f64, sz as f64);
    let sign_rot = Quat::from_euler(glam::EulerRot::YXZ, -0.32, 0.05, -0.09);
    let post_mesh = assets.insert_named("meadow/mesh/sign_post", assets::build_sign_post_mesh());
    let plate_tri = assets.insert_named("meadow/mesh/sign_plate_tri", assets::build_sign_plate_mesh(0.95));
    let plate_cir = assets.insert_named("meadow/mesh/sign_plate_cir", assets::build_sign_plate_mesh(0.86));
    spawn_mesh(builder, "WarningSign_Post", sign_base, sign_rot, Vec3::ONE, post_mesh.id, fence_pipe_mat.id, true, 3.0)?;
    spawn_mesh(
        builder,
        "WarningSign_YellowTri",
        sign_base + (sign_rot * Vec3::new(0.0, 2.02, 0.06)).as_dvec3(),
        sign_rot,
        Vec3::ONE,
        plate_tri.id,
        warn_mat.id,
        true,
        1.5,
    )?;
    spawn_mesh(
        builder,
        "WarningSign_NoWalk",
        sign_base + (sign_rot * Vec3::new(-0.04, 1.18, 0.06)).as_dvec3(),
        sign_rot * Quat::from_rotation_z(0.08),
        Vec3::ONE,
        plate_cir.id,
        nowalk_mat.id,
        true,
        1.5,
    )?;

    // 8. Low Bent Foreground Chain-Link Fences framing lower-left & lower-right corners cleanly!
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
        spawn_mesh(builder, &format!("FenceFrame_{i}"), fpos, frot, Vec3::ONE, fence_frame.id, fence_pipe_mat.id, true, 3.0)?;
        spawn_mesh(builder, &format!("FenceWire_{i}"), fpos, frot, Vec3::ONE, fence_wire.id, fence_wire_mat.id, false, 3.0)?;
    }

    // 9. Faceted Stylized Boulders / Rubble Clusters (left foreground, right rubble, & rolling hills)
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
        spawn_dag_mesh(
            builder,
            &format!("MeadowBoulder_{i}"),
            DVec3::new(rx as f64, ry as f64, rz as f64),
            Quat::from_rotation_y(ryaw),
            Vec3::new(rs * 1.1, rs * 0.85, rs),
            boulder_meshes[i % boulder_meshes.len()].id,
            rock_mat.id,
            true,
            rs * 2.0,
        )?;
    }

    // 10. Painterly Unified-Normal Bushes (framing far-left/right foreground + scattered meadow hills!)
    let (twig_raw, bs0_raw, bs1_raw) = assets::build_stylized_bush_meshes();
    let bush_twig_mesh = assets.insert_named("meadow/mesh/bush_twigs", twig_raw);
    let bush_s0_mesh = assets.insert_named("meadow/mesh/bush_s0", bs0_raw);
    let bush_s1_mesh = assets.insert_named("meadow/mesh/bush_s1", bs1_raw);

    let bush_spots: &[(f32, f32, f32)] = &[
        // Lush foreground framing bushes (far left & far right edges matching `step_51_shot_1.png`!)
        (-8.2, 6.2, 2.3),
        (-7.4, 4.4, 1.7),
        (7.8, 6.4, 2.5),
        (8.4, 4.2, 1.9),
        (6.4, 3.6, 1.45),
        // Midground accent bushes near boulders & Diving Bell flanks
        (-7.2, 0.6, 1.35),
        (-5.2, -4.6, 1.25),
        (3.4, -1.8, 1.20),
        (6.2, -3.2, 1.40),
        (10.5, -5.8, 1.55),
        (-10.8, -6.4, 1.60),
        // Distant rolling hill hedge clusters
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
        spawn_mesh(builder, &format!("BushTwigs_{i}"), bpos, brot, bscale, bush_twig_mesh.id, bark_mat.id, true, bs * 1.8)?;
        let e0 = spawn_mesh(builder, &format!("BushLeaf0_{i}"), bpos, brot, bscale, bush_s0_mesh.id, bush_mat.id, true, bs * 1.8)?;
        let e1 = spawn_mesh(builder, &format!("BushLeaf1_{i}"), bpos, brot, bscale, bush_s1_mesh.id, bush_mat.id, true, bs * 1.8)?;
        bush_stage0.push(SeasonalProp { entity: e0, base_pos: bpos, base_rot: brot, base_scale: bscale });
        bush_stage1.push(SeasonalProp { entity: e1, base_pos: bpos, base_rot: brot, base_scale: bscale });
    }

    // 11. Dense Painterly Meadow Grass Tufts mounted as a zero-entity GPU `FastGeoPage` Data Layer!
    //     12-bone botanical GPU wind skinning (`WIND_ANIMATED`) + GPU RVT runner trampling (`RVT_SAMPLE_HEIGHT`)
    //     replace ~650 per-frame CPU `set_world_transform` calls with O(1) GPU-driven sway & seasonal toggling.
    let mut grass_raw = assets::build_grass_tuft_mesh();
    skin_foliage_mesh(&mut grass_raw);
    let grass_mesh = assets.insert_named("meadow/mesh/grass_tuft", grass_raw);
    let flower_mesh = assets.insert_named("meadow/mesh/wildflower", assets::build_wildflower_cluster_mesh());
    let mut seed = 0x1357_9BDF_u32;
    let mut grass_page = FastGeoPage::new(IVec3::ZERO, 0);
    let mut wildflowers = Vec::new();

    for _ in 0..760 {
        // Dense velvety meadow carpet across the foreground & around the Diving Bell (`x: -11..11, z: -10..9`)
        let gx = (det_rand(&mut seed) * 2.0 - 1.0) * 10.5;
        let gz = -8.5 + det_rand(&mut seed) * 17.2;
        // Keep interior footprint of the Diving Bell & buried hatch clean
        let d_bell = ((gx - bell_x).powi(2) + (gz - bell_z).powi(2)).sqrt();
        if d_bell < 3.15 {
            continue;
        }
        let d_hatch = ((gx - hx).powi(2) + (gz - hz).powi(2)).sqrt();
        if d_hatch < 1.85 {
            continue;
        }
        // Thin dense grass along the curved RVT footpath centerline so the zero-overdraw dirt path
        // & RVT grass-to-dirt edge fusion read clearly in Summer/Autumn.
        let path_z = 2.45 + 0.38 * gx + 0.045 * gx * gx;
        if (-3.4..=4.6).contains(&gx) && (gz - path_z).abs() < 0.78 && det_rand(&mut seed) < 0.82 {
            continue;
        }
        let gy = terrain_height(gx, gz) - 0.03;
        let gn = terrain_normal(gx, gz);
        let align = Quat::from_rotation_arc(Vec3::Y, gn);
        let yaw = Quat::from_rotation_y(det_rand(&mut seed) * TAU);
        let base_rot = align * yaw;
        let sc = 0.85 + det_rand(&mut seed) * 0.55;
        let base_scale = Vec3::new(sc * 1.18, sc, sc * 1.18);
        let base_pos = DVec3::new(gx as f64, gy as f64, gz as f64);
        let _phase = det_rand(&mut seed);
        grass_page.instances.push(FastGeoInstance {
            world_position: base_pos,
            rotation: base_rot,
            scale: base_scale,
            mesh: grass_mesh.id,
            material: grass_mat.id,
            assembly: AssetId::INVALID,
            tint: [1.0; 4],
            tags: T::VISIBLE | T::TRADITIONAL_MESH | T::WIND_ANIMATED,
            bounds_radius: 1.2,
            max_draw_distance_m: 260.0,
        });
    }
    grass_page.compact_clusters(128.0, FastGeoTransformMode::Auto);
    builder
        .world()
        .define_data_layer(MEADOW_GRASS_LAYER, "MeadowGrass");
    builder.world().add_data_layer_content(
        MEADOW_GRASS_LAYER,
        DataLayerEntry {
            coord: IVec3::ZERO,
            fast_geo: Some(Arc::new(grass_page)),
            entities: Vec::new(),
        },
    );
    builder
        .world()
        .set_data_layer_state(MEADOW_GRASS_LAYER, DataLayerState::Activated)?;

    // Scattered Summer blue & sunshine-yellow wildflowers in the foreground meadow!
    for i in 0..115 {
        let fx = (det_rand(&mut seed) * 2.0 - 1.0) * 7.8;
        let fz = -2.0 + det_rand(&mut seed) * 10.0;
        let d_bell = ((fx - bell_x).powi(2) + (fz - bell_z).powi(2)).sqrt();
        if d_bell < 3.3 {
            continue;
        }
        let fy = terrain_height(fx, fz);
        let fpos = DVec3::new(fx as f64, fy as f64, fz as f64);
        let frot = Quat::from_rotation_y(det_rand(&mut seed) * TAU);
        let fscale = Vec3::splat(0.85 + det_rand(&mut seed) * 0.65);
        let mat_id = if i % 3 == 0 { flower_yellow_mat.id } else { flower_blue_mat.id };
        let ent = spawn_mesh(builder, &format!("Wildflower_{i}"), fpos, frot, fscale, flower_mesh.id, mat_id, false, 0.6)?;
        wildflowers.push(SeasonalProp { entity: ent, base_pos: fpos, base_rot: frot, base_scale: fscale });
    }

    // 11b. Live UE 5.10 PCG `HiGen` -> Zero-Entity `FastGeoPage` rolling-hill stone micro-scatter
    //      populating distant hilltops around the camera outside the foreground hero clearing.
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
    let mut higen_catalog = std::collections::HashMap::new();
    higen_catalog.insert(
        1,
        HiGenAssetSpec {
            mesh: boulder_meshes[0].id,
            material: rock_mat.id,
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
        Arc::new(MeadowHillSurface {
            bell_xz: [bell_x, bell_z],
        }),
        higen_catalog,
    ));

    // 12. Winter-Only Snowman + Red Scarf + Traveler's Backpack right beside Diving Bell base!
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

    let sm_e0 = spawn_mesh(builder, "WinterSnowman_Body", sm_pos, sm_rot, Vec3::ONE, sm_body.id, snow_mat.id, true, 1.5)?;
    let sm_e1 = spawn_mesh(builder, "WinterSnowman_Scarf", sm_pos, sm_rot, Vec3::ONE, sm_scarf.id, scarf_mat.id, true, 1.5)?;
    let pk_e = spawn_mesh(builder, "WinterTraveler_Backpack", pk_pos, pk_rot, Vec3::ONE, pack_mesh.id, pack_mat.id, true, 1.2)?;
    builder.world().set_visible(sm_e0, false);
    builder.world().set_visible(sm_e1, false);
    builder.world().set_visible(pk_e, false);
    let winter_props = vec![
        SeasonalProp { entity: sm_e0, base_pos: sm_pos, base_rot: sm_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: sm_e1, base_pos: sm_pos, base_rot: sm_rot, base_scale: Vec3::ONE },
        SeasonalProp { entity: pk_e, base_pos: pk_pos, base_rot: pk_rot, base_scale: Vec3::ONE },
    ];

    // 13. Spawn Stylized UAF Explorer Character & Register UE6 Niagara Weather VFX!
    let clock = Arc::new(MeadowClock::new());
    let runner_ent = spawn_stylized_runner(builder, assets_root, Arc::clone(&clock))?;

    let mut vfx = VfxWorld::new();
    let vfx_pollen = vfx.register_system(season::summer_pollen_vfx());
    let vfx_leaves = vfx.register_system(season::autumn_leaves_vfx());
    let vfx_snow = vfx.register_system(season::winter_snowfall_vfx());
    let vfx_step_puff = vfx.register_system(season::winter_footstep_puff_vfx());
    builder.world().insert_resource(vfx);

    // 14. Install Central `SeasonController` ECS System (`Phase::LateTransform`)
    let mut controller = SeasonController::new(SeasonControllerDesc {
        clock,
        assets,
        materials: SeasonalMaterials {
            terrain_id: terrain_mat.id,
            terrain_base,
            grass_id: grass_mat.id,
            grass_base,
            canopy_id: canopy_mat.id,
            canopy_base,
            bush_id: bush_mat.id,
            bush_base,
        },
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
