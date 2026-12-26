//! The render partition owns immutable blocks, independently of the ECS cells.
//! Only the selected block handles cross the game/render thread boundary.
mod aggregate;
pub use aggregate::HlodLayerType;
pub use aggregate::cache::ReductionCache;
pub mod archive;
mod build;
pub mod handoff;
#[cfg(test)]
mod tests;

use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use engine_assets::{
    AssetCursor, AssetRegistry, FOLIAGE_BONE_COUNT, MaterialAsset, MeshAsset, MeshFlags,
    foliage_wind_variant,
};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use engine_gpu_abi::FAR_SHADOW_MIN_RADIUS_M;
use crate::{
    ChunkBlueprint, ClusterGeometryComponent, EntitySpawnDesc, FastGeoCellTransformer,
    FastGeoTransformMode, GeometryMode, RepresentationConfig, RepresentationIndex,
    RepresentationNode, RepresentationStats, World,
};
use glam::{DVec3, Mat4, Vec3};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

#[inline]
fn pack_unorm8x4(c: [f32; 4]) -> u32 {
    let r = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let g = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let b = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let a = (c[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    r | (g << 8) | (b << 16) | (a << 24)
}

#[inline]
fn mat4_to_rows3(m: Mat4) -> [[f32; 4]; 3] {
    [
        [m.x_axis.x, m.y_axis.x, m.z_axis.x, m.w_axis.x],
        [m.x_axis.y, m.y_axis.y, m.z_axis.y, m.w_axis.y],
        [m.x_axis.z, m.y_axis.z, m.z_axis.z, m.w_axis.z],
    ]
}

/// High bit set on `StaticPage::id` for zero-entity `FastGeoStaticCluster` pages so they
/// share the persistent GPU `Blocks` slot allocator and parallel `RayScene` static emitter
/// without colliding with `StaticScene` HLOD page directory indices.
pub const FAST_GEO_PAGE_BIT: u32 = 1 << 31;

/// Transform and sphere relative to the block origin. Assets, draw flags,
/// shadow policy, and spatial ownership are stored once on the block.
#[derive(Clone, Copy, Debug, Pod, Zeroable, serde::Serialize, serde::Deserialize)]
#[repr(C)]
pub struct StaticRow {
    pub model: [[f32; 4]; 3],
    pub bounds: [f32; 4],
    pub radius_floor: f32,
    pub wind_offset: u32,
}
const _: () = assert!(std::mem::size_of::<StaticRow>() == 72);
impl StaticRow {
    pub fn model_at(&self, delta: DVec3) -> Mat4 {
        let [x, y, z] = self.model;
        let mut m = Mat4::from_cols_array_2d(&[x, y, z, [0., 0., 0., 1.]]).transpose();
        m.w_axis += (delta.as_vec3()).extend(0.);
        m
    }
    pub fn center(&self) -> Vec3 {
        Vec3::from_slice(&self.bounds)
    }
    pub fn from_model(model: Mat4, mesh: &MeshAsset, floor: f32, wind_offset: u32) -> Self {
        let center = model.transform_point3(Vec3::from_array(mesh.bounds_center));
        let radius = (max_scale(model) * mesh.bounds_radius).max(floor);
        Self {
            model: mat4_to_rows3(model),
            bounds: center.extend(radius).to_array(),
            radius_floor: floor,
            wind_offset,
        }
    }
}
pub fn max_scale(m: Mat4) -> f32 {
    m.x_axis
        .length_squared()
        .max(m.y_axis.length_squared())
        .max(m.z_axis.length_squared())
        .sqrt()
        .max(0.01)
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct StaticPage {
    pub id: u32,
    pub origin: DVec3,
    pub mesh: AssetId,
    pub material: AssetId,
    pub tint: u32,
    pub policy: ClusterGeometryComponent,
    pub wind: bool,
    pub cast_shadow: bool,
    pub far_shadow: bool,
    pub horizon: bool,
    pub rows: Box<[StaticRow]>,
    /// Original render pages represented by this merged block. Empty for originals.
    pub sources: Box<[u32]>,
    pub original_rows: u32,
    pub center: DVec3,
    pub radius: f32,
    pub max_scale: f32,
    /// UE 5.10 HLOD layer type (`Instancing`, `MergedMesh`, or `SimplifiedMesh`).
    #[serde(default)]
    pub layer_type: HlodLayerType,
}
impl StaticPage {
    pub fn is_aggregate(&self) -> bool {
        !self.sources.is_empty()
    }
    #[inline]
    pub fn is_fast_geo(&self) -> bool {
        (self.id & FAST_GEO_PAGE_BIT) != 0
    }
    /// Returns true if any row in this static page has a negative-determinant (mirrored) 3×3 transform.
    pub fn has_mirrored_rows(&self) -> bool {
        self.rows.iter().any(|r| {
            let r0 = Vec3::new(r.model[0][0], r.model[0][1], r.model[0][2]);
            let r1 = Vec3::new(r.model[1][0], r.model[1][1], r.model[1][2]);
            let r2 = Vec3::new(r.model[2][0], r.model[2][1], r.model[2][2]);
            r0.cross(r1).dot(r2) < 0.0
        })
    }
}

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
    pub fn original_rows(&self) -> usize {
        self.pages
            .iter()
            .filter(|p| !p.is_aggregate())
            .map(|p| p.rows.len())
            .sum()
    }
}
#[derive(Default, Clone)]
pub struct StaticFrame {
    /// Keep this frame's immutable page directory alive across edits. A ray
    /// pass can resolve an aggregate to its original placements without a
    /// second per-frame copy of the instance stream.
    directory: Arc<[Arc<StaticPage>]>,
    /// Distant HLOD / representation static pages (indexed by `Handoffs` and `RepresentationIndex`).
    pub pages: Vec<Arc<StaticPage>>,
    /// Zero-entity `FastGeoStaticCluster` pages sharing the persistent GPU `Blocks` slot allocator
    /// and multi-threaded `RayScene` static emitter (`page.id & FAST_GEO_PAGE_BIT != 0`).
    pub fast_geo_pages: Vec<Arc<StaticPage>>,
    pub prewarm: Vec<Arc<StaticPage>>,
    /// Per-prewarm-page UE 5.10 screen-pixel & VT mip sizing `(screen_pixels, vt_requested_pixels)`.
    pub prewarm_sizing: Vec<(f32, f32)>,
    pub overlap: Option<Box<handoff::Overlap>>,
    pub boundary: Option<Box<handoff::Overlap>>,
    /// A visibility-only fade was shortened to respect the presentation budget.
    pub clipped_transitions: bool,
    pub row_count: usize,
    pub stats: RepresentationStats,
    pub fallback_pages: u32,
    pub wind: Option<(u32, u32)>,
}
impl StaticFrame {
    pub fn valid_wind(&self, uploaded: usize) -> Option<(u32, u32)> {
        let palette =
            (engine_assets::FOLIAGE_WIND_VARIANTS * engine_assets::FOLIAGE_BONE_COUNT) as u32;
        self.wind.filter(|&(a, b)| {
            a.max(b).saturating_add(palette) as usize
                <= uploaded.min(engine_gpu_abi::GPU_MAX_SKIN_MATRICES)
        })
    }
    /// Iterate just one side of each cut. Prewarm pages only prepare mesh
    /// templates and the optional screen-door overlap never enters the TLAS.
    pub fn sources<'a>(
        &'a self,
        page: &'a StaticPage,
    ) -> impl Iterator<Item = &'a StaticPage> {
        let ids = if page.is_aggregate() {
            page.sources.as_ref()
        } else {
            std::slice::from_ref(&page.id)
        };
        ids.iter().map(|&id| self.directory[id as usize].as_ref())
    }

    /// All canonical static ray-tracing source pages: resolved HLOD originals plus all mounted
    /// `FastGeoStaticCluster` pages.
    pub fn all_ray_sources(&self) -> impl Iterator<Item = &StaticPage> {
        self.all_ray_source_arcs().map(|p| p.as_ref())
    }

    /// Strong-referenced variant of `all_ray_sources` allowing persistent ray pools to compare
    /// page identity by `Arc::ptr_eq` without ABA pointer-recycling risk.
    pub fn all_ray_source_arcs(&self) -> impl Iterator<Item = &Arc<StaticPage>> {
        self.pages
            .iter()
            .flat_map(|p| {
                let ids = if p.is_aggregate() {
                    p.sources.as_ref()
                } else {
                    std::slice::from_ref(&p.id)
                };
                ids.iter().map(|&id| &self.directory[id as usize])
            })
            .chain(self.fast_geo_pages.iter())
    }

    pub fn snapshot(world: &World, base: Option<u32>, prev: Option<u32>) -> Self {
        let (Some(scene), Some(selection)) = (
            world.resource::<StaticScene>(),
            world.representation_selection(),
        ) else {
            return Self::default();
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
        Self {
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
    let mesh_hit = match mesh_delta.as_slice() {
        Some(ids) => ids.iter().any(|id| scene.dependencies.contains(id)),
        None => true,
    };
    let mat_hit = match mat_delta.as_slice() {
        Some(ids) => ids.iter().any(|id| scene.dependencies.contains(id)),
        None => true,
    };
    if !mesh_hit && !mat_hit {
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
