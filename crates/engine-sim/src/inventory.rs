//! Pure-CPU scene asset usage scanner producing [`SceneAssetSummary`] entries for the Studio
//! Asset Manager and floating Asset Preview sub-window.

use crate::scene::{ProjectAssetBindings, SceneAssetEntry, classify_asset_origin};
use engine_assets::{AssetRegistry, MaterialAsset, MeshAsset, MeshFlags, SkeletonAsset, TextureAsset};
use engine_core::{AssetHandle, AssetId};
use engine_telemetry::{AssetCategory, SceneAssetSummary};
use engine_world::{
    ChunkSource, MaterialComponent, MeshComponent, SkeletonComponent, World,
    static_scene::StaticScene,
};
use std::collections::HashMap;
use std::path::Path;

fn record_mesh_mat_usage(
    mesh_counts: &mut HashMap<AssetId, u32>,
    mat_counts: &mut HashMap<AssetId, u32>,
    mesh_mats: &mut HashMap<AssetId, HashMap<AssetId, u32>>,
    mesh: AssetId,
    mat: AssetId,
    weight: u32,
) {
    if mesh.is_valid() {
        *mesh_counts.entry(mesh).or_default() += weight;
        if mat.is_valid() {
            *mesh_mats
                .entry(mesh)
                .or_default()
                .entry(mat)
                .or_default() += weight;
        }
    }
    if mat.is_valid() {
        *mat_counts.entry(mat).or_default() += weight;
    }
}

/// Scan the loaded [`World`] and [`AssetRegistry`] to summarize every asset present in the active
/// scene, including usage counts, Local/External/Procedural provenance, and representative materials.
pub fn build_scene_asset_inventory(
    world: &World,
    assets: &AssetRegistry,
    scene_dir: &Path,
    declared_assets: &[SceneAssetEntry],
) -> Vec<SceneAssetSummary> {
    let mut mesh_counts: HashMap<AssetId, u32> = HashMap::new();
    let mut mat_counts: HashMap<AssetId, u32> = HashMap::new();
    let mut skel_counts: HashMap<AssetId, u32> = HashMap::new();
    let mut tex_counts: HashMap<AssetId, u32> = HashMap::new();
    let mut mesh_mats: HashMap<AssetId, HashMap<AssetId, u32>> = HashMap::new();

    // 1. Live ECS entities (persistent + currently loaded cells).
    for (_eid, (mesh, mat)) in world.query::<(&MeshComponent, &MaterialComponent)>() {
        record_mesh_mat_usage(&mut mesh_counts, &mut mat_counts, &mut mesh_mats, mesh.0, mat.0, 1);
    }
    for (_eid, skel) in world.query::<&SkeletonComponent>() {
        if skel.0.is_valid() {
            *skel_counts.entry(skel.0).or_default() += 1;
        }
    }

    // 2. Unloaded/in-memory World Partition blueprints or extracted StaticScene pages.
    let mut static_rows_counted = false;
    if let Some(static_scene) = world.resource::<StaticScene>() {
        for page in static_scene.pages() {
            static_rows_counted = true;
            record_mesh_mat_usage(
                &mut mesh_counts,
                &mut mat_counts,
                &mut mesh_mats,
                page.mesh,
                page.material,
                page.rows.len() as u32,
            );
        }
    }
    if !static_rows_counted {
        for src in world.blueprints().values() {
            if let ChunkSource::Memory(bp) = src {
                for desc in bp.shared_entities.iter().chain(bp.detail_entities.iter()) {
                    record_mesh_mat_usage(
                        &mut mesh_counts,
                        &mut mat_counts,
                        &mut mesh_mats,
                        desc.mesh,
                        desc.material,
                        1,
                    );
                    if desc.skeleton.is_valid() {
                        *skel_counts.entry(desc.skeleton).or_default() += 1;
                    }
                }
            }
        }
    }

    // 3. Zero-entity FastGeo static pages (e.g. Meadow grass / HiGen foliage).
    for page in world.fast_geo_pages() {
        for cluster in &page.clusters {
            let n = cluster.len() as u32;
            record_mesh_mat_usage(
                &mut mesh_counts,
                &mut mat_counts,
                &mut mesh_mats,
                cluster.mesh,
                cluster.material,
                n,
            );
        }
    }

    // 4. Material -> Texture references.
    let all_materials = assets.iter::<MaterialAsset>();
    let mut mat_names: HashMap<AssetId, String> = HashMap::with_capacity(all_materials.len());
    for (handle, mat) in &all_materials {
        mat_names.insert(handle.id, mat.name.clone());
        for tex in [
            mat.albedo_tex,
            mat.uv_lut_tex,
            mat.normal_tex,
            mat.orm_tex,
            mat.detail_tex_a,
            mat.detail_tex_b,
            mat.detail_tex_c,
            mat.displacement_tex,
        ]
        .into_iter()
        .flatten()
        {
            *tex_counts.entry(tex.id).or_default() += 1;
        }
    }

    // Map loaded project asset entries back to manifest `id` so the UI can remove/place them.
    let bindings = world.resource::<ProjectAssetBindings>();
    let find_manifest_id = |id: AssetId| -> Option<String> {
        let bindings = bindings?;
        for entry in declared_assets {
            if let Some(loaded) = bindings.entries.get(&entry.id)
                && loaded.owns_asset_id(id)
            {
                return Some(entry.id.clone());
            }
        }
        None
    };

    let mut out = Vec::new();

    // Meshes
    for (handle, mesh) in assets.iter::<MeshAsset>() {
        let rec = assets.record(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| mesh.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) = classify_asset_origin(src_path.as_deref(), scene_dir);
        let file_exists = src_path.as_ref().is_none_or(|p| p.exists());

        let (verts, tris) = if !mesh.positions.is_empty() {
            (mesh.positions.len(), mesh.indices.len() / 3)
        } else if let Some(r) = &rec
            && r.cached_triangles > 0
        {
            (r.cached_vertices as usize, r.cached_triangles as usize)
        } else {
            (0, 0)
        };
        let mut tag_bits = Vec::new();
        if mesh.flags.contains(MeshFlags::DAG_ELIGIBLE) {
            tag_bits.push("DAG");
        }
        if mesh.flags.contains(MeshFlags::ALLOW_VOXEL_FALLBACK) {
            tag_bits.push("VOX");
        }
        if mesh.flags.contains(MeshFlags::PROXY_HLOD) {
            tag_bits.push("HLOD");
        }
        if !mesh.joints.is_empty() {
            tag_bits.push("SKIN");
        }
        let flag_str = if tag_bits.is_empty() {
            "TRAD".to_owned()
        } else {
            tag_bits.join("·")
        };
        let detail_line = format!(
            "{} tris · {} verts · R={:.1}m · {}",
            tris, verts, mesh.bounds_radius, flag_str
        );

        let preview_material_id = mesh_mats
            .get(&handle.id)
            .and_then(|m| m.iter().max_by_key(|&(_, count)| *count).map(|(&id, _)| id));
        let preview_material_name = preview_material_id.and_then(|id| mat_names.get(&id).cloned());

        out.push(SceneAssetSummary {
            id: handle.id,
            key,
            display_name: clean_display_name(&mesh.name),
            category: AssetCategory::Mesh,
            origin,
            source_path: src_path,
            display_path,
            manifest_asset_id: find_manifest_id(handle.id),
            usage_count: mesh_counts.get(&handle.id).copied().unwrap_or(0),
            detail_line,
            preview_material_id,
            preview_material_name,
            file_exists,
        });
    }

    // Materials
    for (handle, mat) in all_materials {
        let rec = assets.record(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| mat.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) = classify_asset_origin(src_path.as_deref(), scene_dir);
        let file_exists = src_path.as_ref().is_none_or(|p| p.exists());
        let tex_n = [
            mat.albedo_tex,
            mat.normal_tex,
            mat.orm_tex,
            mat.displacement_tex,
        ]
        .into_iter()
        .flatten()
        .count();
        let detail_line = format!(
            "{:?} · R={:.2} M={:.2} · {} tex",
            mat.shading, mat.roughness, mat.metallic, tex_n
        );
        out.push(SceneAssetSummary {
            id: handle.id,
            key,
            display_name: clean_display_name(&mat.name),
            category: AssetCategory::Material,
            origin,
            source_path: src_path,
            display_path,
            manifest_asset_id: find_manifest_id(handle.id),
            usage_count: mat_counts.get(&handle.id).copied().unwrap_or(0),
            detail_line,
            preview_material_id: Some(handle.id),
            preview_material_name: Some(mat.name.clone()),
            file_exists,
        });
    }

    // Textures
    for (handle, tex) in assets.iter::<TextureAsset>() {
        let rec = assets.record(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| tex.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) = classify_asset_origin(src_path.as_deref(), scene_dir);
        let file_exists = src_path.as_ref().is_none_or(|p| p.exists());
        let detail_line = format!(
            "{}×{} · {} · {:.0} KiB",
            tex.width,
            tex.height,
            if tex.srgb { "sRGB" } else { "Linear" },
            tex.rgba8.len() as f64 / 1024.0
        );
        out.push(SceneAssetSummary {
            id: handle.id,
            key,
            display_name: clean_display_name(&tex.name),
            category: AssetCategory::Texture,
            origin,
            source_path: src_path,
            display_path,
            manifest_asset_id: find_manifest_id(handle.id),
            usage_count: tex_counts.get(&handle.id).copied().unwrap_or(0),
            detail_line,
            preview_material_id: None,
            preview_material_name: None,
            file_exists,
        });
    }

    // Skeletons
    for (handle, skel) in assets.iter::<SkeletonAsset>() {
        let rec = assets.record(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| skel.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) = classify_asset_origin(src_path.as_deref(), scene_dir);
        let file_exists = src_path.as_ref().is_none_or(|p| p.exists());
        let detail_line = format!("{} joints", skel.joint_names.len());
        out.push(SceneAssetSummary {
            id: handle.id,
            key,
            display_name: clean_display_name(&skel.name),
            category: AssetCategory::Skeleton,
            origin,
            source_path: src_path,
            display_path,
            manifest_asset_id: find_manifest_id(handle.id),
            usage_count: skel_counts.get(&handle.id).copied().unwrap_or(0),
            detail_line,
            preview_material_id: None,
            preview_material_name: None,
            file_exists,
        });
    }

    // Sort: declared manifest entries first, then highest usage count, then category & name.
    out.sort_by(|a, b| {
        b.manifest_asset_id
            .is_some()
            .cmp(&a.manifest_asset_id.is_some())
            .then_with(|| b.usage_count.cmp(&a.usage_count))
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    out
}

fn clean_display_name(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        "Unnamed Asset".to_owned()
    } else {
        s.to_owned()
    }
}

/// Find the representative material for `mesh_id` in the current inventory (or fallback to any
/// material in `AssetRegistry` if none is explicitly attached).
pub fn find_mesh_material(
    world: &World,
    mesh_id: AssetId,
) -> Option<AssetHandle<MaterialAsset>> {
    for (_eid, (m, mat)) in world.query::<(&MeshComponent, &MaterialComponent)>() {
        if m.0 == mesh_id && mat.0.is_valid() {
            return Some(AssetHandle::new(mat.0));
        }
    }
    if let Some(static_scene) = world.resource::<StaticScene>() {
        for page in static_scene.pages() {
            if page.mesh == mesh_id && page.material.is_valid() {
                return Some(AssetHandle::new(page.material));
            }
        }
    }
    None
}
