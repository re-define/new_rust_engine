//! glTF 2.0 typed asset stream extraction (textures, materials, skeletons, and meshes).

use super::{GltfContext, UvTransform2D};
use crate::types::{
    MaterialAsset, MaterialFlags, MeshAsset, ShadingModel, SkeletonAsset, TextureAsset,
};
use anyhow::{Context, Result, ensure};
use engine_core::AssetHandle;
use glam::Mat4;
use std::collections::{HashMap, HashSet};

pub(super) type MeshPrimitives =
    HashMap<usize, Vec<(AssetHandle<MeshAsset>, AssetHandle<MaterialAsset>)>>;

pub(super) struct ImportedTextures {
    handles: Vec<AssetHandle<TextureAsset>>,
    has_alpha: Vec<bool>,
}

pub(super) struct ImportedMaterials {
    handles: Vec<AssetHandle<MaterialAsset>>,
    fallback: AssetHandle<MaterialAsset>,
}

pub(super) fn import_gltf_textures(
    ctx: &GltfContext<'_>,
    mut images: Vec<gltf::image::Data>,
) -> Result<ImportedTextures> {
    let mut linear_images = HashSet::new();
    for mat in ctx.doc.materials() {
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

    let sources = ctx.doc.images();
    ensure!(
        sources.len() == images.len(),
        "{} declares {} images, decoded {}",
        ctx.path.display(),
        sources.len(),
        images.len()
    );
    // Prepare the complete batch before publishing any handles. Conversion
    // replaces each source immediately, releasing its original pixel storage.
    let mut has_alpha = Vec::with_capacity(images.len());
    for (idx, image) in images.iter_mut().enumerate() {
        let alpha = prepare_rgba8(image, ctx.path, idx)
            .with_context(|| format!("glTF image {idx} in {}", ctx.path.display()))?;
        has_alpha.push(alpha);
    }
    let mut handles = Vec::with_capacity(images.len());
    for (idx, (img, src)) in images.into_iter().zip(sources).enumerate() {
        let img_source = match src.source() {
            gltf::image::Source::Uri { uri, .. } if !uri.starts_with("data:") => {
                ctx.path.parent().map(|dir| dir.join(uri))
            }
            _ => None,
        }
        .unwrap_or_else(|| ctx.path.to_path_buf());
        let handle = ctx.registry.insert_named_from_path(
            &format!("{}::tex::{idx}", ctx.prefix),
            img_source,
            TextureAsset::new(
                format!("{}_tex_{idx}", ctx.prefix),
                img.width,
                img.height,
                !linear_images.contains(&idx),
                img.pixels,
            ),
        );
        handles.push(handle);
    }
    Ok(ImportedTextures { handles, has_alpha })
}

fn prepare_rgba8(
    img: &mut gltf::image::Data,
    path: &std::path::Path,
    index: usize,
) -> Result<bool> {
    use gltf::image::Format;
    let stride = match img.format {
        Format::R8 => 1,
        Format::R8G8 | Format::R16 => 2,
        Format::R8G8B8 => 3,
        Format::R8G8B8A8 | Format::R16G16 => 4,
        Format::R16G16B16 => 6,
        Format::R16G16B16A16 => 8,
        Format::R32G32B32FLOAT => 12,
        Format::R32G32B32A32FLOAT => 16,
    };
    let pixels = u64::from(img.width) * u64::from(img.height);
    ensure!(
        pixels > 0 && pixels.checked_mul(stride) == Some(img.pixels.len() as u64),
        "invalid {}×{} {:?} payload ({} bytes)",
        img.width,
        img.height,
        img.format,
        img.pixels.len()
    );
    if img.format == Format::R8G8B8A8 {
        return Ok(img.pixels.as_chunks::<4>().0.iter().any(|p| p[3] < 250));
    }
    let size = usize::try_from(pixels.checked_mul(4).context("RGBA8 size overflow")?)?;
    let mut out = Vec::new();
    out.try_reserve_exact(size)
        .context("reserve glTF RGBA8 pixels")?;
    match img.format {
        Format::R8G8B8 => {
            for &[r, g, b] in img.pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
        }
        Format::R8 => {
            for &g in &img.pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
        }
        Format::R8G8 => {
            for &[r, g] in img.pixels.as_chunks::<2>().0 {
                out.extend_from_slice(&[r, g, 0, 255]);
            }
        }
        _ => {
            // Preserve the existing high-depth fallback and expose its source.
            eprintln!(
                "glTF image {index} in {} uses {:?}, using white RGBA8 fallback",
                path.display(),
                img.format
            );
            out.resize(size, 255);
        }
    }
    img.pixels = out;
    img.format = Format::R8G8B8A8;
    Ok(false)
}

pub(super) fn import_gltf_materials(
    ctx: &GltfContext<'_>,
    textures: &ImportedTextures,
    default_shading: ShadingModel,
) -> ImportedMaterials {
    let mut handles = Vec::new();
    for (idx, mat) in ctx.doc.materials().enumerate() {
        let pbr = mat.pbr_metallic_roughness();
        let base_tex_idx = pbr
            .base_color_texture()
            .map(|info| info.texture().source().index());
        let albedo_tex = base_tex_idx.and_then(|i| textures.handles.get(i).copied());
        let base_has_alpha = base_tex_idx
            .and_then(|i| textures.has_alpha.get(i).copied())
            .unwrap_or(false);
        let normal_tex = mat.normal_texture().and_then(|info| {
            textures
                .handles
                .get(info.texture().source().index())
                .copied()
        });
        let orm_tex = pbr.metallic_roughness_texture().and_then(|info| {
            textures
                .handles
                .get(info.texture().source().index())
                .copied()
        });
        // Only enable alpha cutout when the base texture actually carries an alpha channel!
        // Opaque 3D photogrammetry needle glTFs (`.jpg` textures) stay alpha_cutoff = 0.0 ->
        // unlocking 100% opaque zero-discard Compute SW Micro-Triangle Rasterization!
        let alpha_cutoff = if !base_has_alpha {
            0.0
        } else {
            match mat.alpha_mode() {
                gltf::material::AlphaMode::Mask => mat.alpha_cutoff().unwrap_or(0.45),
                gltf::material::AlphaMode::Blend if default_shading == ShadingModel::FOLIAGE => {
                    0.42
                }
                _ => mat.alpha_cutoff().unwrap_or(0.0),
            }
        };
        let emissive = mat.emissive_factor();
        let has_emissive = emissive[0].max(emissive[1]).max(emissive[2]) > 0.05;
        let shading = if has_emissive {
            ShadingModel::EMITTER
        } else {
            default_shading
        };
        let mut flags = MaterialFlags::NONE;
        if mat.double_sided() || shading == ShadingModel::FOLIAGE {
            flags |= MaterialFlags::DOUBLE_SIDED;
        }
        let handle = ctx.registry.insert_named_from_path(
            &format!("{}::mat::{idx}", ctx.prefix),
            ctx.path,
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
        handles.push(handle);
    }
    let fallback = ctx.registry.insert_named_from_path(
        &format!("{}::mat::fallback", ctx.prefix),
        ctx.path,
        MaterialAsset {
            shading: default_shading,
            ..Default::default()
        },
    );
    ImportedMaterials { handles, fallback }
}

pub(super) fn import_gltf_skeletons(
    ctx: &GltfContext<'_>,
    buffers: &[gltf::buffer::Data],
) -> Vec<AssetHandle<SkeletonAsset>> {
    let mut node_parent: HashMap<usize, usize> = HashMap::new();
    for node in ctx.doc.nodes() {
        for child in node.children() {
            node_parent.insert(child.index(), node.index());
        }
    }

    let mut skeletons = Vec::new();
    for (sidx, skin) in ctx.doc.skins().enumerate() {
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
        let skel = ctx.registry.insert_named_from_path(
            &format!("{}::skel::{sidx}", ctx.prefix),
            ctx.path,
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
    skeletons
}

pub(super) fn import_gltf_meshes(
    ctx: &GltfContext<'_>,
    buffers: &[gltf::buffer::Data],
    mat_uv_xforms: &[UvTransform2D],
    materials: &ImportedMaterials,
) -> MeshPrimitives {
    let mut mesh_prims = MeshPrimitives::new();
    for mesh in ctx.doc.meshes() {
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
                name: format!("{}_m{}_p{pidx}", ctx.prefix, mesh.index()),
                positions,
                normals,
                uvs,
                joints,
                weights,
                indices,
                bounds_center: [0.0; 3],
                bounds_radius: 0.0,
                flags: crate::types::MeshFlags::DAG_ELIGIBLE,
                bake_surface: None,
            };
            asset.compute_bounds();
            let mat_h = prim
                .material()
                .index()
                .and_then(|i| materials.handles.get(i).copied())
                .unwrap_or(materials.fallback);
            if let Some(m) = ctx.registry.get(mat_h) {
                asset.bind_bake_surface(&m, ctx.registry);
            }
            let mh = ctx.registry.insert_named_from_path(
                &format!("{}::mesh::{}::{pidx}", ctx.prefix, mesh.index()),
                ctx.path,
                asset,
            );
            prim_list.push((mh, mat_h));
        }
        mesh_prims.insert(mesh.index(), prim_list);
    }
    mesh_prims
}
