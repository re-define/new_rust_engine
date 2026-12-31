//! Built-in data-driven `"project"` studio scene builder and folder scaffolding (`scene.json` + `assets/`).

use super::super::{
    CelestialFrame, SCENE_MANIFEST, SceneBuilder, SceneClock, SceneRegistry, manifest::Manifest,
};
use anyhow::{Context, Result, ensure};
use engine_assets::{MaterialAsset, MeshAsset, MeshFlags, ShadingModel, TextureAsset};
use engine_core::EntityTags as T;
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_world::{EntitySpawnDesc, LightComponent};
use glam::{DVec3, Quat, Vec3};
use std::path::{Path, PathBuf};

fn sample_project_sky(hour: f32) -> CelestialFrame {
    let angle = ((hour - 6.0) / 12.0 * std::f32::consts::PI).clamp(0.15, 2.99);
    let sun = Vec3::new(-angle.cos() * 0.72, angle.sin().max(0.18), 0.48).normalize();
    let phase = if !(6.0..=19.0).contains(&hour) {
        "Night Studio"
    } else if hour < 9.0 {
        "Morning"
    } else if hour < 16.0 {
        "Daylight"
    } else {
        "Golden Hour"
    };
    CelestialFrame {
        hour,
        phase,
        true_sun_dir: sun,
        true_moon_dir: Vec3::new(0.4, 0.6, -0.68).normalize(),
        exposure_ev: -0.35,
        wind_strength: 0.45,
    }
}

fn build_project_floor_mesh() -> MeshAsset {
    let half = 36.0f32;
    let mut m = MeshAsset {
        name: "project_studio_floor".into(),
        positions: vec![
            [-half, 0.0, -half],
            [-half, 0.0, half],
            [half, 0.0, half],
            [half, 0.0, -half],
        ],
        normals: vec![[0.0, 1.0, 0.0]; 4],
        uvs: vec![[0.0, 0.0], [0.0, 36.0], [36.0, 36.0], [36.0, 0.0]],
        joints: Vec::new(),
        weights: Vec::new(),
        indices: vec![0, 1, 2, 0, 2, 3],
        bounds_center: [0.0; 3],
        bounds_radius: half * 1.42,
        flags: MeshFlags::DAG_ELIGIBLE,
        bake_surface: None,
    };
    m.compute_bounds();
    m
}

fn build_project_grid_texture() -> TextureAsset {
    let size = 128u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let major = x < 3 || y < 3;
            let minor = (x % 32) == 0 || (y % 32) == 0;
            let checker = ((x / 64) + (y / 64)) & 1 == 0;
            let (r, g, b) = if major {
                (92, 108, 128)
            } else if minor {
                (66, 76, 90)
            } else if checker {
                (54, 60, 70)
            } else {
                (47, 52, 62)
            };
            let i = ((y * size + x) * 4) as usize;
            rgba[i] = r;
            rgba[i + 1] = g;
            rgba[i + 2] = b;
            rgba[i + 3] = 255;
        }
    }
    TextureAsset::new("project_floor_grid", size, size, true, rgba)
}

fn build_generic_project(
    builder: &mut SceneBuilder<'_>,
    _assets_root: &Path,
    _npcs: usize,
) -> Result<SceneClock> {
    let assets = builder.assets();
    builder.render_config().options.particles = engine_render_api::ParticleMode::Off;
    builder.render_config().options.pcg = engine_render_api::PcgMode::Off;

    let sun_dir = Vec3::new(-0.62, 0.68, 0.38).normalize();
    builder.world().spawn(EntitySpawnDesc {
        name: "ProjectSun".into(),
        tags: T::PERSISTENT | T::LIGHT,
        rotation: LightComponent::aiming_rotation(-sun_dir),
        light: Some(
            LightComponent::directional([1.0, 0.96, 0.90], 8.5, 0.55, 0.0).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;

    let floor_tex = assets.insert_named("project::floor_grid_tex", build_project_grid_texture());
    let floor_mat = assets.insert_named(
        "project::floor_mat",
        MaterialAsset {
            name: "ProjectStudioFloor".into(),
            shading: ShadingModel::PBR,
            base_color: [1.0, 1.0, 1.0, 1.0],
            roughness: 0.72,
            metallic: 0.04,
            albedo_tex: Some(floor_tex),
            ..Default::default()
        },
    );
    let floor_mesh = assets.insert_named("project::floor_mesh", build_project_floor_mesh());
    let floor_ent = builder.world().spawn(EntitySpawnDesc {
        name: "ProjectFloor".into(),
        world_position: DVec3::ZERO,
        mesh: floor_mesh.id,
        material: floor_mat.id,
        tags: T::PERSISTENT | T::VISIBLE | T::CLUSTER_LOD | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        bounds_radius: 52.0,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity: floor_ent,
        position: DVec3::new(0.0, -0.25, 0.0),
        rotation: Quat::IDENTITY,
        kind: BodyKind::Static,
        shape: engine_assets::ColliderShape::Box {
            half_extents: [40.0, 0.25, 40.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.85,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });

    Ok(SceneClock {
        hour: 15.2,
        cycle_seconds: 0.0,
        audit_shots: &[],
        video_cycle_multiplier: 1.0,
        sky: sample_project_sky,
    })
}

const PROJECT_BUILDER: &str = "project";

/// Register the built-in data-driven `"project"` builder so any folder with `scene.json`
/// can load local and external assets without custom Rust code.
pub fn register_project_builder(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register(PROJECT_BUILDER, build_generic_project, |eye| eye)
}

/// Scaffold a brand-new folder-based scene project (`<dir>/scene.json` + `<dir>/assets/`).
pub fn create_new_project(dir: &Path, title: &str) -> Result<PathBuf> {
    let title = title.trim();
    ensure!(!title.is_empty(), "project title cannot be empty");
    std::fs::create_dir_all(dir.join("assets"))
        .with_context(|| format!("create scene project directory {}", dir.display()))?;
    let manifest_path = dir.join(SCENE_MANIFEST);
    ensure!(
        !manifest_path.exists(),
        "{SCENE_MANIFEST} already exists in {}",
        dir.display()
    );
    let spec = serde_json::json!({
        "version": Manifest::VERSION,
        "builder": PROJECT_BUILDER,
        "title": title,
        "npcs": 0,
        "asset_roots": ["assets"],
        "assets": [],
        "placements": [],
        "camera": {
            "tour_seconds": 16.0,
            "fly_speed": 8.0,
            "fov_y_degrees": 55.0,
            "near": 0.065,
            "keys": [
                {"t": 0.0, "eye": [5.5, 3.2, 7.5], "target": [0.0, 1.2, 0.0]},
                {"t": 0.5, "eye": [-5.5, 3.2, 7.5], "target": [0.0, 1.2, 0.0]},
                {"t": 1.0, "eye": [5.5, 3.2, 7.5], "target": [0.0, 1.2, 0.0]}
            ]
        }
    });
    let text = serde_json::to_string_pretty(&spec)?;
    std::fs::write(&manifest_path, text)
        .with_context(|| format!("write {}", manifest_path.display()))?;
    Ok(manifest_path)
}
