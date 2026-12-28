//! Pure-CPU scene asset usage scanner producing [`SceneAssetSummary`] entries for the Studio
//! Asset Manager and floating Asset Preview sub-window.

use crate::scene::{
    LoadedProjectAsset, ProjectAssetBindings, SceneAssetEntry, canonicalize_base,
    classify_asset_origin_with_base,
};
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

    // 4. Material -> Texture references (all 8 canonical slots from `MaterialAsset::texture_slots`).
    let all_materials = assets.iter::<MaterialAsset>();
    for (_handle, mat) in &all_materials {
        for (tex, _usage) in mat.texture_slots() {
            if let Some(tex) = tex {
                *tex_counts.entry(tex.id).or_default() += 1;
            }
        }
    }

    // Build O(1) lookup from AssetId -> manifest `id` and canonicalize `scene_dir` once.
    let canon_scene_dir = canonicalize_base(scene_dir);
    let mut manifest_id_by_asset: HashMap<AssetId, &str> = HashMap::new();
    if let Some(bindings) = world.resource::<ProjectAssetBindings>() {
        for entry in declared_assets {
            if let Some(loaded) = bindings.entries.get(&entry.id) {
                match loaded {
                    LoadedProjectAsset::Model { scene } => {
                        for inst in &scene.instances {
                            manifest_id_by_asset
                                .entry(inst.mesh.id)
                                .or_insert(&entry.id);
                            manifest_id_by_asset
                                .entry(inst.material.id)
                                .or_insert(&entry.id);
                            if let Some(sk) = inst.skeleton {
                                manifest_id_by_asset.entry(sk.id).or_insert(&entry.id);
                            }
                        }
                        for sk in &scene.skeletons {
                            manifest_id_by_asset.entry(sk.id).or_insert(&entry.id);
                        }
                    }
                    LoadedProjectAsset::Texture {
                        handle,
                        preview_material,
                        preview_mesh,
                    } => {
                        manifest_id_by_asset.entry(handle.id).or_insert(&entry.id);
                        manifest_id_by_asset
                            .entry(preview_material.id)
                            .or_insert(&entry.id);
                        manifest_id_by_asset
                            .entry(preview_mesh.id)
                            .or_insert(&entry.id);
                    }
                }
            }
        }
    }
    let find_manifest_id =
        |id: AssetId| -> Option<String> { manifest_id_by_asset.get(&id).map(|&s| s.to_owned()) };

    let mut out = Vec::new();

    // Meshes
    for (handle, mesh) in assets.iter::<MeshAsset>() {
        let rec = assets.record::<MeshAsset>(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| mesh.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) =
            classify_asset_origin_with_base(src_path.as_deref(), &canon_scene_dir);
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
            file_exists,
        });
    }

    // Materials
    for (handle, mat) in all_materials {
        let rec = assets.record::<MaterialAsset>(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| mat.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) =
            classify_asset_origin_with_base(src_path.as_deref(), &canon_scene_dir);
        let file_exists = src_path.as_ref().is_none_or(|p| p.exists());
        let tex_n = mat
            .texture_slots()
            .into_iter()
            .filter(|(t, _)| t.is_some())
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
            file_exists,
        });
    }

    // Textures
    for (handle, tex) in assets.iter::<TextureAsset>() {
        let rec = assets.record::<TextureAsset>(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| tex.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) =
            classify_asset_origin_with_base(src_path.as_deref(), &canon_scene_dir);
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
            file_exists,
        });
    }

    // Skeletons
    for (handle, skel) in assets.iter::<SkeletonAsset>() {
        let rec = assets.record::<SkeletonAsset>(handle.id);
        let key = rec
            .as_ref()
            .map(|r| r.key.clone())
            .unwrap_or_else(|| skel.name.clone());
        let src_path = rec.as_ref().and_then(|r| r.source_path.clone());
        let (origin, display_path) =
            classify_asset_origin_with_base(src_path.as_deref(), &canon_scene_dir);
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
    for page in world.fast_geo_pages() {
        for cluster in &page.clusters {
            if cluster.mesh == mesh_id && cluster.material.is_valid() {
                return Some(AssetHandle::new(cluster.material));
            }
        }
    }
    for src in world.blueprints().values() {
        if let ChunkSource::Memory(bp) = src {
            for desc in bp.shared_entities.iter().chain(bp.detail_entities.iter()) {
                if desc.mesh == mesh_id && desc.material.is_valid() {
                    return Some(AssetHandle::new(desc.material));
                }
            }
        }
    }
    None
}
