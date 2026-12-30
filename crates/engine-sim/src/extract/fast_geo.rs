//! Incremental zero-entity FastGeoPage extraction driven by `MessageCursor<FastGeoDelta>`.
//!
//! Regular static clusters compile ONCE per mount into immutable `Arc<StaticPage>`s feeding
//! `StaticFrame::fast_geo_pages` (O(1) GPU persistent `Blocks` slots + parallel `RayScene` emit),
//! while `NaniteAssembly` clusters and uncompacted flat instances emit into cached `RenderColumns`
//! for GPU zero-flatten slots.

mod alloc;
pub(super) use alloc::{FastGeoPageIdAllocator, FastGeoSlotAllocator};

use super::ExtractionCache;
use super::geometry::Source;
use engine_assets::{
    AssetRegistry, ClusterGeometryComponent, MaterialKey, MeshAsset, NaniteAssemblyAsset,
    foliage::{FOLIAGE_BONE_COUNT, foliage_wind_variant},
};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_render_api::{
    CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, RenderBatch, RenderBounds, RenderColumns,
    RenderGeometry, RenderMotion, RenderSkin, RenderSurface, RenderTransform, pack_unorm8x4,
};
use engine_world::static_scene::{StaticPage, StaticRow};
use engine_world::{FastGeoPage, FastGeoPageKey, FastGeoStaticCluster, World};
use glam::{DVec3, Mat4, Quat, Vec3};
use std::collections::HashSet;
use std::sync::Arc;

pub(super) struct FastGeoCacheEntry {
    ptr: usize,
    asset_revision: u64,
    foliage_offsets: (Option<u32>, Option<u32>),
    slot_range: (u32, u32),
    slot_gen: u32,
    static_page_ids: Vec<u32>,
    static_pages: Vec<(Arc<StaticPage>, f32)>,
    static_page_rows: usize,
    columns: Arc<RenderColumns>,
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
    slot_start: u32,
    slot_gen: u32,
    seq_idx: u32,
    foliage_offsets: (Option<u32>, Option<u32>),
}

impl FastGeoColumnWriter {
    fn new(
        capacity: usize,
        slot_start: u32,
        slot_gen: u32,
        foliage_offsets: (Option<u32>, Option<u32>),
    ) -> Self {
        let mut cols = RenderColumns::default();
        if capacity > 0 {
            cols.entities.reserve(capacity);
            cols.geometry.reserve(capacity);
            cols.surfaces.reserve(capacity);
            cols.transforms.reserve(capacity);
            cols.history.reserve(capacity);
            cols.bounds.reserve(capacity);
            cols.skins.reserve(capacity);
        }
        Self {
            cols,
            slot_start,
            slot_gen,
            seq_idx: 0,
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
        let surrogate_entity = EntityId::new(self.slot_start + self.seq_idx, self.slot_gen);
        self.seq_idx += 1;
        let xf = RenderTransform {
            position: world_position,
            rotation_scale,
        };
        self.cols.entities.push(surrogate_entity);
        self.cols.geometry.push(spec.geom);
        self.cols.surfaces.push(spec.surface);
        self.cols.transforms.push(xf);
        self.cols.history.push(RenderMotion {
            previous: xf,
            valid: true,
            dynamic: false,
        });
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

fn assembly_source_spec(
    asm_id: AssetId,
    assets: &AssetRegistry,
    tags: EntityTags,
    material: AssetId,
    tint: [f32; 4],
) -> Option<ColumnSourceSpec> {
    let asm = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id))?;
    let wind = tags.intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
    Some(ColumnSourceSpec {
        local_center: Vec3::new(0.0, asm.bounds_radius * 0.5, 0.0),
        local_radius: asm.bounds_radius.max(1.0),
        has_joints: asm.placements.iter().any(|p| p.bone_index != u32::MAX),
        geom: RenderGeometry {
            mesh: AssetHandle::new(AssetId::INVALID),
            assembly: asm_id,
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

fn instance_source_spec(
    source: Source,
    assets: &AssetRegistry,
    tags: EntityTags,
    material: AssetId,
    tint: [f32; 4],
) -> Option<ColumnSourceSpec> {
    match source {
        Source::Mesh(mesh_id) => {
            let mesh = assets.get(AssetHandle::<MeshAsset>::new(mesh_id))?;
            let wind = tags.intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
            Some(ColumnSourceSpec {
                local_center: Vec3::from_array(mesh.bounds_center),
                local_radius: mesh.bounds_radius,
                has_joints: !mesh.joints.is_empty(),
                geom: RenderGeometry {
                    mesh: AssetHandle::new(mesh_id),
                    assembly: AssetId::INVALID,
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
        Source::Assembly(asm_id) => assembly_source_spec(asm_id, assets, tags, material, tint),
    }
}

impl ExtractionCache {
    pub(super) fn reset_fast_geo_cache(&mut self) {
        self.fast_geo_cache.clear();
        self.fast_geo_slots.reset();
        self.fast_geo_page_ids.reset();
    }

    fn evict_fast_geo_entry(&mut self, key: &FastGeoPageKey) {
        if let Some(entry) = self.fast_geo_cache.remove(key) {
            self.fast_geo_slots.free(entry.slot_range);
            self.fast_geo_page_ids.free_all(&entry.static_page_ids);
        }
    }

    fn poll_dirty_fast_geo_mounts(
        &mut self,
        world: &World,
        current_asset_rev: u64,
        current_foliage: (Option<u32>, Option<u32>),
    ) -> Vec<FastGeoPageKey> {
        let world_switched = self.fast_geo_world != world.world_id();
        let missed_fg = world.messages_missed(&self.fast_geo_cursor);
        let stamps_changed = self.fast_geo_asset_revision != current_asset_rev
            || self.fast_geo_foliage_offsets != current_foliage;

        let mut dirty_mounts = Vec::new();
        if world_switched || missed_fg {
            self.fast_geo_world = world.world_id();
            let _ = world.read_messages(&mut self.fast_geo_cursor).count();
            self.reset_fast_geo_cache();
            dirty_mounts.extend(world.fast_geo_pages().map(|p| p.key()));
        } else {
            let mut mount_set = HashSet::new();
            let mut cursor = self.fast_geo_cursor;
            for delta in world.read_messages(&mut cursor) {
                match delta {
                    engine_world::FastGeoDelta::Unmounted { key, .. } => {
                        mount_set.remove(key);
                        self.evict_fast_geo_entry(key);
                    }
                    engine_world::FastGeoDelta::Mounted { key, .. } => {
                        mount_set.insert(*key);
                    }
                }
            }
            self.fast_geo_cursor = cursor;
            if stamps_changed {
                mount_set.extend(self.fast_geo_cache.keys().copied());
            }
            dirty_mounts.extend(mount_set);
        }
        self.fast_geo_asset_revision = current_asset_rev;
        self.fast_geo_foliage_offsets = current_foliage;
        dirty_mounts
    }

    fn allocate_page_slots(
        &mut self,
        key: FastGeoPageKey,
        needed: u32,
    ) -> ((u32, u32), u32, Vec<u32>) {
        if let Some(old) = self.fast_geo_cache.remove(&key) {
            let (slot_range, slot_gen) = if old.slot_range.1 >= needed {
                (old.slot_range, old.slot_gen)
            } else {
                self.fast_geo_slots.free(old.slot_range);
                self.fast_geo_slots.alloc(needed)
            };
            (slot_range, slot_gen, old.static_page_ids)
        } else {
            let (slot_range, slot_gen) = self.fast_geo_slots.alloc(needed);
            (slot_range, slot_gen, Vec::new())
        }
    }

    fn compile_fast_geo_page(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        key: FastGeoPageKey,
        page: &Arc<FastGeoPage>,
        stamp: (usize, u64, (Option<u32>, Option<u32>)),
    ) {
        let col_needed: usize = page.instances.len()
            + page
                .clusters
                .iter()
                .filter(|c| c.assembly.is_valid())
                .map(|c| c.len())
                .sum::<usize>();
        let (slot_range, slot_gen, recycled_ids) = self.allocate_page_slots(key, col_needed as u32);

        let mut writer = FastGeoColumnWriter::new(col_needed, slot_range.0, slot_gen, stamp.2);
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
                    let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(mesh_id)) else {
                        continue;
                    };
                    if let Some(sp) =
                        compile_static_cluster(cluster, mesh_id, &mesh, chunk_origin, || {
                            if recycle_cursor < recycled_ids.len() {
                                let id = recycled_ids[recycle_cursor];
                                recycle_cursor += 1;
                                id
                            } else {
                                self.fast_geo_page_ids.alloc()
                            }
                        })
                    {
                        page_static_ids.push(sp.id);
                        page_static_rows += sp.rows.len();
                        page_static_pages.push((sp, cluster.max_draw_distance_m));
                    }
                }
                Source::Assembly(asm_id) => {
                    let Some(spec) = assembly_source_spec(
                        asm_id,
                        assets,
                        cluster.tags,
                        cluster.material,
                        cluster.tint,
                    ) else {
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
            let Some(spec) =
                instance_source_spec(source, assets, inst.tags, inst.material, inst.tint)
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

        self.fast_geo_cache.insert(
            key,
            FastGeoCacheEntry {
                ptr: stamp.0,
                asset_revision: stamp.1,
                foliage_offsets: stamp.2,
                slot_range,
                slot_gen,
                static_page_ids: page_static_ids,
                static_pages: page_static_pages,
                static_page_rows: page_static_rows,
                columns: Arc::new(writer.cols),
            },
        );
    }

    pub(super) fn extract_fast_geo_pages(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        camera: &CameraSnapshot,
        batches: &mut Vec<RenderBatch>,
    ) -> (Vec<Arc<StaticPage>>, usize) {
        let current_asset_rev = self
            .render_world
            .mesh_cursor
            .revision()
            .wrapping_add(self.render_world.assembly_cursor.revision());
        let current_foliage = self.render_world.foliage_offsets;
        let dirty_mounts =
            self.poll_dirty_fast_geo_mounts(world, current_asset_rev, current_foliage);

        if world.fast_geo_page_count() == 0 {
            if !self.fast_geo_cache.is_empty() {
                self.reset_fast_geo_cache();
            }
            return (Vec::new(), 0);
        }

        let mut freshly_compiled = HashSet::new();
        for key in dirty_mounts {
            let Some(page) = world.fast_geo_page(key.coord, key.page_tag) else {
                self.evict_fast_geo_entry(&key);
                continue;
            };
            let stamp = (
                Arc::as_ptr(page) as usize,
                current_asset_rev,
                current_foliage,
            );
            if let Some(entry) = self.fast_geo_cache.get(&key)
                && (entry.ptr, entry.asset_revision, entry.foliage_offsets) == stamp
            {
                continue;
            }
            freshly_compiled.insert(key);
            self.compile_fast_geo_page(world, assets, key, page, stamp);
        }

        let mut fast_geo_static_pages = Vec::new();
        let mut fast_geo_static_rows = 0usize;
        for (key, entry) in &self.fast_geo_cache {
            if freshly_compiled.is_empty() || !freshly_compiled.contains(key) {
                self.reused_items += entry.columns.len() + entry.static_page_rows;
            }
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
        (fast_geo_static_pages, fast_geo_static_rows)
    }
}
