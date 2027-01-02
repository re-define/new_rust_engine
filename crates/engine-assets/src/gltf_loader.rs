//! glTF mesh, skin, material and scene hierarchy import.

mod assets;
#[cfg(test)]
mod tests;

use crate::registry::AssetRegistry;
use crate::types::{MaterialAsset, MeshAsset, ShadingModel, SkeletonAsset, TextureAsset};
use anyhow::{Context, Result};
use assets::{
    MeshPrimitives, import_gltf_materials, import_gltf_meshes, import_gltf_skeletons,
    import_gltf_textures,
};
use engine_core::AssetHandle;
use glam::{Mat4, Vec3};
use std::path::Path;

/// Relative external files used by JSON glTF or GLB. Import and export
/// share the same URI policy. The caller also checks canonical containment
/// to prevent a relative name traversing a symlink outside its source root.
pub fn gltf_dependencies(bytes: &[u8]) -> Result<std::collections::BTreeSet<std::path::PathBuf>> {
    use std::path::{Component, PathBuf};
    let document: serde_json::Value = if bytes.starts_with(b"glTF") {
        serde_json::from_slice(&gltf::binary::Glb::from_slice(bytes)?.json)?
    } else {
        serde_json::from_slice(bytes)?
    };
    let mut files = std::collections::BTreeSet::new();
    for section in ["buffers", "images"] {
        let Some(items) = document.get(section) else {
            continue;
        };
        for item in items
            .as_array()
            .context("expected an array of glTF assets")?
        {
            let Some(value) = item.get("uri") else {
                continue;
            };
            let uri = value.as_str().context("glTF URI must be a string")?;
            if uri.starts_with("data:") {
                continue;
            }
            let decoded = urlencoding::decode(uri)?;
            let relative = Path::new(decoded.as_ref());
            anyhow::ensure!(
                !decoded.contains(':')
                    && !decoded.starts_with(['/', '\\'])
                    && !decoded.split(['/', '\\']).any(|p| p == "..")
                    && relative.file_name().is_some()
                    && relative
                        .components()
                        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
                "invalid relative glTF dependency {uri:?}"
            );
            files.insert(
                relative
                    .components()
                    .filter(|c| matches!(c, Component::Normal(_)))
                    .collect::<PathBuf>(),
            );
        }
    }
    Ok(files)
}

pub struct GltfInstanceSpec {
    pub name: String,
    pub transform: Mat4,
    pub mesh: AssetHandle<MeshAsset>,
    pub material: AssetHandle<MaterialAsset>,
    pub skeleton: Option<AssetHandle<SkeletonAsset>>,
}

pub struct GltfSceneData {
    pub instances: Vec<GltfInstanceSpec>,
    pub skeletons: Vec<AssetHandle<SkeletonAsset>>,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
}

pub fn load_image_texture(
    registry: &AssetRegistry,
    key: &str,
    path: &Path,
    srgb: bool,
) -> Result<AssetHandle<TextureAsset>> {
    let img = image::open(path)
        .with_context(|| format!("open image texture {}", path.display()))?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Ok(registry.insert_named_from_path(
        key,
        path,
        TextureAsset::new(key, width, height, srgb, img.into_raw()),
    ))
}

#[derive(Clone, Copy, Debug)]
struct UvTransform2D {
    offset: [f32; 2],
    scale: [f32; 2],
    rotation: f32,
}

impl Default for UvTransform2D {
    fn default() -> Self {
        Self {
            offset: [0.0, 0.0],
            scale: [1.0, 1.0],
            rotation: 0.0,
        }
    }
}

impl UvTransform2D {
    fn is_identity(&self) -> bool {
        self.offset == [0.0, 0.0] && self.scale == [1.0, 1.0] && self.rotation == 0.0
    }
    #[inline]
    fn apply(&self, uv: [f32; 2]) -> [f32; 2] {
        let su = uv[0] * self.scale[0];
        let sv = uv[1] * self.scale[1];
        if self.rotation == 0.0 {
            [su + self.offset[0], sv + self.offset[1]]
        } else {
            let (s, c) = self.rotation.sin_cos();
            [
                su * c + sv * s + self.offset[0],
                -su * s + sv * c + self.offset[1],
            ]
        }
    }
}

type ImportedGltf = (
    gltf::Document,
    Vec<gltf::buffer::Data>,
    Vec<gltf::image::Data>,
    Vec<UvTransform2D>,
);

fn parse_khr_uv_transform(mat: &serde_json::Value) -> UvTransform2D {
    let xf_val = mat
        .get("pbrMetallicRoughness")
        .and_then(|p| p.get("baseColorTexture"))
        .and_then(|t| t.get("extensions"))
        .and_then(|e| e.get("KHR_texture_transform"))
        .or_else(|| {
            mat.get("normalTexture")
                .and_then(|t| t.get("extensions"))
                .and_then(|e| e.get("KHR_texture_transform"))
        });
    let mut xf = UvTransform2D::default();
    let Some(obj) = xf_val else {
        return xf;
    };
    if let Some(arr) = obj.get("offset").and_then(|v| v.as_array())
        && arr.len() >= 2
    {
        xf.offset = [
            arr[0].as_f64().unwrap_or(0.0) as f32,
            arr[1].as_f64().unwrap_or(0.0) as f32,
        ];
    }
    if let Some(arr) = obj.get("scale").and_then(|v| v.as_array())
        && arr.len() >= 2
    {
        xf.scale = [
            arr[0].as_f64().unwrap_or(1.0) as f32,
            arr[1].as_f64().unwrap_or(1.0) as f32,
        ];
    }
    if let Some(rot) = obj.get("rotation").and_then(serde_json::Value::as_f64) {
        xf.rotation = rot as f32;
    }
    xf
}

/// Import a glTF 2.0 / GLB scene while natively supporting `KHR_texture_transform` UV transforms
/// (common in Poly Haven CC0 photogrammetry kits) without requiring extra crate feature flags.
fn import_gltf_with_khr_uv(path: &Path) -> Result<ImportedGltf> {
    let mut mat_uv_xforms: Vec<UvTransform2D> = Vec::new();
    let is_json_gltf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gltf"));

    if is_json_gltf {
        let raw_bytes =
            std::fs::read(path).with_context(|| format!("read glTF JSON {}", path.display()))?;
        if let Ok(mut root_val) = serde_json::from_slice::<serde_json::Value>(&raw_bytes) {
            if let Some(mats) = root_val.get("materials").and_then(|v| v.as_array()) {
                mat_uv_xforms.extend(mats.iter().map(parse_khr_uv_transform));
            }
            let stripped_khr = if let Some(req) = root_val
                .get_mut("extensionsRequired")
                .and_then(|v| v.as_array_mut())
            {
                let before = req.len();
                req.retain(|v| v.as_str() != Some("KHR_texture_transform"));
                req.len() != before
            } else {
                false
            };
            if stripped_khr {
                let patched = serde_json::to_vec(&root_val)?;
                let json_root = gltf::json::Root::from_slice(&patched)
                    .with_context(|| format!("parse patched glTF {}", path.display()))?;
                let doc = gltf::Document::from_json(json_root)
                    .with_context(|| format!("validate patched glTF {}", path.display()))?;
                let base_dir = path.parent();
                let buffers = gltf::import_buffers(&doc, base_dir, None)
                    .with_context(|| format!("import glTF buffers {}", path.display()))?;
                let images = gltf::import_images(&doc, base_dir, &buffers)
                    .with_context(|| format!("import glTF images {}", path.display()))?;
                return Ok((doc, buffers, images, mat_uv_xforms));
            }
        }
    }

    let (doc, buffers, images) =
        gltf::import(path).with_context(|| format!("import glTF {}", path.display()))?;
    Ok((doc, buffers, images, mat_uv_xforms))
}

struct GltfContext<'a> {
    registry: &'a AssetRegistry,
    prefix: &'a str,
    path: &'a Path,
    doc: &'a gltf::Document,
}

struct SceneCollector<'a> {
    mesh_prims: &'a MeshPrimitives,
    skeletons: &'a [AssetHandle<SkeletonAsset>],
    registry: &'a AssetRegistry,
    instances: Vec<GltfInstanceSpec>,
    bounds: [Vec3; 2],
}

impl SceneCollector<'_> {
    fn visit(&mut self, node: gltf::Node, parent_xf: Mat4) {
        let local = Mat4::from_cols_array_2d(&node.transform().matrix());
        let world = parent_xf * local;
        if let Some(mesh) = node.mesh()
            && let Some(prims) = self.mesh_prims.get(&mesh.index())
        {
            let skel = node
                .skin()
                .and_then(|s| self.skeletons.get(s.index()).copied());
            for &(mh, mat_h) in prims {
                if let Some(m) = self.registry.get(mh) {
                    for &p in &m.positions {
                        let wp = world.transform_point3(Vec3::from_array(p));
                        self.bounds[0] = self.bounds[0].min(wp);
                        self.bounds[1] = self.bounds[1].max(wp);
                    }
                }
                self.instances.push(GltfInstanceSpec {
                    name: node.name().unwrap_or("gltf_node").to_owned(),
                    transform: world,
                    mesh: mh,
                    material: mat_h,
                    skeleton: skel,
                });
            }
        }
        for child in node.children() {
            self.visit(child, world);
        }
    }
}

fn collect_scene_instances(
    ctx: &GltfContext<'_>,
    mesh_prims: &MeshPrimitives,
    skeletons: &[AssetHandle<SkeletonAsset>],
) -> (Vec<GltfInstanceSpec>, Vec3, Vec3) {
    let mut collector = SceneCollector {
        mesh_prims,
        skeletons,
        registry: ctx.registry,
        instances: Vec::new(),
        bounds: [Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)],
    };
    if let Some(scene) = ctx.doc.default_scene().or_else(|| ctx.doc.scenes().next()) {
        for root in scene.nodes() {
            collector.visit(root, Mat4::IDENTITY);
        }
    }
    let [mut bounds_min, mut bounds_max] = collector.bounds;
    if !bounds_min.is_finite() {
        bounds_min = Vec3::ZERO;
        bounds_max = Vec3::ZERO;
    }
    (collector.instances, bounds_min, bounds_max)
}

/// Load a glTF 2.0 scene with native `KHR_texture_transform` UV baking into `AssetRegistry`.
pub fn load_gltf_scene(
    registry: &AssetRegistry,
    prefix: &str,
    path: &Path,
    default_shading: ShadingModel,
) -> Result<GltfSceneData> {
    let (doc, buffers, images, mat_uv_xforms) = import_gltf_with_khr_uv(path)?;
    let ctx = GltfContext {
        registry,
        prefix,
        path,
        doc: &doc,
    };
    let textures = import_gltf_textures(&ctx, images)?;
    let materials = import_gltf_materials(&ctx, &textures, default_shading);
    let skeletons = import_gltf_skeletons(&ctx, &buffers);
    let mesh_prims = import_gltf_meshes(&ctx, &buffers, &mat_uv_xforms, &materials);
    let (instances, bounds_min, bounds_max) =
        collect_scene_instances(&ctx, &mesh_prims, &skeletons);

    Ok(GltfSceneData {
        instances,
        skeletons,
        bounds_min,
        bounds_max,
    })
}
