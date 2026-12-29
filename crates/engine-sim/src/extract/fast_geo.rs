//! Incremental zero-entity FastGeoPage extraction driven by MessageCursor<FastGeoDelta>.
//!
//! Regular static clusters compile ONCE per mount into immutable Arc<StaticPage>s feeding
//! StaticFrame::fast_geo_pages (O(1) GPU persistent Blocks slots + parallel RayScene emit),
//! while NaniteAssembly clusters emit into cached RenderColumns for GPU zero-flatten slots.

use super::geometry::Source;
use super::{ExtractionCache, FAST_GEO_GEN_BIT};
use engine_assets::{
    AssetRegistry, ClusterGeometryComponent, MaterialKey, MeshAsset,
    foliage::{FOLIAGE_BONE_COUNT, foliage_wind_variant},
};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_render_api::{
    CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, RenderBatch, RenderBounds, RenderColumns,
    RenderGeometry, RenderMotion, RenderSkin, RenderSurface, RenderTransform, pack_unorm8x4,
};
use engine_world::World;
use glam::{DVec3, Mat4, Vec3};
use std::collections::HashSet;
use std::sync::Arc;

/// Compact, collision-free surrogate `EntityId` allocator for mounted `FastGeoPage` batches.
/// Uses `FAST_GEO_GEN_BIT` so indices start at `0` in a dedicated `FrameColumn` namespace,
/// avoiding both random-hash collisions and huge sparse directory allocations while keeping
/// GPU instance slots 100% stable across frames.
#[derive(Default)]
pub(super) struct FastGeoSlotAllocator {
    next_index: u32,
    next_gen: u32,
    free: Vec<(u32, u32)>,
}

impl FastGeoSlotAllocator {
    pub(super) fn reset(&mut self) {
        self.next_index = 0;
        self.free.clear();
        self.next_gen = self.next_gen.wrapping_add(1);
    }

    fn alloc(&mut self, count: u32) -> ((u32, u32), u32) {
        self.next_gen = self.next_gen.wrapping_add(1);
        if (self.next_gen & !FAST_GEO_GEN_BIT) == 0 {
            self.next_gen = 1;
        }
        let gen_id = self.next_gen | FAST_GEO_GEN_BIT;
        if count == 0 {
            return ((0, 0), gen_id);
        }
        if let Some(pos) = self.free.iter().position(|&(_, len)| len >= count) {
            let (start, len) = self.free[pos];
            if len == count {
                self.free.swap_remove(pos);
            } else {
                self.free[pos] = (start + count, len - count);
            }
            return ((start, count), gen_id);
        }
        let start = self.next_index;
        self.next_index = self
            .next_index
            .checked_add(count)
            .expect("FastGeo surrogate index space exhausted");
        ((start, count), gen_id)
    }

    fn free(&mut self, range: (u32, u32)) {
        let (start, len) = range;
        if len == 0 {
            return;
        }
        self.free.push((start, len));
        self.free.sort_unstable_by_key(|&(s, _)| s);
        let mut write = 0usize;
        for read in 0..self.free.len() {
            let (s, l) = self.free[read];
            if write > 0 {
                let (ps, pl) = self.free[write - 1];
                if ps + pl == s {
                    self.free[write - 1].1 = pl + l;
                    continue;
                }
            }
            self.free[write] = (s, l);
            write += 1;
        }
        self.free.truncate(write);
        while let Some(&(s, l)) = self.free.last() {
            if s + l == self.next_index {
                self.next_index = s;
                self.free.pop();
            } else {
                break;
            }
        }
    }
}

/// Dense reusable ID allocator for zero-entity `FastGeoStaticCluster` pages mounted directly
/// into `StaticFrame::fast_geo_pages` (`id | FAST_GEO_PAGE_BIT`).
#[derive(Default)]
pub(super) struct FastGeoPageIdAllocator {
    next_id: u32,
    free: Vec<u32>,
}

impl FastGeoPageIdAllocator {
    pub(super) fn reset(&mut self) {
        self.next_id = 0;
        self.free.clear();
    }

    fn alloc(&mut self) -> u32 {
        let raw = if let Some(id) = self.free.pop() {
            id
        } else {
            let id = self.next_id;
            self.next_id = self
                .next_id
                .checked_add(1)
                .expect("FastGeo static page ID space exhausted");
            debug_assert!(id < engine_world::static_scene::FAST_GEO_PAGE_BIT);
            id
        };
        raw | engine_world::static_scene::FAST_GEO_PAGE_BIT
    }

    fn free_all(&mut self, ids: &[u32]) {
        for &id in ids {
            self.free
                .push(id & !engine_world::static_scene::FAST_GEO_PAGE_BIT);
        }
    }
}

pub(super) struct FastGeoCacheEntry {
    ptr: usize,
    asset_revision: u64,
    foliage_offsets: (Option<u32>, Option<u32>),
    slot_range: (u32, u32),
    slot_gen: u32,
    static_page_ids: Vec<u32>,
    static_pages: Vec<(Arc<engine_world::static_scene::StaticPage>, f32)>,
    static_page_rows: usize,
    columns: Arc<RenderColumns>,
}

impl ExtractionCache {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn extract_fast_geo_pages(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        camera: &CameraSnapshot,
        current_asset_rev: u64,
        current_foliage: (Option<u32>, Option<u32>),
        foliage_skin_base: Option<u32>,
        prev_foliage_skin_base: Option<u32>,
        batches: &mut Vec<RenderBatch>,
    ) -> (Vec<Arc<engine_world::static_scene::StaticPage>>, usize) {
        let mut fast_geo_static_pages: Vec<Arc<engine_world::static_scene::StaticPage>> =
            Vec::new();
        let mut fast_geo_static_rows = 0usize;
        let world_switched = self.fast_geo_world != world.world_id();
        let missed_fg = world.messages_missed(&self.fast_geo_cursor);
        let stamps_changed = self.fast_geo_asset_revision != current_asset_rev
            || self.fast_geo_foliage_offsets != current_foliage;

        let mut dirty_mounts: Vec<engine_world::FastGeoPageKey> = Vec::new();
        if world_switched || missed_fg {
            self.fast_geo_world = world.world_id();
            let _ = world.read_messages(&mut self.fast_geo_cursor).count();
            self.fast_geo_cache.clear();
            self.fast_geo_slots.reset();
            self.fast_geo_page_ids.reset();
            dirty_mounts.extend(world.fast_geo_pages().map(|p| p.key()));
        } else {
            let mut mount_set: HashSet<engine_world::FastGeoPageKey> = HashSet::new();
            for delta in world.read_messages(&mut self.fast_geo_cursor) {
                match delta {
                    engine_world::FastGeoDelta::Unmounted { key, .. } => {
                        mount_set.remove(key);
                        if let Some(entry) = self.fast_geo_cache.remove(key) {
                            self.fast_geo_slots.free(entry.slot_range);
                            self.fast_geo_page_ids.free_all(&entry.static_page_ids);
                        }
                    }
                    engine_world::FastGeoDelta::Mounted { key, .. } => {
                        mount_set.insert(*key);
                    }
                }
            }
            if stamps_changed {
                mount_set.extend(self.fast_geo_cache.keys().copied());
            }
            dirty_mounts.extend(mount_set);
        }
        self.fast_geo_asset_revision = current_asset_rev;
        self.fast_geo_foliage_offsets = current_foliage;

        if world.fast_geo_page_count() == 0 {
            if !self.fast_geo_cache.is_empty() {
                self.fast_geo_cache.clear();
                self.fast_geo_slots.reset();
                self.fast_geo_page_ids.reset();
            }
        } else {
            let mut freshly_compiled = HashSet::new();
            for key in dirty_mounts {
                let Some(page) = world.fast_geo_page(key.coord, key.page_tag) else {
                    if let Some(entry) = self.fast_geo_cache.remove(&key) {
                        self.fast_geo_slots.free(entry.slot_range);
                        self.fast_geo_page_ids.free_all(&entry.static_page_ids);
                    }
                    continue;
                };
                let ptr = Arc::as_ptr(page) as usize;
                let stamp = (ptr, current_asset_rev, current_foliage);
                if let Some(entry) = self.fast_geo_cache.get(&key)
                    && (entry.ptr, entry.asset_revision, entry.foliage_offsets) == stamp
                {
                    continue;
                }
                freshly_compiled.insert(key);
                let col_needed: usize = page.instances.len()
                    + page
                        .clusters
                        .iter()
                        .filter(|c| c.assembly.is_valid())
                        .map(|c| c.len())
                        .sum::<usize>();
                let needed = col_needed as u32;
                let old_entry = self.fast_geo_cache.remove(&key);
                let mut recycled_ids = Vec::new();
                let (slot_range, slot_gen) = if let Some(old) = old_entry {
                    recycled_ids = old.static_page_ids;
                    if old.slot_range.1 >= needed {
                        (old.slot_range, old.slot_gen)
                    } else {
                        self.fast_geo_slots.free(old.slot_range);
                        self.fast_geo_slots.alloc(needed)
                    }
                } else {
                    self.fast_geo_slots.alloc(needed)
                };
                let mut cols = RenderColumns::default();
                if col_needed > 0 {
                    cols.entities.reserve(col_needed);
                    cols.geometry.reserve(col_needed);
                    cols.surfaces.reserve(col_needed);
                    cols.transforms.reserve(col_needed);
                    cols.history.reserve(col_needed);
                    cols.bounds.reserve(col_needed);
                    cols.skins.reserve(col_needed);
                }
                let mut page_static_pages: Vec<(Arc<engine_world::static_scene::StaticPage>, f32)> =
                    Vec::with_capacity(page.clusters.len());
                let mut page_static_ids: Vec<u32> = Vec::with_capacity(page.clusters.len());
                let mut page_static_rows = 0usize;
                let mut recycle_cursor = 0usize;
                let mut alloc_page_id = || -> u32 {
                    if recycle_cursor < recycled_ids.len() {
                        let id = recycled_ids[recycle_cursor];
                        recycle_cursor += 1;
                        id
                    } else {
                        self.fast_geo_page_ids.alloc()
                    }
                };
                let chunk_origin = world.chunk_origin(page.coord);
                let mut seq_idx = 0u32;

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
                    let wind = cluster
                        .tags
                        .intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
                    let policy = ClusterGeometryComponent::from_tags(cluster.tags);
                    let cast_shadow = cluster.tags.contains(EntityTags::CAST_SHADOW);

                    if let Source::Mesh(mesh_id) = source {
                        let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(mesh_id)) else {
                            continue;
                        };
                        let has_joints = !mesh.joints.is_empty();
                        let origin = match &cluster.transforms {
                            engine_world::FastGeoTransformStorage::CompressedFp32 {
                                cell_origin,
                                ..
                            } => *cell_origin,
                            engine_world::FastGeoTransformStorage::UncompressedFp64 { .. } => {
                                chunk_origin
                            }
                        };
                        let mut rows = Vec::with_capacity(cluster.len());
                        let mut lo = DVec3::INFINITY;
                        let mut hi = DVec3::NEG_INFINITY;
                        let mut max_scl = 0.0f32;
                        let mut far_shadow = false;
                        cluster.transforms.for_each_world(
                            |_, world_position, rotation, scale, bounds_radius| {
                                let local_pos = (world_position - origin).as_vec3();
                                let model = Mat4::from_scale_rotation_translation(
                                    scale, rotation, local_pos,
                                );
                                let wind_offset = if wind && has_joints {
                                    (foliage_wind_variant(world_position) * FOLIAGE_BONE_COUNT)
                                        as u32
                                } else {
                                    u32::MAX
                                };
                                let row = engine_world::static_scene::StaticRow::from_model(
                                    model,
                                    &mesh,
                                    bounds_radius,
                                    wind_offset,
                                );
                                let r = row.bounds[3];
                                far_shadow |= cast_shadow && r >= FAR_SHADOW_MIN_RADIUS_M;
                                let c = row.center().as_dvec3();
                                lo = lo.min(c - f64::from(r));
                                hi = hi.max(c + f64::from(r));
                                max_scl = max_scl.max(engine_world::static_scene::max_scale(model));
                                rows.push(row);
                            },
                        );
                        if rows.is_empty() {
                            continue;
                        }
                        let center_local = ((lo + hi) * 0.5).as_vec3();
                        let radius = rows
                            .iter()
                            .map(|r| r.center().distance(center_local) + r.bounds[3])
                            .fold(0.0f32, f32::max);
                        let row_count = rows.len();
                        let id = alloc_page_id();
                        page_static_ids.push(id);
                        page_static_rows += row_count;
                        page_static_pages.push((
                            Arc::new(engine_world::static_scene::StaticPage {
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
                            }),
                            cluster.max_draw_distance_m,
                        ));
                        continue;
                    }

                    let Source::Assembly(asm_id) = source else {
                        unreachable!()
                    };
                    let Some(a) = assets.get(
                        AssetHandle::<engine_assets::NaniteAssemblyAsset>::new(asm_id),
                    ) else {
                        continue;
                    };
                    let has_joints = a.placements.iter().any(|p| p.bone_index != u32::MAX);
                    let local_center = [0.0, a.bounds_radius * 0.5, 0.0];
                    let local_radius = a.bounds_radius.max(1.0);
                    let surface = RenderSurface {
                        material: MaterialKey::new(cluster.material),
                        tint: cluster.tint,
                    };
                    let geom = RenderGeometry {
                        mesh: AssetHandle::new(AssetId::INVALID),
                        assembly: asm_id,
                        policy,
                        cast_shadow,
                        coverage: 0,
                        wind,
                    };
                    let local_center_v = Vec3::from_array(local_center);
                    cluster.transforms.for_each_world(
                        |_, world_position, rotation, scale, bounds_radius| {
                            let rotation_scale =
                                RenderTransform::scale_rotation_mat3(scale, rotation);
                            let (skin_offset, prev_skin_offset, skin_count) = if let Some(base) =
                                foliage_skin_base
                                && has_joints
                                && wind
                            {
                                let variant = foliage_wind_variant(world_position);
                                let rel_off = (variant * FOLIAGE_BONE_COUNT) as u32;
                                let curr_off = base + rel_off;
                                let prev_off = prev_foliage_skin_base
                                    .map(|pb| pb + rel_off)
                                    .unwrap_or(curr_off);
                                (curr_off, prev_off, FOLIAGE_BONE_COUNT as u32)
                            } else {
                                (u32::MAX, u32::MAX, 0)
                            };
                            let max_scl = scale
                                .x
                                .abs()
                                .max(scale.y.abs())
                                .max(scale.z.abs())
                                .max(0.01);
                            let bounds_offset_w = rotation_scale.mul_vec3(local_center_v);
                            let bounds_center_world = world_position + bounds_offset_w.as_dvec3();
                            let world_radius = (local_radius * max_scl).max(bounds_radius);
                            let surrogate_entity = EntityId::new(slot_range.0 + seq_idx, slot_gen);
                            seq_idx += 1;
                            let xf = RenderTransform {
                                position: world_position,
                                rotation_scale,
                            };
                            cols.entities.push(surrogate_entity);
                            cols.geometry.push(geom);
                            cols.surfaces.push(surface);
                            cols.transforms.push(xf);
                            cols.history.push(RenderMotion {
                                previous: xf,
                                valid: true,
                                dynamic: false,
                            });
                            cols.bounds.push(RenderBounds {
                                center: bounds_center_world,
                                radius: world_radius,
                            });
                            cols.skins.push(RenderSkin {
                                offset: skin_offset,
                                previous: prev_skin_offset,
                                count: skin_count,
                            });
                        },
                    );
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
                    let (mesh, asm_id, local_center, local_radius, has_joints) = match source {
                        Source::Mesh(id) => {
                            let Some(m) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                                continue;
                            };
                            (
                                id,
                                AssetId::INVALID,
                                m.bounds_center,
                                m.bounds_radius,
                                !m.joints.is_empty(),
                            )
                        }
                        Source::Assembly(id) => {
                            let Some(a) = assets
                                .get(AssetHandle::<engine_assets::NaniteAssemblyAsset>::new(id))
                            else {
                                continue;
                            };
                            let has_j = a.placements.iter().any(|p| p.bone_index != u32::MAX);
                            (
                                AssetId::INVALID,
                                id,
                                [0.0, a.bounds_radius * 0.5, 0.0],
                                a.bounds_radius.max(1.0),
                                has_j,
                            )
                        }
                    };
                    let rotation_scale =
                        RenderTransform::scale_rotation_mat3(inst.scale, inst.rotation);
                    let wind = inst
                        .tags
                        .intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
                    let (skin_offset, prev_skin_offset, skin_count) = if let Some(base) =
                        foliage_skin_base
                        && has_joints
                        && wind
                    {
                        let variant = foliage_wind_variant(inst.world_position);
                        let rel_off = (variant * FOLIAGE_BONE_COUNT) as u32;
                        let curr_off = base + rel_off;
                        let prev_off = prev_foliage_skin_base
                            .map(|pb| pb + rel_off)
                            .unwrap_or(curr_off);
                        (curr_off, prev_off, FOLIAGE_BONE_COUNT as u32)
                    } else {
                        (u32::MAX, u32::MAX, 0)
                    };
                    let max_scl = inst
                        .scale
                        .x
                        .abs()
                        .max(inst.scale.y.abs())
                        .max(inst.scale.z.abs())
                        .max(0.01);
                    let bounds_offset_w = rotation_scale.mul_vec3(Vec3::from_array(local_center));
                    let bounds_center_world = inst.world_position + bounds_offset_w.as_dvec3();
                    let world_radius = (local_radius * max_scl).max(inst.bounds_radius);
                    let surrogate_entity = EntityId::new(slot_range.0 + seq_idx, slot_gen);
                    seq_idx += 1;
                    let xf = RenderTransform {
                        position: inst.world_position,
                        rotation_scale,
                    };
                    cols.entities.push(surrogate_entity);
                    cols.geometry.push(RenderGeometry {
                        mesh: AssetHandle::new(mesh),
                        assembly: asm_id,
                        policy: ClusterGeometryComponent::from_tags(inst.tags),
                        cast_shadow: inst.tags.contains(EntityTags::CAST_SHADOW),
                        coverage: 0,
                        wind,
                    });
                    cols.surfaces.push(RenderSurface {
                        material: MaterialKey::new(inst.material),
                        tint: inst.tint,
                    });
                    cols.transforms.push(xf);
                    cols.history.push(RenderMotion {
                        previous: xf,
                        valid: true,
                        dynamic: false,
                    });
                    cols.bounds.push(RenderBounds {
                        center: bounds_center_world,
                        radius: world_radius,
                    });
                    cols.skins.push(RenderSkin {
                        offset: skin_offset,
                        previous: prev_skin_offset,
                        count: skin_count,
                    });
                }
                let arc = Arc::new(cols);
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
                        columns: arc,
                    },
                );
            }
            for (key, entry) in &self.fast_geo_cache {
                if !freshly_compiled.contains(key) {
                    self.reused_items += entry.columns.len() + entry.static_page_rows;
                }
                if !entry.static_pages.is_empty() {
                    for (sp, max_dist) in &entry.static_pages {
                        if *max_dist > 0.0 {
                            let edge_dist =
                                (sp.center - camera.world_pos).length() - f64::from(sp.radius);
                            if edge_dist > f64::from(*max_dist) {
                                continue;
                            }
                        }
                        fast_geo_static_rows += sp.rows.len();
                        fast_geo_static_pages.push(sp.clone());
                    }
                }
                if !entry.columns.is_empty() {
                    batches.push(RenderBatch::Shared(entry.columns.clone()));
                }
            }
        }
        (fast_geo_static_pages, fast_geo_static_rows)
    }
}
