//! glTF 2.0 loader for rigged characters (`silver-wolf/scene.gltf`), high-poly statues
//! (`dragon_core.gltf`), and environment assets.

use crate::registry::AssetRegistry;
use crate::types::{
    MaterialAsset, MaterialFlags, MeshAsset, ShadingModel, SkeletonAsset, TextureAsset,
};
use anyhow::{Context, Result};
use engine_core::AssetHandle;
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::path::Path;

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
        .to_rgba8();
    let (width, height) = img.dimensions();
    Ok(registry.insert_named(
        key,
        TextureAsset {
            name: key.into(),
            width,
            height,
            srgb,
            rgba8: img.into_raw(),
        },
    ))
}

pub fn load_gltf_scene(
    registry: &AssetRegistry,
    prefix: &str,
    path: &Path,
    default_shading: ShadingModel,
) -> Result<GltfSceneData> {
    load_gltf_scene_with_options(
        registry,
        prefix,
        path,
        default_shading,
        false,
        MaterialFlags::NONE,
    )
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
            [su * c + sv * s + self.offset[0], -su * s + sv * c + self.offset[1]]
        }
    }
}

/// Import a glTF 2.0 / GLB scene while natively supporting `KHR_texture_transform` UV transforms
/// (common in Poly Haven CC0 photogrammetry kits) without requiring extra crate feature flags.
fn import_gltf_with_khr_uv(
    path: &Path,
) -> Result<(
    gltf::Document,
    Vec<gltf::buffer::Data>,
    Vec<gltf::image::Data>,
    Vec<UvTransform2D>,
)> {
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
                mat_uv_xforms.reserve(mats.len());
                for m in mats {
                    let xf_val = m
                        .get("pbrMetallicRoughness")
                        .and_then(|p| p.get("baseColorTexture"))
                        .and_then(|t| t.get("extensions"))
                        .and_then(|e| e.get("KHR_texture_transform"))
                        .or_else(|| {
                            m.get("normalTexture")
                                .and_then(|t| t.get("extensions"))
                                .and_then(|e| e.get("KHR_texture_transform"))
                        });
                    let mut xf = UvTransform2D::default();
                    if let Some(obj) = xf_val {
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
                        if let Some(rot) = obj.get("rotation").and_then(|v| v.as_f64()) {
                            xf.rotation = rot as f32;
                        }
                    }
                    mat_uv_xforms.push(xf);
                }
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

/// Extended glTF 2.0 loader supporting automatic 12-bone skeletal foliage wind rigging
/// (`skin_as_foliage = true`, zero vertex WPO!), native `KHR_texture_transform` UV baking,
/// and generic extra `MaterialFlags` (e.g. `MaterialFlags::TOP_COAT`).
pub fn load_gltf_scene_with_options(
    registry: &AssetRegistry,
    prefix: &str,
    path: &Path,
    default_shading: ShadingModel,
    skin_as_foliage: bool,
    extra_mat_flags: MaterialFlags,
) -> Result<GltfSceneData> {
    let (doc, buffers, images, mat_uv_xforms) = import_gltf_with_khr_uv(path)?;

    // 1. Detect linear (normal / metallic-roughness) vs sRGB image indices before uploading
    let mut linear_images = std::collections::HashSet::new();
    for mat in doc.materials() {
        if let Some(n) = mat.normal_texture() {
            linear_images.insert(n.texture().source().index());
        }
        if let Some(mr) = mat.pbr_metallic_roughness().metallic_roughness_texture() {
            linear_images.insert(mr.texture().source().index());
        }
        if let Some(occ) = mat.occlusion_texture() {
            linear_images.insert(occ.texture().source().index());
        }
    }

    let mut tex_handles = Vec::with_capacity(images.len());
    let mut tex_has_alpha = Vec::with_capacity(images.len());
    for (idx, img) in images.iter().enumerate() {
        let (rgba8, has_alpha) = match img.format {
            gltf::image::Format::R8G8B8A8 => {
                let any_trans = img.pixels.chunks_exact(4).any(|p| p[3] < 250);
                (img.pixels.clone(), any_trans)
            }
            gltf::image::Format::R8G8B8 => {
                let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                for rgb in img.pixels.chunks_exact(3) {
                    out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
                (out, false)
            }
            gltf::image::Format::R8 => {
                let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                for &g in &img.pixels {
                    out.extend_from_slice(&[g, g, g, 255]);
                }
                (out, false)
            }
            gltf::image::Format::R8G8 => {
                let mut out = Vec::with_capacity((img.width * img.height * 4) as usize);
                for rg in img.pixels.chunks_exact(2) {
                    out.extend_from_slice(&[rg[0], rg[1], 0, 255]);
                }
                (out, false)
            }
            _ => (vec![255u8; (img.width * img.height * 4) as usize], false),
        };
        let handle = registry.insert_named(
            &format!("{prefix}::tex::{idx}"),
            TextureAsset {
                name: format!("{prefix}_tex_{idx}"),
                width: img.width,
                height: img.height,
                srgb: !linear_images.contains(&idx),
                rgba8,
            },
        );
        tex_handles.push(handle);
        tex_has_alpha.push(has_alpha);
    }

    // 2. Register materials (with full BaseColor + NormalGL + MetallicRoughness/ARM bindings)
    let mut mat_handles = Vec::new();
    for (idx, mat) in doc.materials().enumerate() {
        let pbr = mat.pbr_metallic_roughness();
        let base_tex_idx = pbr.base_color_texture().map(|info| info.texture().source().index());
        let albedo_tex = base_tex_idx.and_then(|i| tex_handles.get(i).copied());
        let base_has_alpha = base_tex_idx
            .and_then(|i| tex_has_alpha.get(i).copied())
            .unwrap_or(false);
        let normal_tex = mat
            .normal_texture()
            .and_then(|info| tex_handles.get(info.texture().source().index()).copied());
        let orm_tex = pbr
            .metallic_roughness_texture()
            .and_then(|info| tex_handles.get(info.texture().source().index()).copied());
        // Only enable alpha cutout when the base texture actually carries an alpha channel!
        // Opaque 3D photogrammetry needle glTFs (`.jpg` textures) stay alpha_cutoff = 0.0 ->
        // unlocking 100% opaque zero-discard Compute SW Micro-Triangle Rasterization!
        let alpha_cutoff = if !base_has_alpha {
            0.0
        } else {
            match mat.alpha_mode() {
                gltf::material::AlphaMode::Mask => mat.alpha_cutoff().unwrap_or(0.45),
                gltf::material::AlphaMode::Blend if default_shading == ShadingModel::Foliage => 0.42,
                _ => mat.alpha_cutoff().unwrap_or(0.0),
            }
        };
        let emissive = mat.emissive_factor();
        let has_emissive = emissive[0].max(emissive[1]).max(emissive[2]) > 0.05;
        let shading = if has_emissive {
            ShadingModel::Emitter
        } else {
            default_shading
        };
        let mut flags = extra_mat_flags;
        if mat.double_sided() || shading == ShadingModel::Foliage {
            flags |= MaterialFlags::DOUBLE_SIDED;
        }
        let handle = registry.insert_named(
            &format!("{prefix}::mat::{idx}"),
            MaterialAsset {
                name: mat.name().unwrap_or("gltf_mat").into(),
                shading,
                base_color: pbr.base_color_factor(),
                metallic: pbr.metallic_factor(),
                roughness: pbr.roughness_factor(),
                emissive,
                alpha_cutoff,
                flags,
                albedo_tex,
                normal_tex,
                orm_tex,
                ..Default::default()
            },
        );
        mat_handles.push(handle);
    }
    let fallback_mat = registry.insert_named(
        &format!("{prefix}::mat::fallback"),
        MaterialAsset {
            shading: default_shading,
            ..Default::default()
        },
    );

    // 3. Build parent map & register skins/skeletons
    let mut node_parent: HashMap<usize, usize> = HashMap::new();
    for node in doc.nodes() {
        for child in node.children() {
            node_parent.insert(child.index(), node.index());
        }
    }

    let mut skeletons = Vec::new();
    for (sidx, skin) in doc.skins().enumerate() {
        let reader = skin.reader(|b| Some(&buffers[b.index()]));
        let ibms: Vec<Mat4> = reader
            .read_inverse_bind_matrices()
            .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
            .unwrap_or_default();
        let joints: Vec<_> = skin.joints().collect();
        let joint_node_to_idx: HashMap<usize, u16> = joints
            .iter()
            .enumerate()
            .map(|(i, n)| (n.index(), i as u16))
            .collect();

        let mut joint_names = Vec::with_capacity(joints.len());
        let mut parents = Vec::with_capacity(joints.len());
        let mut bind_locals = Vec::with_capacity(joints.len());
        for j in &joints {
            joint_names.push(j.name().unwrap_or("joint").to_owned());
            let parent = node_parent
                .get(&j.index())
                .and_then(|p| joint_node_to_idx.get(p).copied());
            parents.push(parent);
            bind_locals.push(Mat4::from_cols_array_2d(&j.transform().matrix()));
        }
        let ibms = if ibms.len() == joints.len() {
            ibms
        } else {
            vec![Mat4::IDENTITY; joints.len()]
        };
        let skel = registry.insert_named(
            &format!("{prefix}::skel::{sidx}"),
            SkeletonAsset {
                name: skin.name().unwrap_or("skeleton").into(),
                joint_names,
                parents,
                inverse_bind_matrices: ibms,
                bind_local_transforms: bind_locals,
            },
        );
        skeletons.push(skel);
    }

    // 4. Register mesh primitives & walk scene graph to collect instances.
    // If `skin_as_foliage`, compute per-mesh height/radius envelopes across each mesh's primitives
    // so multi-variant foliage showcase glTFs (`fir_sapling_medium_a/b/c`, `pine_sapling_small_a/b/c`)
    // bind exact 12-bone hierarchical Nanite Skinning for EVERY tree variant independently!
    let mut mesh_prims: HashMap<usize, Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>> =
        HashMap::new();
    for mesh in doc.meshes() {
        let mut foliage_bounds = (f32::INFINITY, f32::NEG_INFINITY, 0.05f32);
        if skin_as_foliage {
            for prim in mesh.primitives() {
                let reader = prim.reader(|b| Some(&buffers[b.index()]));
                if let Some(positions) = reader.read_positions() {
                    for p in positions {
                        foliage_bounds.0 = foliage_bounds.0.min(p[1]);
                        foliage_bounds.1 = foliage_bounds.1.max(p[1]);
                        foliage_bounds.2 = foliage_bounds.2.max(p[0].hypot(p[2]));
                    }
                }
            }
            if !foliage_bounds.0.is_finite() {
                foliage_bounds = (0.0, 1.0, 0.5);
            }
        }
        let mut prim_list = Vec::new();
        for (pidx, prim) in mesh.primitives().enumerate() {
            let reader = prim.reader(|b| Some(&buffers[b.index()]));
            let Some(positions) = reader.read_positions().map(|it| it.collect::<Vec<_>>()) else {
                continue;
            };
            let normals: Vec<[f32; 3]> = reader
                .read_normals()
                .map(|it| it.collect())
                .unwrap_or_else(|| vec![[0.0, 1.0, 0.0]; positions.len()]);
            let mut uvs: Vec<[f32; 2]> = reader
                .read_tex_coords(0)
                .map(|tc| tc.into_f32().collect())
                .unwrap_or_else(|| vec![[0.0, 0.0]; positions.len()]);
            if let Some(m_idx) = prim.material().index()
                && let Some(xf) = mat_uv_xforms.get(m_idx)
                && !xf.is_identity()
            {
                for uv in &mut uvs {
                    *uv = xf.apply(*uv);
                }
            }
            let joints: Vec<[u16; 4]> = reader
                .read_joints(0)
                .map(|j| j.into_u16().collect())
                .unwrap_or_default();
            let weights: Vec<[f32; 4]> = reader
                .read_weights(0)
                .map(|w| w.into_f32().collect())
                .unwrap_or_default();
            let indices: Vec<u32> = reader
                .read_indices()
                .map(|idx| idx.into_u32().collect())
                .unwrap_or_else(|| (0..positions.len() as u32).collect());

            let mut asset = MeshAsset {
                name: format!("{prefix}_m{}_p{pidx}", mesh.index()),
                positions,
                normals,
                uvs,
                joints,
                weights,
                indices,
                bounds_center: [0.0; 3],
                bounds_radius: 0.0,
                flags: if skin_as_foliage {
                    crate::types::MeshFlags::EXPLICIT_SET
                        | crate::types::MeshFlags::DAG_ELIGIBLE
                        | crate::types::MeshFlags::FOLIAGE_VOXEL_DAG
                } else {
                    crate::types::MeshFlags::EXPLICIT_SET | crate::types::MeshFlags::DAG_ELIGIBLE
                },
                clod_streams: None,
                clod_paging: None,
                pages_path: None,
                plant: None,
            };
            if skin_as_foliage && asset.joints.is_empty() {
                crate::foliage::skin_foliage_mesh_in_bounds(
                    &mut asset,
                    foliage_bounds.0,
                    foliage_bounds.1,
                    foliage_bounds.2,
                );
            }
            asset.compute_bounds();
            let mh = registry.insert_named(&format!("{prefix}::mesh::{}::{pidx}", mesh.index()), asset);
            let mat_h = prim
                .material()
                .index()
                .and_then(|i| mat_handles.get(i).copied())
                .unwrap_or(fallback_mat);
            prim_list.push((mh, mat_h));
        }
        mesh_prims.insert(mesh.index(), prim_list);
    }

    let mut instances = Vec::new();
    let mut bounds_min = Vec3::splat(f32::INFINITY);
    let mut bounds_max = Vec3::splat(f32::NEG_INFINITY);

    fn visit(
        node: gltf::Node,
        parent_xf: Mat4,
        mesh_prims: &HashMap<usize, Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>>,
        skeletons: &[AssetHandle<SkeletonAsset>],
        registry: &AssetRegistry,
        instances: &mut Vec<GltfInstanceSpec>,
        bounds_min: &mut Vec3,
        bounds_max: &mut Vec3,
    ) {
        let local = Mat4::from_cols_array_2d(&node.transform().matrix());
        let world = parent_xf * local;
        if let Some(mesh) = node.mesh()
            && let Some(prims) = mesh_prims.get(&mesh.index())
        {
            let skel = node.skin().and_then(|s| skeletons.get(s.index()).copied());
            for &(mh, mat_h) in prims {
                if let Some(m) = registry.get(mh) {
                    for &p in &m.positions {
                        let wp = world.transform_point3(Vec3::from_array(p));
                        *bounds_min = bounds_min.min(wp);
                        *bounds_max = bounds_max.max(wp);
                    }
                }
                instances.push(GltfInstanceSpec {
                    name: node.name().unwrap_or("gltf_node").to_owned(),
                    transform: world,
                    mesh: mh,
                    material: mat_h,
                    skeleton: skel,
                });
            }
        }
        for child in node.children() {
            visit(
                child,
                world,
                mesh_prims,
                skeletons,
                registry,
                instances,
                bounds_min,
                bounds_max,
            );
        }
    }

    if let Some(scene) = doc.default_scene().or_else(|| doc.scenes().next()) {
        for root in scene.nodes() {
            visit(
                root,
                Mat4::IDENTITY,
                &mesh_prims,
                &skeletons,
                registry,
                &mut instances,
                &mut bounds_min,
                &mut bounds_max,
            );
        }
    }
    if !bounds_min.is_finite() {
        bounds_min = Vec3::ZERO;
        bounds_max = Vec3::ZERO;
    }

    Ok(GltfSceneData {
        instances,
        skeletons,
        bounds_min,
        bounds_max,
    })
}
