//! Incremental zero-entity FastGeoPage extraction driven by `MessageCursor<FastGeoDelta>`.
//!
//! Regular static clusters compile ONCE per mount into immutable `Arc<StaticPage>`s feeding
//! `StaticFrame::fast_geo_pages` (O(1) GPU persistent `Blocks` slots + parallel `RayScene` emit),
//! while `NaniteAssembly` clusters and uncompacted flat instances emit into cached `RenderColumns`
//! for GPU zero-flatten slots.

mod alloc;
pub(super) use alloc::{FastGeoPageIdAllocator, FastGeoSlotAllocator};

use super::geometry::{LocalBounds, Source};
use super::{ExtractionCache, SharedRenderPage};
use engine_assets::{
    AssetRegistry, ClusterGeometryComponent, MaterialKey, MeshAsset,
    foliage::{FOLIAGE_BONE_COUNT, foliage_wind_variant},
};
use engine_core::{AssetHandle, AssetId, EntityTags};
use engine_render_api::{
    CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, RenderBatch, RenderBounds, RenderColumns,
    RenderGeometry, RenderSkin, RenderSurface, RenderTransform, pack_unorm8x4,
};
use engine_world::static_scene::{StaticPage, StaticRow};
use engine_world::{FastGeoPage, FastGeoPageKey, FastGeoStaticCluster, World};
use glam::{DVec3, Mat4, Quat, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(super) struct FastGeoCacheEntry {
    dependencies: Vec<Source>,
    static_page_ids: Vec<u32>,
    static_pages: Vec<(Arc<StaticPage>, f32)>,
    static_page_rows: usize,
    columns: SharedRenderPage,
}

#[derive(Clone, Copy)]
struct ColumnSourceSpec {
    local_center: Vec3,
    local_radius: f32,
    has_joints: bool,
    geom: RenderGeometry,
    surface: RenderSurface,
}

struct FastGeoColumnWriter {
    cols: RenderColumns,
    foliage_offsets: (Option<u32>, Option<u32>),
}

impl FastGeoColumnWriter {
    fn new(capacity: usize, foliage_offsets: (Option<u32>, Option<u32>)) -> Self {
        let mut cols = RenderColumns::default();
        if capacity > 0 {
            cols.geometry.reserve(capacity);
            cols.surfaces.reserve(capacity);
            cols.transforms.reserve(capacity);
            cols.bounds.reserve(capacity);
            cols.skins.reserve(capacity);
        }
        Self {
            cols,
            foliage_offsets,
        }
    }

    fn push(
        &mut self,
        world_position: DVec3,
        rotation: Quat,
        scale: Vec3,
        bounds_radius: f32,
        spec: ColumnSourceSpec,
    ) {
        let rotation_scale = RenderTransform::scale_rotation_mat3(scale, rotation);
        let (skin_offset, prev_skin_offset, skin_count) = if let Some(base) = self.foliage_offsets.0
            && spec.has_joints
            && spec.geom.wind
        {
            let variant = foliage_wind_variant(world_position);
            let rel_off = (variant * FOLIAGE_BONE_COUNT) as u32;
            let curr_off = base + rel_off;
            let prev_off = self
                .foliage_offsets
                .1
                .map(|pb| pb + rel_off)
                .unwrap_or(curr_off);
            (curr_off, prev_off, FOLIAGE_BONE_COUNT as u32)
        } else {
            (u32::MAX, u32::MAX, 0)
        };
        let max_scl = scale.abs().max_element().max(0.01);
        let bounds_offset_w = rotation_scale.mul_vec3(spec.local_center);
        let bounds_center_world = world_position + bounds_offset_w.as_dvec3();
        let world_radius = (spec.local_radius * max_scl).max(bounds_radius);
        let xf = RenderTransform {
            position: world_position,
            rotation_scale,
        };
        self.cols.geometry.push(spec.geom);
        self.cols.surfaces.push(spec.surface);
        self.cols.transforms.push(xf);
        self.cols.bounds.push(RenderBounds {
            center: bounds_center_world,
            radius: world_radius,
        });
        self.cols.skins.push(RenderSkin {
            offset: skin_offset,
            previous: prev_skin_offset,
            count: skin_count,
        });
    }
}

fn compile_static_cluster(
    cluster: &FastGeoStaticCluster,
    mesh_id: AssetId,
    mesh: &MeshAsset,
    foliage: Option<engine_assets::FoliageGeometry>,
    chunk_origin: DVec3,
    alloc_page_id: impl FnOnce() -> u32,
) -> Option<Arc<StaticPage>> {
    let wind = cluster
        .tags
        .intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
    let policy = ClusterGeometryComponent::from_tags(cluster.tags);
    let cast_shadow = cluster.tags.contains(EntityTags::CAST_SHADOW);
    let has_joints = !mesh.joints.is_empty();
    let origin = match &cluster.transforms {
        engine_world::FastGeoTransformStorage::CompressedFp32 { cell_origin, .. } => *cell_origin,
        engine_world::FastGeoTransformStorage::UncompressedFp64 { .. } => chunk_origin,
    };
    let mut rows = Vec::with_capacity(cluster.len());
    let mut lo = DVec3::INFINITY;
    let mut hi = DVec3::NEG_INFINITY;
    let mut max_scl = 0.0f32;
    let mut far_shadow = false;
    cluster
        .transforms
        .for_each_world(|_, world_position, rotation, scale, bounds_radius| {
            let local_pos = (world_position - origin).as_vec3();
            let model = Mat4::from_scale_rotation_translation(scale, rotation, local_pos);
            let wind_offset = if wind && has_joints {
                (foliage_wind_variant(world_position) * FOLIAGE_BONE_COUNT) as u32
            } else {
                u32::MAX
            };
            let row = StaticRow::from_model(model, mesh, bounds_radius, wind_offset);
            let r = row.bounds[3];
            far_shadow |= cast_shadow && r >= FAR_SHADOW_MIN_RADIUS_M;
            let c = row.center().as_dvec3();
            lo = lo.min(c - f64::from(r));
            hi = hi.max(c + f64::from(r));
            max_scl = max_scl.max(engine_world::static_scene::max_scale(model));
            rows.push(row);
        });
    if rows.is_empty() {
        return None;
    }
    let center_local = ((lo + hi) * 0.5).as_vec3();
    let radius = rows
        .iter()
        .map(|r| r.center().distance(center_local) + r.bounds[3])
        .fold(0.0f32, f32::max);
    let row_count = rows.len();
    let id = alloc_page_id();
    Some(Arc::new(StaticPage {
        id,
        origin,
        mesh: mesh_id,
        material: cluster.material,
        foliage,
        tint: pack_unorm8x4(cluster.tint),
        policy,
        wind: wind && has_joints,
        cast_shadow,
        far_shadow,
        horizon: false,
        rows: rows.into_boxed_slice(),
        sources: Box::new([]),
        original_rows: row_count as u32,
        center: origin + center_local.as_dvec3(),
        radius,
        max_scale: max_scl,
    }))
}

/// Compiling an assembly records even its currently missing parts. Bindings
/// removed by a hot edit are unlinked before the new dependency set is published.
#[derive(Default)]
struct PageSources {
    dependencies: HashSet<Source>,
    bounds: HashMap<Source, Option<LocalBounds>>,
    wind_columns: bool,
}

impl PageSources {
    fn spec(
        &mut self,
        source: Source,
        assets: &AssetRegistry,
        tags: EntityTags,
        material: AssetId,
        tint: [f32; 4],
    ) -> Option<ColumnSourceSpec> {
        let bounds = (*self.bounds.entry(source).or_insert_with(|| {
            self.dependencies.insert(source);
            let (bounds, parts) = source.load_bounds(assets);
            self.dependencies
                .extend(parts.into_iter().map(Source::Mesh));
            bounds
        }))?;
        let wind = tags.intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
        self.wind_columns |= bounds.has_joints && wind;
        let (mesh, assembly) = match source {
            Source::Mesh(id) => (id, AssetId::INVALID),
            Source::Assembly(id) => (AssetId::INVALID, id),
        };
        Some(ColumnSourceSpec {
            local_center: Vec3::from_array(bounds.center),
            local_radius: bounds.radius,
            has_joints: bounds.has_joints,
            geom: RenderGeometry {
                mesh: AssetHandle::new(mesh),
                assembly,
                policy: ClusterGeometryComponent::from_tags(tags),
                cast_shadow: tags.contains(EntityTags::CAST_SHADOW),
                coverage: 0,
                wind,
            },
            surface: RenderSurface {
                material: MaterialKey::new(material),
                tint,
            },
        })
    }
}

impl ExtractionCache {
    pub(super) fn reset_fast_geo_cache(&mut self) {
        self.fast_geo_cache.clear();
        self.fast_geo_dependents.clear();
        self.fast_geo_wind_columns.clear();
        self.fast_geo_slots.reset();
        self.fast_geo_page_ids.reset();
    }

    fn unlink_fast_geo_entry(&mut self, key: &FastGeoPageKey) -> Option<FastGeoCacheEntry> {
        let entry = self.fast_geo_cache.remove(key)?;
        for source in &entry.dependencies {
            if let Some(users) = self.fast_geo_dependents.get_mut(source) {
                users.remove(key);
                if users.is_empty() {
                    self.fast_geo_dependents.remove(source);
                }
            }
        }
        self.fast_geo_wind_columns.remove(key);
        Some(entry)
    }

    fn evict_fast_geo_entry(&mut self, key: &FastGeoPageKey) {
        if let Some(entry) = self.unlink_fast_geo_entry(key) {
            self.fast_geo_slots.free(&entry.columns.entities);
            self.fast_geo_page_ids.free_all(&entry.static_page_ids);
        }
    }

    fn poll_dirty_fast_geo_mounts(
        &mut self,
        world: &World,
        updates: Option<&HashSet<Source>>,
    ) -> Vec<FastGeoPageKey> {
        let mut dirty = Vec::new();
        if self.fast_geo_world != world.world_id() || world.messages_missed(&self.fast_geo_cursor) {
            self.fast_geo_world = world.world_id();
            world
                .read_messages(&mut self.fast_geo_cursor)
                .for_each(drop);
            self.reset_fast_geo_cache();
            dirty.extend(world.fast_geo_pages().map(|p| p.key()));
        } else {
            let mut cursor = self.fast_geo_cursor;
            for event in world.read_messages(&mut cursor) {
                match *event {
                    engine_world::FastGeoDelta::Unmounted { key } => {
                        self.evict_fast_geo_entry(&key)
                    }
                    engine_world::FastGeoDelta::Mounted { key } => dirty.push(key),
                }
            }
            self.fast_geo_cursor = cursor;
            if let Some(updates) = updates {
                for source in updates {
                    if let Some(users) = self.fast_geo_dependents.get(source) {
                        dirty.extend(users.iter().copied());
                    }
                }
            } else {
                dirty.extend(self.fast_geo_cache.keys().copied());
            }
            if self.fast_geo_foliage_offsets != self.render_world.foliage_offsets {
                dirty.extend(self.fast_geo_wind_columns.iter().copied());
            }
        }
        self.fast_geo_foliage_offsets = self.render_world.foliage_offsets;
        dirty.sort_unstable_by_key(|key| (key.coord.z, key.coord.x, key.coord.y, key.page_tag));
        dirty.dedup();
        dirty
    }

    pub fn fast_geo_slot_stats(&self) -> engine_telemetry::FastGeoSlotStats {
        self.fast_geo_slots.stats()
    }

    fn bind_column_slots(&mut self, columns: &mut RenderColumns, old: Option<Arc<RenderColumns>>) {
        if let Some(old) = old {
            let same_rows = old.len() == columns.geometry.len()
                && old
                    .geometry
                    .iter()
                    .zip(&columns.geometry)
                    .all(|(a, b)| a.mesh.id == b.mesh.id && a.assembly == b.assembly);
            if same_rows {
                columns.entities = match Arc::try_unwrap(old) {
                    Ok(owned) => owned.entities,
                    Err(shared) => shared.entities.clone(),
                };
                return;
            }
            self.fast_geo_slots.free(&old.entities);
        }
        self.fast_geo_slots
            .allocate(columns.geometry.len(), &mut columns.entities);
    }

    fn compile_fast_geo_page(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        key: FastGeoPageKey,
        page: &FastGeoPage,
    ) -> usize {
        let col_needed: usize = page.instances.len()
            + page
                .clusters
                .iter()
                .filter(|c| c.assembly.is_valid())
                .map(|c| c.len())
                .sum::<usize>();
        let (old_columns, recycled_ids) = match self.unlink_fast_geo_entry(&key) {
            Some(old) => (Some(old.columns.into_columns()), old.static_page_ids),
            None => (None, Vec::new()),
        };
        let mut sources = PageSources::default();
        let mut writer = FastGeoColumnWriter::new(col_needed, self.fast_geo_foliage_offsets);
        let mut page_static_pages = Vec::with_capacity(page.clusters.len());
        let mut page_static_ids = Vec::with_capacity(page.clusters.len());
        let mut page_static_rows = 0usize;
        let mut recycle_cursor = 0usize;
        let chunk_origin = world.chunk_origin(page.coord);

        // Fast path 1: type-homogeneous `FastGeoStaticCluster` batches.
        // - Regular static meshes compile directly into immutable `Arc<StaticPage>`s
        //   for O(1) GPU persistent `Blocks` reuse and multi-threaded `RayScene` emission.
        // - `NaniteAssembly` clusters emit into `RenderColumns` for GPU zero-flatten slots.
        for cluster in &page.clusters {
            if !cluster.tags.contains(EntityTags::VISIBLE) || cluster.is_empty() {
                continue;
            }
            let Some(source) = Source::new(cluster.mesh, cluster.assembly) else {
                continue;
            };
            match source {
                Source::Mesh(mesh_id) => {
                    sources.dependencies.insert(source);
                    let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(mesh_id)) else {
                        continue;
                    };
                    let foliage = assets
                        .get(AssetHandle::<engine_assets::FoliageGeometry>::new(mesh_id))
                        .as_deref()
                        .copied();
                    if let Some(f) = foliage {
                        sources.dependencies.insert(Source::Mesh(f.ray_mesh));
                    }
                    if let Some(sp) = compile_static_cluster(
                        cluster,
                        mesh_id,
                        &mesh,
                        foliage,
                        chunk_origin,
                        || {
                            if recycle_cursor < recycled_ids.len() {
                                let id = recycled_ids[recycle_cursor];
                                recycle_cursor += 1;
                                id
                            } else {
                                self.fast_geo_page_ids.alloc()
                            }
                        },
                    ) {
                        page_static_ids.push(sp.id);
                        page_static_rows += sp.rows.len();
                        page_static_pages.push((sp, cluster.max_draw_distance_m));
                    }
                }
                Source::Assembly(_) => {
                    let Some(spec) =
                        sources.spec(source, assets, cluster.tags, cluster.material, cluster.tint)
                    else {
                        continue;
                    };
                    cluster.transforms.for_each_world(
                        |_, world_position, rotation, scale, bounds_radius| {
                            writer.push(world_position, rotation, scale, bounds_radius, spec);
                        },
                    );
                }
            }
        }
        if recycle_cursor < recycled_ids.len() {
            self.fast_geo_page_ids
                .free_all(&recycled_ids[recycle_cursor..]);
        }

        // Fast path 2: uncompacted flat FastGeoInstances (backward compatibility).
        for inst in &page.instances {
            if !inst.tags.contains(EntityTags::VISIBLE) {
                continue;
            }
            let Some(source) = Source::new(inst.mesh, inst.assembly) else {
                continue;
            };
            let Some(spec) = sources.spec(source, assets, inst.tags, inst.material, inst.tint)
            else {
                continue;
            };
            writer.push(
                inst.world_position,
                inst.rotation,
                inst.scale,
                inst.bounds_radius,
                spec,
            );
        }

        self.bind_column_slots(&mut writer.cols, old_columns);
        for &source in &sources.dependencies {
            self.fast_geo_dependents
                .entry(source)
                .or_default()
                .insert(key);
        }
        if sources.wind_columns {
            self.fast_geo_wind_columns.insert(key);
        }
        let compiled = page_static_rows + writer.cols.len();
        self.fast_geo_cache.insert(
            key,
            FastGeoCacheEntry {
                dependencies: sources.dependencies.into_iter().collect(),
                static_page_ids: page_static_ids,
                static_pages: page_static_pages,
                static_page_rows: page_static_rows,
                columns: SharedRenderPage::new(writer.cols),
            },
        );
        compiled
    }

    /// Consume mount events and asset edits once per simulation frame.
    pub(super) fn prepare_fast_geo_pages(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        updates: Option<&HashSet<Source>>,
    ) -> usize {
        self.fast_geo_slots.begin_frame();
        let dirty_mounts = self.poll_dirty_fast_geo_mounts(world, updates);

        if world.fast_geo_page_count() == 0 {
            if !self.fast_geo_cache.is_empty() {
                self.reset_fast_geo_cache();
            }
            return 0;
        }

        let mut compiled = 0;
        for key in dirty_mounts {
            let Some(page) = world.fast_geo_page(key.coord, key.page_tag) else {
                self.evict_fast_geo_entry(&key);
                continue;
            };
            compiled += self.compile_fast_geo_page(world, assets, key, page);
        }

        compiled
    }

    pub(super) fn extract_fast_geo_pages(
        &mut self,
        camera: &CameraSnapshot,
        compiled: usize,
        batches: &mut Vec<RenderBatch>,
    ) -> (Vec<Arc<StaticPage>>, usize) {
        let mut fast_geo_static_pages = Vec::new();
        let mut fast_geo_static_rows = 0usize;
        let mut cached = 0;
        for entry in self.fast_geo_cache.values() {
            cached += entry.columns.len() + entry.static_page_rows;
            for (sp, max_dist) in &entry.static_pages {
                if *max_dist > 0.0 {
                    let edge_dist = (sp.center - camera.world_pos).length() - f64::from(sp.radius);
                    if edge_dist > f64::from(*max_dist) {
                        continue;
                    }
                }
                fast_geo_static_rows += sp.rows.len();
                fast_geo_static_pages.push(sp.clone());
            }
            if !entry.columns.is_empty() {
                batches.push(RenderBatch::Shared(entry.columns.clone()));
            }
        }
        self.reused_items += cached - compiled;
        (fast_geo_static_pages, fast_geo_static_rows)
    }
}
