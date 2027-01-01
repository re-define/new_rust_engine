//! The render partition owns immutable blocks, independently of the ECS cells.
//! Only the selected block handles cross the game/render thread boundary.
mod aggregate;
pub use aggregate::cache::ReductionCache;
pub mod archive;
mod build;
pub mod handoff;
#[cfg(test)]
mod tests;

use crate::{
    ChunkBlueprint, ClusterGeometryComponent, EntitySpawnDesc, FastGeoCellTransformer,
    FastGeoTransformMode, GeometryMode, RepresentationConfig, RepresentationIndex,
    RepresentationNode, World,
};
use anyhow::{Result, ensure};
use engine_assets::{
    AssetCursor, AssetRegistry, FOLIAGE_BONE_COUNT, MaterialAsset, MeshAsset, MeshFlags,
    foliage_wind_variant,
};
pub use engine_assets::{
    FAST_GEO_PAGE_BIT, StaticFrame, StaticPage, StaticRow, mat4_to_rows3, max_scale,
};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use engine_gpu_abi::FAR_SHADOW_MIN_RADIUS_M;
use glam::{DVec3, Mat4, Vec3};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use engine_assets::pack_unorm8x4;

pub struct StaticScene {
    pages: Arc<[Arc<StaticPage>]>,
    pub has_wind: bool,
    dependencies: HashSet<AssetId>,
    mesh_cursor: AssetCursor,
    material_cursor: AssetCursor,
    leaf_m: f32,
    archive: Option<archive::Archive>,
}
impl StaticScene {
    pub fn accepts_feedback(&self, stamp: &engine_assets::StaticDirectoryStamp) -> bool {
        stamp.matches(&self.pages)
    }

    pub fn pages(&self) -> &[Arc<StaticPage>] {
        &self.pages
    }
    pub fn page(&self, id: u32) -> &StaticPage {
        &self.pages[id as usize]
    }
    /// A cold generated mesh still uses the original pages for this frame.
    pub fn is_ready(&self, page: &StaticPage) -> bool {
        !self.archive.as_ref().is_some_and(|a| a.cold(page))
    }
    pub fn archive_stats(&self) -> Option<archive::ArchiveStats> {
        self.archive.as_ref().map(|archive| archive.stats())
    }
    pub fn original_rows(&self) -> usize {
        self.pages
            .iter()
            .filter(|p| !p.is_aggregate())
            .map(|p| p.rows.len())
            .sum()
    }

    pub fn snapshot(world: &World, base: Option<u32>, prev: Option<u32>) -> StaticFrame {
        let (Some(scene), Some(selection)) = (
            world.resource::<StaticScene>(),
            world.representation_selection(),
        ) else {
            return StaticFrame::default();
        };
        let mut pages = Vec::with_capacity(selection.visible.len());
        let mut fallback = HashSet::new();
        let mut fallback_pages = 0;
        for &id in &selection.visible {
            let page = &scene.pages[id as usize];
            if scene.is_ready(page) {
                pages.push(Arc::clone(page));
            } else {
                fallback_pages += 1;
                for &i in &page.sources {
                    fallback.insert(i);
                    pages.push(Arc::clone(&scene.pages[i as usize]));
                }
            }
        }
        let mut prewarm = Vec::with_capacity(selection.prewarm.len());
        let mut prewarm_sizing = Vec::with_capacity(selection.prewarm.len());
        for (idx, &id) in selection.prewarm.iter().enumerate() {
            let p = &scene.pages[id as usize];
            if scene.is_ready(p) && (fallback.is_empty() || !fallback.contains(&id)) {
                prewarm.push(Arc::clone(p));
                let sizing = selection
                    .prewarm_requests
                    .get(idx)
                    .map_or((256.0, 512.0), |r| (r.screen_pixels, r.vt_requested_pixels));
                prewarm_sizing.push(sizing);
            }
        }
        let mut archive_meshes = std::collections::HashMap::new();
        if let Some(archive) = &scene.archive {
            for p in pages.iter().chain(&prewarm).filter(|p| p.is_aggregate()) {
                archive_meshes
                    .entry(p.mesh)
                    .or_insert_with(|| archive.lease(p.mesh));
            }
        }
        StaticFrame {
            archive_meshes,
            directory: Arc::clone(&scene.pages),
            row_count: pages.iter().map(|p| p.rows.len()).sum(),
            pages,
            fast_geo_pages: Vec::new(),
            prewarm,
            prewarm_sizing,
            overlap: None,
            boundary: None,
            clipped_transitions: false,
            fallback_pages,
            stats: selection.stats,
            wind: base.map(|b| (b, prev.unwrap_or(b))),
        }
    }
}

/// Opt in at the scene boundary. Static detail visuals and static colliders are transformed
/// via UE 5.10-style `FastGeoCellTransformer` into zero-entity compressed `FastGeoStaticCluster`
/// pages, while distant horizon geometry builds into the multi-level `StaticScene` HLOD hierarchy.
/// Remaining dynamic/named/light rows stay in regular `ChunkBlueprint` cells.
pub fn install_cells(
    world: &mut World,
    assets: &AssetRegistry,
    cells: impl IntoIterator<Item = ChunkBlueprint>,
) -> Result<()> {
    let chunk_size_m = world.config().chunk_size_m;
    let Some(cfg) = world.config().representation else {
        let transformer = FastGeoCellTransformer {
            chunk_size_m,
            transform_mode: FastGeoTransformMode::Auto,
            pack_detail_visuals: true,
            pack_shared_visuals: true,
        };
        for mut cell in cells {
            transformer.transform_blueprint(&mut cell);
            if !(cell.shared_entities.is_empty()
                && cell.detail_entities.is_empty()
                && cell.fast_geo.is_none())
            {
                world.register_chunk_blueprint(cell);
            }
        }
        return Ok(());
    };
    let transformer = FastGeoCellTransformer {
        chunk_size_m,
        transform_mode: FastGeoTransformMode::Auto,
        pack_detail_visuals: true,
        // Horizon `shared_entities` visuals build into the multi-level HLOD hierarchy below;
        // their static colliders & NaniteAssembly props still migrate cleanly into `FastGeoPage`.
        pack_shared_visuals: false,
    };
    let mut source = build::Sources::default();
    if let Some(scene) = world.resource::<StaticScene>() {
        source.retain_pages(scene, assets)?;
    }
    let mut remaining = Vec::new();
    for mut cell in cells {
        // 1. FastGeo cell transform: packs static colliders, NaniteAssembly props, and cell-local
        //    static detail visuals into compressed zero-entity `FastGeoStaticCluster` batches.
        transformer.transform_blueprint(&mut cell);
        // 2. Distant HLOD representation extraction for horizon `shared_entities`.
        source.extract(&mut cell.shared_entities, true, cfg, assets)?;
        if !(cell.shared_entities.is_empty()
            && cell.detail_entities.is_empty()
            && cell.fast_geo.is_none())
        {
            remaining.push(cell);
        }
    }
    source.publish(world, cfg, assets)?;
    for cell in remaining {
        world.register_chunk_blueprint(cell);
    }
    Ok(())
}

/// A mesh reload may change bounds or invalidate a merged mesh. Rebuild from
/// the compact originals once before the next selection, never from live ECS.
pub fn refresh(world: &mut World, assets: &AssetRegistry) -> Result<()> {
    let Some(scene) = world.resource_mut::<StaticScene>() else {
        return Ok(());
    };
    let mesh_delta = assets.poll_changes_of::<MeshAsset>(&mut scene.mesh_cursor);
    let mat_delta = assets.poll_changes_of::<MaterialAsset>(&mut scene.material_cursor);
    let deps_hit = |ids: Option<&[AssetId]>| {
        ids.is_none_or(|ids| ids.iter().any(|id| scene.dependencies.contains(id)))
    };
    if !deps_hit(mesh_delta.as_slice()) && !deps_hit(mat_delta.as_slice()) {
        return Ok(());
    }
    let mut source = build::Sources::default();
    source.retain_pages(scene, assets)?;
    let cfg = world
        .config()
        .representation
        .expect("installed representation config");
    source.publish(world, cfg, assets)
}
