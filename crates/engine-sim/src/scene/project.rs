//! Data-driven scene project folders (`builder: "project"`), local/external asset reference
//! resolution, reference import and authored instance loading, and manifest scaffolding.

use anyhow::{Context, Result, ensure};
use engine_assets::{
    AssetRegistry, GltfSceneData, MaterialAsset, MeshAsset, MeshFlags, ShadingModel, TextureAsset,
    gltf_loader::load_image_texture, load_gltf_scene, primitives,
};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use engine_telemetry::AssetOriginKind;
use engine_world::{EntitySpawnDesc, World};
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
        /// Materialized only if an existing manifest instance uses this texture.
        card: Option<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>,
    },
}

/// Live handles for manifest references, independent of authored scene placements.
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
    let canon_dir = canonicalize_base(scene_dir);
    let canon_path = canonicalize_base(path);
    if let Ok(rel) = canon_path.strip_prefix(&canon_dir) {
        PathBuf::from(display_path_string(rel))
    } else {
        PathBuf::from(display_path_string(&canon_path))
    }
}

/// Derive a clean logical asset ID from a file stem (ASCII alphanumerics + `_`).
pub fn infer_asset_id(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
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

mod builder;
mod import;
pub use builder::{create_new_project, register_project_builder};
pub use import::copy_asset_into_project;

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
            let scene = load_gltf_scene(
                registry,
                &format!("project::{}", entry.id),
                &resolved,
                shading,
            )
            .with_context(|| format!("load model asset '{}'", entry.id))?;
            Ok(LoadedProjectAsset::Model {
                scene: std::sync::Arc::new(scene),
            })
        }
        SceneAssetKind::Texture | SceneAssetKind::Auto => {
            let key = format!("project::tex::{}", entry.id);
            let handle = load_image_texture(registry, &key, &resolved, entry.srgb)
                .with_context(|| format!("load texture asset '{}'", entry.id))?;
            Ok(LoadedProjectAsset::Texture { handle, card: None })
        }
    }
}

fn texture_card(
    registry: &AssetRegistry,
    id: &str,
    handle: AssetHandle<TextureAsset>,
) -> (AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>) {
    let resolved = registry
        .record::<TextureAsset>(handle.id)
        .and_then(|record| record.source_path)
        .expect("project texture loaded from a registered path");
    let mat = registry.insert_named_from_path(
        &format!("project::tex_mat::{}", id),
        &resolved,
        MaterialAsset {
            name: format!("{}_card", id),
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
    quad.name = format!("{}_card_mesh", id);
    quad.flags = MeshFlags::DAG_ELIGIBLE;
    let mesh = registry.insert_named(&format!("project::tex_mesh::{}", id), quad);
    (mesh, mat)
}

/// Spawn world entities for a [`ScenePlacement`] from its [`LoadedProjectAsset`].
pub(super) fn spawn_placement(
    world: &mut World,
    assets: &AssetRegistry,
    placement: &ScenePlacement,
    loaded: &mut LoadedProjectAsset,
) -> Result<()> {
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

    match loaded {
        LoadedProjectAsset::Model { scene } => {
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
                world.spawn(EntitySpawnDesc {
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
            }
        }
        LoadedProjectAsset::Texture { handle, card } => {
            let (mesh, material) =
                card.get_or_insert_with(|| texture_card(assets, &placement.asset, *handle));
            world.spawn(EntitySpawnDesc {
                name: placement.name.clone(),
                world_position: base_pos + DVec3::new(0.0, 1.0, 0.0),
                rotation: base_rot,
                scale: Vec3::new(base_scale.x * 2.0, base_scale.y * 2.0, base_scale.z * 0.08),
                mesh: mesh.id,
                material: material.id,
                tags,
                bounds_radius: 2.0 * base_scale.abs().max_element().max(0.25),
                ..Default::default()
            })?;
        }
    }
    Ok(())
}
