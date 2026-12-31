//! Pure-CPU scene asset usage scanner producing [`SceneAssetSummary`] entries for the Studio
//! Asset Manager and floating Asset Preview sub-window.

use crate::scene::{
    LoadedProjectAsset, ProjectAssetBindings, SceneAssetEntry, canonicalize_base,
    classify_asset_origin_with_base,
};
use engine_assets::{
    AssetRecord, AssetRegistry, MaterialAsset, MeshAsset, MeshFlags, NaniteAssemblyAsset,
    SkeletonAsset, TextureAsset,
};
use engine_core::{AssetHandle, AssetId};
use engine_telemetry::{AssetCategory, SceneAssetSummary};
use engine_world::{
    AssemblyComponent, AuthoredLayerKind, AuthoredSlotKey, ChunkResidency, ChunkSource,
    FastGeoPage, MaterialComponent, MeshComponent, SkeletonComponent, World,
    static_scene::StaticScene,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[cfg(test)]
mod tests;

#[derive(Default)]
struct Usage {
    counts: HashMap<(AssetCategory, AssetId), u32>,
    mesh_materials: HashMap<AssetId, HashMap<AssetId, u32>>,
    assemblies: HashMap<AssetId, u32>,
}

impl Usage {
    fn add(&mut self, category: AssetCategory, id: AssetId, count: u32) {
        if id.is_valid() {
            *self.counts.entry((category, id)).or_default() += count;
        }
    }

    fn mesh(&mut self, mesh: AssetId, material: AssetId, count: u32) {
        self.add(AssetCategory::Mesh, mesh, count);
        self.add(AssetCategory::Material, material, count);
        if mesh.is_valid() && material.is_valid() {
            *self
                .mesh_materials
                .entry(mesh)
                .or_default()
                .entry(material)
                .or_default() += count;
        }
    }

    fn visual(&mut self, mesh: AssetId, mat: AssetId, assembly: AssetId, count: u32) {
        if assembly.is_valid() {
            *self.assemblies.entry(assembly).or_default() += count;
        } else {
            self.mesh(mesh, mat, count);
        }
    }

    fn fast_geo(&mut self, page: &FastGeoPage) {
        for c in &page.clusters {
            self.visual(c.mesh, c.material, c.assembly, c.len() as u32);
        }
        for i in &page.instances {
            self.visual(i.mesh, i.material, i.assembly, 1);
        }
    }

    fn collect(world: &World, assets: &AssetRegistry) -> Self {
        let mut usage = Self::default();
        // A promoted actor survives unloading its source cell. Exclude the original slot.
        let mut promoted = HashSet::new();
        let mut track = |id| {
            if world.authored_cell(id).is_none()
                && let Some(key) = world.authored_slot_key(id)
            {
                promoted.insert(key);
            }
        };
        for (id, mesh, mat) in world.query2::<MeshComponent, MaterialComponent>() {
            track(id);
            usage.mesh(mesh.0, mat.0, 1);
        }
        for (id, assembly) in world.query::<AssemblyComponent>() {
            track(id);
            *usage.assemblies.entry(assembly.0).or_default() += 1;
        }
        for (id, skel) in world.query::<SkeletonComponent>() {
            track(id);
            usage.add(AssetCategory::Skeleton, skel.0, 1);
        }

        for (_, row) in world.persistence().dormant_entities() {
            usage.visual(row.mesh, row.material, row.assembly, 1);
            usage.add(AssetCategory::Skeleton, row.skeleton, 1);
        }

        // Loaded and Activated cells already supply ECS rows. FastGeo may still be staged.
        for source in world.blueprints().values() {
            let ChunkSource::Memory { blueprint: bp, .. } = source else {
                continue;
            };
            if let Some(page) = &bp.fast_geo
                && world.fast_geo_page(page.coord, page.page_tag).is_none()
            {
                usage.fast_geo(page);
            }
            if world.chunk_residency(bp.coord) != ChunkResidency::Unloaded {
                continue;
            }
            for (layer, rows) in [
                (AuthoredLayerKind::Shared, &bp.shared_entities),
                (AuthoredLayerKind::Detail, &bp.detail_entities),
            ] {
                for (index, row) in rows.iter().enumerate() {
                    let slot = AuthoredSlotKey {
                        layer,
                        index: index as u32,
                    };
                    if promoted.contains(&(bp.coord, slot))
                        || world.persistence().is_destroyed(bp.coord, slot)
                        || world.persistence().is_dormant_slot(bp.coord, slot)
                    {
                        continue;
                    }
                    usage.visual(row.mesh, row.material, row.assembly, 1);
                    usage.add(AssetCategory::Skeleton, row.skeleton, 1);
                }
            }
        }
        if let Some(scene) = world.resource::<StaticScene>() {
            for page in scene.pages().iter().filter(|p| !p.is_aggregate()) {
                usage.mesh(page.mesh, page.material, page.rows.len() as u32);
            }
        }
        for page in world.fast_geo_pages() {
            usage.fast_geo(page);
        }

        // Expand each distinct assembly once, retaining repeated part placements.
        for (id, count) in std::mem::take(&mut usage.assemblies) {
            if let Some(assembly) = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(id)) {
                for placement in &assembly.placements {
                    if let Some(part) = assembly.parts.get(placement.part_index as usize) {
                        usage.mesh(part.mesh.id, part.material.id, count);
                    }
                }
            }
        }
        usage
    }

    fn representative(&self, mesh: AssetId) -> Option<AssetId> {
        self.mesh_materials
            .get(&mesh)?
            .iter()
            .max_by_key(|&(&id, &count)| (count, std::cmp::Reverse(id)))
            .map(|(&id, _)| id)
    }
}

type ManifestIds<'a> = HashMap<(AssetCategory, AssetId), &'a str>;

fn manifest_ids<'a>(world: &World, entries: &'a [SceneAssetEntry]) -> ManifestIds<'a> {
    use AssetCategory::*;
    let mut ids = HashMap::new();
    let Some(bindings) = world.resource::<ProjectAssetBindings>() else {
        return ids;
    };
    for entry in entries {
        let mut bind = |category, id| {
            ids.entry((category, id)).or_insert(entry.id.as_str());
        };
        match bindings.entries.get(&entry.id) {
            Some(LoadedProjectAsset::Model { scene }) => {
                for inst in &scene.instances {
                    bind(Mesh, inst.mesh.id);
                    bind(Material, inst.material.id);
                    if let Some(sk) = inst.skeleton {
                        bind(Skeleton, sk.id);
                    }
                }
                for sk in &scene.skeletons {
                    bind(Skeleton, sk.id);
                }
            }
            Some(LoadedProjectAsset::Texture { handle, card }) => {
                bind(Texture, handle.id);
                if let Some((mesh, material)) = card {
                    bind(Material, material.id);
                    bind(Mesh, mesh.id);
                }
            }
            None => {}
        }
    }
    ids
}

fn mesh_detail(mesh: &MeshAsset, rec: Option<&AssetRecord>) -> String {
    let (verts, tris) = if !mesh.positions.is_empty() {
        (mesh.positions.len(), mesh.indices.len() / 3)
    } else if let Some(r) = rec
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
    format!(
        "{} tris · {} verts · R={:.1}m · {}",
        tris, verts, mesh.bounds_radius, flag_str
    )
}

/// Count logical instances from live ECS, cold memory blueprints and source geometry.
/// File-backed cells contribute rows only while resident. Inventory never requests I/O for cells.
pub fn build_scene_asset_inventory(
    world: &World,
    assets: &AssetRegistry,
    scene_dir: &Path,
    declared_assets: &[SceneAssetEntry],
) -> Vec<SceneAssetSummary> {
    let mut usage = Usage::collect(world, assets);
    let materials = assets.iter::<MaterialAsset>();
    for (_, mat) in &materials {
        let ids = mat.texture_ids();
        for (index, &id) in ids.iter().enumerate() {
            if !ids[..index].contains(&id) {
                usage.add(AssetCategory::Texture, id, 1);
            }
        }
    }
    let manifest = manifest_ids(world, declared_assets);
    let base = canonicalize_base(scene_dir);
    let mut out = Vec::new();
    let mut push = |category: AssetCategory,
                    id: AssetId,
                    name: &str,
                    record: Option<AssetRecord>,
                    detail_line: String,
                    preview_material_id: Option<AssetId>| {
        let (key, source_path) =
            record.map_or_else(|| (name.to_owned(), None), |r| (r.key, r.source_path));
        let (origin, display_path) = classify_asset_origin_with_base(source_path.as_deref(), &base);
        let file_exists = source_path.as_ref().is_none_or(|p| p.exists());
        out.push(SceneAssetSummary {
            id,
            key,
            display_name: clean_display_name(name),
            category,
            origin,
            source_path,
            display_path,
            manifest_asset_id: manifest.get(&(category, id)).map(|&s| s.to_owned()),
            usage_count: usage.counts.get(&(category, id)).copied().unwrap_or(0),
            detail_line,
            preview_material_id,
            file_exists,
        });
    };

    for (handle, mesh) in assets.iter::<MeshAsset>() {
        let rec = assets.record::<MeshAsset>(handle.id);
        let detail = mesh_detail(&mesh, rec.as_ref());
        push(
            AssetCategory::Mesh,
            handle.id,
            &mesh.name,
            rec,
            detail,
            usage.representative(handle.id),
        );
    }
    for (handle, mat) in materials {
        let tex_n = mat
            .texture_slots()
            .iter()
            .filter(|(t, _)| t.is_some())
            .count();
        let detail = format!(
            "{:?} · R={:.2} M={:.2} · {} tex",
            mat.shading, mat.roughness, mat.metallic, tex_n
        );
        push(
            AssetCategory::Material,
            handle.id,
            &mat.name,
            assets.record::<MaterialAsset>(handle.id),
            detail,
            Some(handle.id),
        );
    }
    for (handle, tex) in assets.iter::<TextureAsset>() {
        let detail = format!(
            "{}×{} · {} · {:.0} KiB",
            tex.width,
            tex.height,
            if tex.srgb { "sRGB" } else { "Linear" },
            tex.rgba8.len() as f64 / 1024.0
        );
        push(
            AssetCategory::Texture,
            handle.id,
            &tex.name,
            assets.record::<TextureAsset>(handle.id),
            detail,
            None,
        );
    }
    for (handle, skel) in assets.iter::<SkeletonAsset>() {
        push(
            AssetCategory::Skeleton,
            handle.id,
            &skel.name,
            assets.record::<SkeletonAsset>(handle.id),
            format!("{} joints", skel.joint_names.len()),
            None,
        );
    }

    // Sort: declared manifest entries first, then highest usage count, then category & name.
    out.sort_by(|a, b| {
        b.manifest_asset_id
            .is_some()
            .cmp(&a.manifest_asset_id.is_some())
            .then_with(|| b.usage_count.cmp(&a.usage_count))
            .then_with(|| a.category.cmp(&b.category))
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.id.cmp(&b.id))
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
