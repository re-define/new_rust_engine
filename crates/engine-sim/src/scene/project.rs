//! Data-driven scene project folders (`builder: "project"`), local/external asset reference
//! resolution, live asset import/copy/placement, and manifest scaffolding.

use super::{SceneBuilder, SceneClock, SceneRegistry};
use crate::scene::CelestialFrame;
use anyhow::{Context, Result, ensure};
use engine_assets::{
    AssetRegistry, GltfSceneData, MaterialAsset, MeshAsset, MeshFlags, ShadingModel, TextureAsset,
    gltf_loader::load_image_texture, load_gltf_scene, primitives,
};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags as T};
use engine_physics::{BodyKind, PhysicsBodySpawn};
use engine_telemetry::AssetOriginKind;
use engine_world::{EntitySpawnDesc, LightComponent, World};
use glam::{DVec3, EulerRot, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

fn default_true() -> bool {
    true
}

fn default_scale_one() -> [f32; 3] {
    [1.0, 1.0, 1.0]
}

/// Declared asset kind in a scene project's `scene.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SceneAssetKind {
    #[default]
    Auto,
    Model,
    Texture,
}

impl SceneAssetKind {
    pub fn resolve(self, path: &Path) -> Self {
        if self != Self::Auto {
            return self;
        }
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("glb" | "gltf") => Self::Model,
            _ => Self::Texture,
        }
    }
}

/// One local or external asset reference declared inside a scene project's `scene.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneAssetEntry {
    pub id: String,
    pub path: PathBuf,
    #[serde(default)]
    pub kind: SceneAssetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shading: Option<String>,
    #[serde(default = "default_true")]
    pub srgb: bool,
}

/// One placed instance referencing a declared [`SceneAssetEntry`] inside `scene.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenePlacement {
    pub name: String,
    pub asset: String,
    #[serde(default)]
    pub position: [f64; 3],
    #[serde(default)]
    pub rotation_deg: [f32; 3],
    #[serde(default = "default_scale_one")]
    pub scale: [f32; 3],
    #[serde(default = "default_true")]
    pub cast_shadow: bool,
}

/// Runtime payload produced by loading one [`SceneAssetEntry`] into [`AssetRegistry`].
#[derive(Clone)]
pub enum LoadedProjectAsset {
    Model {
        scene: std::sync::Arc<GltfSceneData>,
    },
    Texture {
        handle: AssetHandle<TextureAsset>,
        /// Auto-created textured showcase material so imported textures can also be placed on a card.
        preview_material: AssetHandle<MaterialAsset>,
        preview_mesh: AssetHandle<MeshAsset>,
    },
}

impl LoadedProjectAsset {
    pub fn owns_asset_id(&self, id: AssetId) -> bool {
        match self {
            Self::Model { scene } => {
                scene.instances.iter().any(|inst| {
                    inst.mesh.id == id
                        || inst.material.id == id
                        || inst.skeleton.is_some_and(|s| s.id == id)
                }) || scene.skeletons.iter().any(|s| s.id == id)
            }
            Self::Texture {
                handle,
                preview_material,
                preview_mesh,
            } => handle.id == id || preview_material.id == id || preview_mesh.id == id,
        }
    }
}

/// World resource holding live loaded handles for declared project assets so the Studio UI
/// can spawn new placements or query manifest bindings at runtime.
#[derive(Default)]
pub struct ProjectAssetBindings {
    pub entries: HashMap<String, LoadedProjectAsset>,
}

/// Normalize a path for clean cross-platform display & storage (`\` -> `/`).
fn display_path_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Resolve an asset reference path against:
/// 1. absolute path directly,
/// 2. scene project directory (`scene_dir/path`),
/// 3. project `asset_roots` (relative to `scene_dir` or absolute),
/// 4. workspace/global `assets_root`.
pub fn resolve_asset_path(
    scene_dir: &Path,
    asset_roots: &[PathBuf],
    global_assets: &Path,
    raw: &Path,
) -> PathBuf {
    if raw.is_absolute() {
        return raw.to_path_buf();
    }
    let direct = scene_dir.join(raw);
    if direct.exists() {
        return direct;
    }
    for root in asset_roots {
        let base = if root.is_absolute() {
            root.clone()
        } else {
            scene_dir.join(root)
        };
        let candidate = base.join(raw);
        if candidate.exists() {
            return candidate;
        }
    }
    let global_candidate = global_assets.join(raw);
    if global_candidate.exists() {
        return global_candidate;
    }
    direct
}

/// Classify whether a disk path lies inside `scene_dir` (`Local`) or outside (`External`),
/// returning `(origin, human_display_path)`.
pub fn classify_asset_origin(
    source_path: Option<&Path>,
    scene_dir: &Path,
) -> (AssetOriginKind, Option<String>) {
    let canon_dir = canonicalize_base(scene_dir);
    classify_asset_origin_with_base(source_path, &canon_dir)
}

pub(crate) fn canonicalize_base(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| clean_lexical(dir))
}

pub(crate) fn classify_asset_origin_with_base(
    source_path: Option<&Path>,
    canon_dir: &Path,
) -> (AssetOriginKind, Option<String>) {
    let Some(path) = source_path else {
        return (AssetOriginKind::Procedural, None);
    };
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            clean_lexical(path)
        } else {
            clean_lexical(&canon_dir.join(path))
        }
    });
    if let Ok(rel) = canon_path.strip_prefix(canon_dir) {
        (AssetOriginKind::Local, Some(display_path_string(rel)))
    } else {
        (
            AssetOriginKind::External,
            Some(display_path_string(&canon_path)),
        )
    }
}

fn clean_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(c.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Normalize an asset file path for writing into `scene.json`:
/// inside `scene_dir` -> clean relative path; outside `scene_dir` -> canonical external path.
pub fn normalize_manifest_path(path: &Path, scene_dir: &Path) -> PathBuf {
    let canon_dir = std::fs::canonicalize(scene_dir).unwrap_or_else(|_| clean_lexical(scene_dir));
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| clean_lexical(path));
    if let Ok(rel) = canon_path.strip_prefix(&canon_dir) {
        PathBuf::from(display_path_string(rel))
    } else {
        PathBuf::from(display_path_string(&canon_path))
    }
}

/// Derive a clean logical asset ID from a file stem (ASCII alphanumerics + `_`).
pub fn infer_asset_id(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    let mut out = String::with_capacity(stem.len());
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "asset".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Copy an external asset file into `<scene_dir>/assets/` (returning the scene-relative path).
/// If the file is already inside `scene_dir`, returns its existing relative path without copying.
/// For `.gltf` JSON assets, sibling relative `.bin`/image URIs are copied alongside it.
pub fn copy_asset_into_project(src: &Path, scene_dir: &Path) -> Result<PathBuf> {
    ensure!(src.is_file(), "asset file does not exist: {}", src.display());
    let canon_dir = std::fs::canonicalize(scene_dir).unwrap_or_else(|_| clean_lexical(scene_dir));
    let canon_src = std::fs::canonicalize(src).unwrap_or_else(|_| clean_lexical(src));
    if let Ok(rel) = canon_src.strip_prefix(&canon_dir) {
        return Ok(PathBuf::from(display_path_string(rel)));
    }

    let assets_dir = scene_dir.join("assets");
    std::fs::create_dir_all(&assets_dir)
        .with_context(|| format!("create {}", assets_dir.display()))?;
    let file_name = src
        .file_name()
        .context("asset path has no file name")?
        .to_os_string();
    let mut dst = assets_dir.join(&file_name);
    if dst.exists() {
        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
        for idx in 1u32..1000 {
            let candidate = if ext.is_empty() {
                assets_dir.join(format!("{stem}_{idx}"))
            } else {
                assets_dir.join(format!("{stem}_{idx}.{ext}"))
            };
            if !candidate.exists() {
                dst = candidate;
                break;
            }
        }
    }
    std::fs::copy(src, &dst)
        .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;

    // Copy sibling relative buffer/image URIs referenced by JSON `.gltf` files.
    if src
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gltf"))
        && let (Some(src_parent), Ok(raw)) = (src.parent(), std::fs::read(src))
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&raw)
    {
        for section in ["buffers", "images"] {
            if let Some(items) = val.get(section).and_then(|v| v.as_array()) {
                for item in items {
                    if let Some(uri) = item.get("uri").and_then(|u| u.as_str())
                        && !uri.starts_with("data:")
                        && !uri.contains("://")
                    {
                        let rel_uri = Path::new(uri);
                        ensure!(
                            !rel_uri.is_absolute()
                                && rel_uri
                                    .components()
                                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
                            "refusing unsafe glTF sibling URI {:?} in {}",
                            uri,
                            src.display()
                        );
                        let dep_src = src_parent.join(rel_uri);
                        let dep_dst = assets_dir.join(rel_uri);
                        if dep_src.is_file() && !dep_dst.exists() {
                            if let Some(parent) = dep_dst.parent() {
                                std::fs::create_dir_all(parent).with_context(|| {
                                    format!("create glTF asset dir {}", parent.display())
                                })?;
                            }
                            std::fs::copy(&dep_src, &dep_dst).with_context(|| {
                                format!(
                                    "copy glTF dependency {} -> {}",
                                    dep_src.display(),
                                    dep_dst.display()
                                )
                            })?;
                        }
                    }
                }
            }
        }
    }

    let rel = dst
        .strip_prefix(scene_dir)
        .unwrap_or(&dst);
    Ok(PathBuf::from(display_path_string(rel)))
}

/// Load one declared [`SceneAssetEntry`] into [`AssetRegistry`] (recording exact source path).
pub fn load_declared_asset(
    registry: &AssetRegistry,
    scene_dir: &Path,
    asset_roots: &[PathBuf],
    global_assets: &Path,
    entry: &SceneAssetEntry,
) -> Result<LoadedProjectAsset> {
    let resolved = resolve_asset_path(scene_dir, asset_roots, global_assets, &entry.path);
    ensure!(
        resolved.is_file(),
        "scene asset '{}' not found at {}",
        entry.id,
        resolved.display()
    );
    let kind = entry.kind.resolve(&resolved);
    match kind {
        SceneAssetKind::Model => {
            let shading = entry
                .shading
                .as_deref()
                .and_then(ShadingModel::from_name)
                .unwrap_or(ShadingModel::PBR);
            let scene = load_gltf_scene(registry, &format!("project::{}", entry.id), &resolved, shading)
                .with_context(|| format!("load model asset '{}'", entry.id))?;
            Ok(LoadedProjectAsset::Model {
                scene: std::sync::Arc::new(scene),
            })
        }
        SceneAssetKind::Texture | SceneAssetKind::Auto => {
            let key = format!("project::tex::{}", entry.id);
            let handle = load_image_texture(registry, &key, &resolved, entry.srgb)
                .with_context(|| format!("load texture asset '{}'", entry.id))?;
            let mat = registry.insert_named_from_path(
                &format!("project::tex_mat::{}", entry.id),
                &resolved,
                MaterialAsset {
                    name: format!("{}_card", entry.id),
                    shading: ShadingModel::PBR,
                    base_color: [1.0, 1.0, 1.0, 1.0],
                    roughness: 0.45,
                    metallic: 0.0,
                    albedo_tex: Some(handle),
                    flags: engine_assets::MaterialFlags::DOUBLE_SIDED,
                    ..Default::default()
                },
            );
            let mut quad = primitives::unit_cube();
            quad.name = format!("{}_card_mesh", entry.id);
            quad.flags = MeshFlags::DAG_ELIGIBLE;
            let mesh = registry.insert_named(&format!("project::tex_mesh::{}", entry.id), quad);
            Ok(LoadedProjectAsset::Texture {
                handle,
                preview_material: mat,
                preview_mesh: mesh,
            })
        }
    }
}

/// Spawn world entities for a [`ScenePlacement`] from its [`LoadedProjectAsset`].
pub fn spawn_placement(
    world: &mut World,
    assets: &AssetRegistry,
    placement: &ScenePlacement,
    loaded: &LoadedProjectAsset,
) -> Result<Vec<EntityId>> {
    let base_pos = DVec3::from_array(placement.position);
    let base_rot = Quat::from_euler(
        EulerRot::XYZ,
        placement.rotation_deg[0].to_radians(),
        placement.rotation_deg[1].to_radians(),
        placement.rotation_deg[2].to_radians(),
    );
    let base_scale = Vec3::from_array(placement.scale);
    let mut tags = T::VISIBLE | T::PERSISTENT | T::CLUSTER_LOD;
    if placement.cast_shadow {
        tags |= T::CAST_SHADOW;
    }

    let mut spawned = Vec::new();
    match loaded {
        LoadedProjectAsset::Model { scene, .. } => {
            for (idx, inst) in scene.instances.iter().enumerate() {
                let (s, r, t) = inst.transform.to_scale_rotation_translation();
                let world_pos = base_pos + (base_rot * (base_scale * t)).as_dvec3();
                let world_rot = (base_rot * r).normalize();
                let world_scale = base_scale * s;
                let mesh_r = assets
                    .get(inst.mesh)
                    .map_or(1.0, |m| m.bounds_radius.max(0.25));
                let bounds_radius = mesh_r * world_scale.abs().max_element().max(0.1);
                let name = if scene.instances.len() == 1 {
                    placement.name.clone()
                } else {
                    format!("{}::{}#{}", placement.name, inst.name, idx)
                };
                let id = world.spawn(EntitySpawnDesc {
                    name,
                    world_position: world_pos,
                    rotation: world_rot,
                    scale: world_scale,
                    mesh: inst.mesh.id,
                    material: inst.material.id,
                    skeleton: inst.skeleton.map_or(AssetId::INVALID, |sk| sk.id),
                    tags,
                    bounds_radius,
                    ..Default::default()
                })?;
                spawned.push(id);
            }
        }
        LoadedProjectAsset::Texture {
            preview_material,
            preview_mesh,
            ..
        } => {
            let id = world.spawn(EntitySpawnDesc {
                name: placement.name.clone(),
                world_position: base_pos + DVec3::new(0.0, 1.0, 0.0),
                rotation: base_rot,
                scale: Vec3::new(base_scale.x * 2.0, base_scale.y * 2.0, base_scale.z * 0.08),
                mesh: preview_mesh.id,
                material: preview_material.id,
                tags,
                bounds_radius: 2.0 * base_scale.abs().max_element().max(0.25),
                ..Default::default()
            })?;
            spawned.push(id);
        }
    }
    Ok(spawned)
}

/// Spawn one standalone mesh asset directly into the live world (e.g. from the Studio Asset Manager).
pub fn spawn_single_mesh_instance(
    world: &mut World,
    assets: &AssetRegistry,
    mesh_id: AssetId,
    material_id: Option<AssetId>,
    name: String,
    world_position: DVec3,
) -> Result<EntityId> {
    let mesh = assets
        .get(AssetHandle::<MeshAsset>::new(mesh_id))
        .context("mesh asset not found")?;
    let mat_id = match material_id {
        Some(id) if assets.get(AssetHandle::<MaterialAsset>::new(id)).is_some() => id,
        _ => assets
            .insert_named(
                "project::default_placed_mat",
                MaterialAsset {
                    name: "StudioPlacedDefault".into(),
                    base_color: [0.78, 0.80, 0.84, 1.0],
                    roughness: 0.48,
                    metallic: 0.05,
                    ..Default::default()
                },
            )
            .id,
    };
    let mut tags = T::VISIBLE | T::PERSISTENT | T::CAST_SHADOW;
    if mesh.flags.contains(MeshFlags::DAG_ELIGIBLE) {
        tags |= T::CLUSTER_LOD;
    }
    world.spawn(EntitySpawnDesc {
        name,
        world_position,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
        mesh: mesh_id,
        material: mat_id,
        tags,
        bounds_radius: mesh.bounds_radius.max(0.5),
        ..Default::default()
    })
}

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
            LightComponent::directional([1.0, 0.96, 0.90], 8.5, 0.55, 0.0)
                .with_casts_shadows(true),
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

/// Register the built-in data-driven `"project"` builder so any folder with `scene.json`
/// can load local and external assets without custom Rust code.
pub fn register_project_builder(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("project", build_generic_project, |eye| eye)
}

/// Scaffold a brand-new folder-based scene project (`<dir>/scene.json` + `<dir>/assets/`).
pub fn create_new_project(dir: &Path, title: &str) -> Result<PathBuf> {
    let title = title.trim();
    ensure!(!title.is_empty(), "project title cannot be empty");
    std::fs::create_dir_all(dir.join("assets"))
        .with_context(|| format!("create scene project directory {}", dir.display()))?;
    let manifest_path = dir.join("scene.json");
    ensure!(
        !manifest_path.exists(),
        "scene.json already exists in {}",
        dir.display()
    );
    let spec = serde_json::json!({
        "version": 1,
        "builder": "project",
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
