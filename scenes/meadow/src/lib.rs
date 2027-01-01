//! Daylight mixed woodland (`--scene forest`) and seasonal Diving Bell Meadow (`--scene meadow`).
//! The meadow recreates the UE5 stylized full-pipeline workflow in Rust, Vulkan and Slang
//! (`BV1FHCczFEpZ`): painterly soft-cel shading, Saturated Penumbra post-process,
//! Ramp-shaded towering Ghibli cumulus clouds, unified-normal leaf canopies with 3-stage
//! seasonal shedding, world-space grass color patches, real-time character grass flattening
//! & winter snow footprints, and GPU Niagara seasonal weather VFX.

mod assets;
mod forest;
mod higen;
mod landmarks;
mod materials;
mod runner;
mod season;
mod terrain;
mod textures;

use anyhow::Result;
use engine_render_api::{
    GpuAtmosphereParams, RvtConfig, RvtMaterialType, RvtVolumeDesc, RvtVolumeId, RvtWorld,
};
use engine_sim::authoring::{
    AssetId, BodyKind, ColliderShape, DrawDistance, EntityId, EntitySpawnDesc, EntityTags as T,
    LightComponent, Phase, PhysicsBodySpawn, VfxWorld,
};
use engine_sim::scene::{CelestialFrame, SceneBuilder, SceneClock, SceneRegistry};
use glam::{DVec3, Quat, Vec3};
use higen::install_meadow_grass_and_higen;
use materials::register_meadow_materials;
use runner::spawn_stylized_runner;
use season::{MeadowClock, SeasonController, SeasonControllerDesc, SeasonalProp};
use std::{path::Path, sync::Arc};
use terrain::build_meadow_terrain_mesh;

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("meadow", build, |eye| eye)?;
    registry.register("forest", forest::build, |eye| eye)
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

fn sun_direction() -> Vec3 {
    Vec3::new(-0.78, 0.46, 0.42).normalize()
}

fn sample_meadow_sky(hour: f32) -> CelestialFrame {
    CelestialFrame {
        hour,
        phase: "Stylized Meadow Sun",
        true_sun_dir: sun_direction(),
        true_moon_dir: Vec3::new(0.4, 0.5, -0.7).normalize(),
        exposure_ev: -0.65,
        wind_strength: 0.68,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PropPose {
    pub pos: DVec3,
    pub rot: Quat,
    pub scale: Vec3,
}

impl PropPose {
    #[inline]
    pub(crate) fn new(pos: DVec3, rot: Quat, scale: Vec3) -> Self {
        Self { pos, rot, scale }
    }

    #[inline]
    pub(crate) fn unit(pos: DVec3, rot: Quat) -> Self {
        Self {
            pos,
            rot,
            scale: Vec3::ONE,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PropVisual {
    pub mesh: AssetId,
    pub material: AssetId,
    pub cast_shadow: bool,
    pub bounds_radius: f32,
}

pub(crate) fn spawn_prop(
    builder: &mut SceneBuilder,
    name: &str,
    pose: PropPose,
    visual: PropVisual,
    movable: bool,
) -> Result<EntityId> {
    let mut tags = T::VISIBLE | T::CLUSTER_LOD | T::PERSISTENT;
    if movable {
        tags |= T::MOVABLE;
    }
    if visual.cast_shadow {
        tags |= T::CAST_SHADOW;
    }
    let id = builder.world().spawn(EntitySpawnDesc {
        name: name.to_owned(),
        world_position: pose.pos,
        rotation: pose.rot,
        scale: pose.scale,
        mesh: visual.mesh,
        material: visual.material,
        tags,
        bounds_radius: visual.bounds_radius,
        ..Default::default()
    })?;
    builder
        .world()
        .insert_component(id, DrawDistance::new(260.0, 380.0).unwrap());
    Ok(id)
}

pub(crate) fn spawn_seasonal_prop(
    builder: &mut SceneBuilder,
    name: &str,
    pose: PropPose,
    visual: PropVisual,
) -> Result<SeasonalProp> {
    let entity = spawn_prop(builder, name, pose, visual, true)?;
    Ok(SeasonalProp {
        entity,
        base_pos: pose.pos,
        base_rot: pose.rot,
        base_scale: pose.scale,
    })
}

fn install_environment(builder: &mut SceneBuilder) -> Result<()> {
    // Initial Summer stylized sky, penumbra post-process, and world surface config
    let surface = season::palette::summer_surface();
    builder.render_config().world_surface = surface;
    builder.world().insert_resource(surface);
    // Airglow is disabled (horizon_haze.w = 0). Animate the visible horizon
    // via the stylized ramp only, keeping physical sky and display history valid.
    builder.render_config().atmosphere = GpuAtmosphereParams {
        aerial_and_airglow: [0.66, 0.88, 0.98, 0.22],
        horizon_haze: [36.0, 145.0, 80.0, 0.0],
        cloud_layer: [1250.0, 320.0, 0.0, 1.6],
        cloud_wind: [4.0, 1.0, 6200.0, 0.95],
        atmosphere_globals: [0.18, 0.0, 0.0, 0.0],
    };
    builder.render_config().stylized = season::stylized_params(0.0, 0.0, 0.0);
    builder.render_config().options.particles = engine_sim::ParticleMode::Off;
    builder.render_config().options.pcg = engine_sim::PcgMode::Off;
    builder.render_config().options.clouds = engine_sim::CloudMode::Clear;

    // Dramatic 3/4 upper-left raking directional sunlight + static physics arena floor
    builder.world().spawn(EntitySpawnDesc {
        name: "MeadowSun".into(),
        tags: T::PERSISTENT | T::LIGHT,
        rotation: LightComponent::aiming_rotation(-sun_direction()),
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
        shape: ColliderShape::Box {
            half_extents: [140.0, 0.25, 140.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.85,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });

    Ok(())
}

fn install_rvt(builder: &mut SceneBuilder) -> RvtVolumeId {
    // Register systematic Runtime Virtual Texture (`256m × 256m`, `8192²`) & procedural materials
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

    rvt_vol
}

fn build(builder: &mut SceneBuilder, assets_root: &Path, _count: usize) -> Result<SceneClock> {
    let assets = builder.assets();

    install_environment(builder)?;
    let rvt_vol = install_rvt(builder);
    let mats = register_meadow_materials(&assets);

    // Spawn Lightweight Uniform `64×64` NDAG Terrain driven by UE6 Nanite Tessellation + RVT
    let terrain_mesh = assets.insert_named("meadow/mesh/terrain", build_meadow_terrain_mesh());
    spawn_prop(
        builder,
        "MeadowTerrain",
        PropPose::unit(DVec3::ZERO, Quat::IDENTITY),
        PropVisual {
            mesh: terrain_mesh.id,
            material: mats.terrain_id,
            cast_shadow: false,
            bounds_radius: 190.0,
        },
        false,
    )?;

    let bell = landmarks::spawn_bell(builder, &mats)?;
    let garments = landmarks::spawn_clothesline(builder, &mats, bell.position, bell.rotation)?;
    landmarks::spawn_signs_and_fences(builder, &mats)?;
    let scatter_mesh = landmarks::spawn_boulders(builder, &mats)?;
    let (bush_stage0, bush_stage1) = landmarks::spawn_bushes(builder, &mats)?;
    let wildflowers = install_meadow_grass_and_higen(
        builder,
        &mats,
        landmarks::BELL_XZ,
        landmarks::HATCH_XZ,
        scatter_mesh,
    )?;
    let winter_props = landmarks::spawn_winter_props(builder, &mats)?;

    // Spawn Stylized UAF Explorer Character & Register UE6 Niagara Weather VFX
    let clock = Arc::new(MeadowClock::new());
    let runner_ent = spawn_stylized_runner(builder, assets_root, Arc::clone(&clock))?;

    let mut vfx = VfxWorld::new();
    let vfx_pollen = vfx.register_system(season::summer_pollen_vfx());
    let vfx_leaves = vfx.register_system(season::autumn_leaves_vfx());
    let vfx_snow = vfx.register_system(season::winter_snowfall_vfx());
    let vfx_step_puff = vfx.register_system(season::winter_footstep_puff_vfx());
    builder.world().insert_resource(vfx);

    // Install Central `SeasonController` ECS System (`Phase::LateTransform`)
    let mut controller = SeasonController::new(
        SeasonControllerDesc {
            clock,
            rvt_vol,
            runner_entity: runner_ent,
            canopy_stages: bell.canopy,
            bush_stage0,
            bush_stage1,
            wildflowers,
            garments,
            winter_props,
            vfx_pollen,
            vfx_leaves,
            vfx_snow,
            vfx_step_puff,
        },
        builder.world(),
    );
    let sys_id = builder.systems().add(move |world, ctx, _cmds| {
        controller.tick(world, ctx.time.game_end_s, ctx.dt());
    });
    builder.systems().set_name(sys_id, "MeadowSeasonController");
    builder.systems().set_phase(sys_id, Phase::LateTransform);

    println!(
        "Stylized Meadow | Diving Bell + 3-Season Controller + Interactive Grass/Snow + Niagara Weather ready"
    );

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
