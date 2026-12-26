//! Game thread projection of spatial blocks and ECS components.
use super::*;
pub(super) fn reuse_vec<T>(mut buffer: Vec<T>, needed: usize) -> Vec<T> {
    buffer.clear();
    // Release an outlier after a large population or residency drop.
    if buffer.capacity() > needed.saturating_mul(4)
        && buffer.capacity() * std::mem::size_of::<T>() > 4 * 1024 * 1024
    {
        return Vec::with_capacity(needed);
    }
    buffer.reserve(needed);
    buffer
}

use engine_assets::MaterialKey;
use engine_core::BlockId;
use engine_world::{
    AssemblyComponent, ClusterGeometryComponent, DrawDistance, MaterialComponent,
    MaterialInstanceComponent, MeshComponent, ShadowComponent, SkeletonComponent, SkinComponent,
    TextureOverrideComponent, TintComponent, VisibilityComponent,
};
mod bindings;
mod geometry;
mod lights;
use bindings::Binding;
use geometry::{BoundsPool, Source};

use std::{collections::HashSet, sync::Arc};

#[derive(Default, Debug, Copy, Clone)]
pub struct RenderPageStats {
    pub created: usize,
    pub updated: usize,
    pub retired: usize,
    pub shared: usize,
}

/// Persistent projection owned by the game thread. Published snapshots own
/// their own strong references and never need to replay an earlier delta.
#[derive(Default)]
pub struct RenderWorld {
    source: u64,
    tick: u64,
    blocks: HashMap<BlockId, StaticBlock>,
    bindings: Vec<Binding>,
    bounds: BoundsPool,
    dependents: HashMap<Source, HashSet<BlockId>>,
    dirty: HashSet<BlockId>,
    discontinuities: HashSet<EntityId>,
    mesh_cursor: engine_assets::AssetCursor,
    assembly_cursor: engine_assets::AssetCursor,
    foliage_offsets: (Option<u32>, Option<u32>),
    stats: RenderPageStats,
}
impl RenderWorld {
    pub fn stats(&self) -> RenderPageStats {
        self.stats
    }
    pub fn page_count(&self) -> usize {
        self.blocks.len()
    }

    fn finish(&mut self) {
        let before = self.blocks.len();
        self.blocks.retain(|bid, block| {
            if std::mem::take(&mut block.used) {
                return true;
            }
            Self::remove_links(&mut self.dependents, *bid, &block.assets);
            false
        });
        self.stats.retired += before - self.blocks.len();
    }
}

/// Compact, collision-free surrogate `EntityId` allocator for mounted `FastGeoPage` batches.
/// Uses `FAST_GEO_GEN_BIT` so indices start at `0` in a dedicated `FrameColumn` namespace,
/// avoiding both random-hash collisions and huge sparse directory allocations while keeping
/// GPU instance slots 100% stable across frames.
#[derive(Default)]
struct FastGeoSlotAllocator {
    next_index: u32,
    next_gen: u32,
    free: Vec<(u32, u32)>,
}

impl FastGeoSlotAllocator {
    fn reset(&mut self) {
        self.next_index = 0;
        self.free.clear();
        self.next_gen = self.next_gen.wrapping_add(1);
    }

    fn alloc(&mut self, count: u32) -> ((u32, u32), u32) {
        self.next_gen = self.next_gen.wrapping_add(1);
        if (self.next_gen & !super::frame_column::FAST_GEO_GEN_BIT) == 0 {
            self.next_gen = 1;
        }
        let gen_id = self.next_gen | super::frame_column::FAST_GEO_GEN_BIT;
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
struct FastGeoPageIdAllocator {
    next_id: u32,
    free: Vec<u32>,
}

impl FastGeoPageIdAllocator {
    fn reset(&mut self) {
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
            self.free.push(id & !engine_world::static_scene::FAST_GEO_PAGE_BIT);
        }
    }
}

struct FastGeoCacheEntry {
    ptr: usize,
    asset_revision: u64,
    foliage_offsets: (Option<u32>, Option<u32>),
    slot_range: (u32, u32),
    slot_gen: u32,
    static_page_ids: Vec<u32>,
    static_pages: Vec<Arc<engine_world::static_scene::StaticPage>>,
    static_page_rows: usize,
    columns: Arc<RenderColumns>,
}

#[derive(Default)]
pub struct ExtractionCache {
    spare: SnapshotBuffers,
    handoffs: engine_world::static_scene::handoff::Handoffs,
    last_frame: Option<u64>,
    current_models: FrameColumn<(DVec3, Mat4)>,
    previous_models: FrameColumn<(DVec3, Mat4)>,
    affected: HashSet<BlockId>,
    retained_lights: HashMap<EntityId, (u32, f32)>,
    fast_geo_world: u64,
    fast_geo_cursor: engine_world::MessageCursor<engine_world::FastGeoDelta>,
    fast_geo_asset_revision: u64,
    fast_geo_foliage_offsets: (Option<u32>, Option<u32>),
    fast_geo_cache: HashMap<engine_world::FastGeoPageKey, FastGeoCacheEntry>,
    fast_geo_slots: FastGeoSlotAllocator,
    fast_geo_page_ids: FastGeoPageIdAllocator,
    pub render_world: RenderWorld,
    pub reused_items: usize,
    /// Interpolated visual poses never feed back into simulation or movement.
    pub display: FrameColumn<(DVec3, glam::Quat)>,
}

/// Conservative sphere test in the unjittered camera frame. A light or page
/// whose center is behind the camera can still intersect visible surfaces.
struct ViewFrustum {
    view: Mat4,
    tangent: glam::Vec2,
    plane_norm: glam::Vec2,
}
impl ViewFrustum {
    fn new(cam: &CameraSnapshot) -> Self {
        let tangent = glam::Vec2::new(cam.aspect.max(0.1), 1.) * (cam.fov_y_rad * 0.5).tan();
        Self {
            view: cam.view_matrix(),
            tangent,
            plane_norm: (tangent * tangent + glam::Vec2::ONE).map(f32::sqrt),
        }
    }
    fn intersects(&self, relative: Vec3, radius: f32, far: f32) -> bool {
        let p = self.view.transform_point3(relative);
        -p.z <= far + radius
            && p.z <= radius
            && (p.truncate().abs() + self.tangent * p.z)
                .cmple(radius * self.plane_norm)
                .all()
    }
}

impl ExtractionCache {
    pub fn invalidate_motion(&mut self, id: EntityId) {
        self.previous_models.remove(&id);
    }
    /// Only retired snapshots can return populated storage. The producer must
    /// validate the source frame and its own layout before retaining any rows.
    pub fn resume_frame(&mut self, mut buffers: SnapshotBuffers) -> (Option<u64>, Vec<Mat4>) {
        let skin = std::mem::take(&mut buffers.skin);
        let frame = buffers.skin_frame.take();
        self.spare = buffers;
        (frame, skin)
    }
}

struct StaticBlock {
    slot: u32,
    version: u64,
    used: bool,
    items: Arc<RenderColumns>,
    assets: Vec<Source>,
}

/// Only the frame-specific inputs. The cache owns projection and previous transforms.
pub struct SnapshotInput<'a> {
    pub time: engine_core::time::FrameTime,
    pub camera: CameraSnapshot,
    pub prev_view_proj: Mat4,
    pub entity_skin_slices: &'a SkinSlices,
    pub entity_prev_skin_slices: &'a SkinSlices,
    pub foliage_skin_base: Option<u32>,
    pub prev_foliage_skin_base: Option<u32>,
    pub skin_matrices: Vec<Mat4>,
    pub selected_entity: Option<EntityId>,
    pub extensions: engine_render_api::SnapshotExtensions,
}

impl ExtractionCache {
    pub fn extract(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        input: SnapshotInput<'_>,
    ) -> RenderSnapshot {
        let SnapshotInput {
            time,
            camera,
            prev_view_proj,
            entity_skin_slices,
            entity_prev_skin_slices,
            foliage_skin_base,
            prev_foliage_skin_base,
            skin_matrices,
            selected_entity,
            extensions,
        } = input;
        let frame_index = time.frame_id;
        let render = &mut self.render_world;
        if time.resets_history()
            || (render.source != 0 && render.source != world.world_id())
            || self
                .last_frame
                .is_some_and(|prev| frame_index != prev.wrapping_add(1))
        {
            self.previous_models.clear();
            self.handoffs = Default::default();
            self.retained_lights.clear();
            if render.source != 0 && render.source != world.world_id() {
                self.fast_geo_cache.clear();
                self.fast_geo_slots.reset();
                self.fast_geo_page_ids.reset();
            }
        }
        render.prepare(world, assets, (foliage_skin_base, prev_foliage_skin_base));
        self.reused_items = 0;
        self.affected.clear();
        let mut touch = |id| {
            if let Some(loc) = world.location(id)
                && loc.is_authored()
            {
                self.affected.insert(loc.block_id);
            }
        };
        for &id in self.display.keys().chain(entity_skin_slices.keys()) {
            touch(id);
        }
        let mut batches = reuse_vec(std::mem::take(&mut self.spare.batches), 0);
        self.last_frame = Some(frame_index);
        self.current_models.clear();
        let mut items = std::mem::take(&mut self.spare.items)
            .reuse(entity_skin_slices.keys().len() + self.display.len());
        world.for_each_block(|bid, chunk_origin, residency, authored| {
            // UE 3-state World Partition: staged `Loaded` cells remain hidden from rendering
            // until promoted to `Activated` (O(1) visibility toggle).
            if authored && residency != engine_world::ChunkResidency::Activated {
                return;
            }
            use engine_world::block_soa;
            let header = world.arena().header(bid);
            let start = items.len();
            let affected = authored && self.affected.contains(&bid);
            if authored
                && !affected
                && !render.dirty.contains(&bid)
                && let Some(block) = render.blocks.get_mut(&bid)
                && (block.slot, block.version) == (header.chunk_slot, header.version)
            {
                block.used = true;
                render.stats.shared += 1;
                self.reused_items += block.items.len();
                if !block.items.is_empty() {
                    batches.push(RenderBatch::Shared(block.items.clone()));
                }
                return;
            }
            let bytes = world.arena().block_bytes(bid);
            let mut cacheable = authored && !affected;
            let mut dependencies = Vec::new();
            for i in 0..block_soa::block_count(bytes) {
                let row = block_soa::read_row(bytes, i);
                let binding = render.binding(row.id);
                cacheable &= !row
                    .tags
                    .intersects(EntityTags::MOVABLE | EntityTags::HAS_SKELETON);
                let Some(binding) = binding.filter(|b| b.visible) else {
                    continue;
                };
                let Some(slot) = binding.bounds else { continue };
                let (geometry, local, continuous) = render.bounds.get(slot);
                if cacheable && !dependencies.contains(&geometry) {
                    dependencies.push(geometry);
                }
                let Some(local) = local else { continue };
                let (mesh, asm_id) = match geometry {
                    Source::Mesh(id) => (id, AssetId::INVALID),
                    Source::Assembly(id) => (AssetId::INVALID, id),
                };
                let wind = row
                    .tags
                    .intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
                let display = self.display.get(&row.id);
                let (world_pos, rotation) = display.copied().unwrap_or_else(|| {
                    let pos = if header.chunk_slot == engine_world::world::PERSISTENT_CHUNK_SLOT {
                        world.world_position(row.id).unwrap()
                    } else {
                        chunk_origin + row.transform.pos().as_dvec3()
                    };
                    (pos, row.transform.rot())
                });
                // Opt-in ranges are evaluated against the current camera,
                // including otherwise shared, authored pages. Reject before
                // building the motion row, so a return starts fresh history.
                let mut coverage = 0;
                if let Some(range) = binding.distance {
                    cacheable = false;
                    let phase = range.phase(world_pos.distance_squared(camera.world_pos));
                    if phase <= 1e-6 {
                        continue;
                    }
                    if let Some(code) = engine_world::static_scene::handoff::threshold(phase) {
                        coverage = code | 128;
                    }
                }
                let rotation_scale = Mat4::from_scale_rotation_translation(
                    row.transform.scl(),
                    rotation,
                    Vec3::ZERO,
                );
                const DYNAMIC_MASK: EntityTags = EntityTags(
                    EntityTags::MOVABLE.0 | EntityTags::DYNAMIC_BODY.0 | EntityTags::KINEMATIC.0,
                );
                let source = binding.pose_source.unwrap_or(row.id);
                let skin = (source == row.id || world.is_alive(source))
                    .then(|| entity_skin_slices.get(&source))
                    .flatten();
                cacheable &= binding.pose_source.is_none();
                let is_dynamic_transform = display.is_some()
                    || row.tags.intersects(DYNAMIC_MASK)
                    || skin.is_some()
                    || binding.socket.is_some();
                let mut motion_valid = continuous && !render.discontinuities.contains(&row.id);
                let current = (world_pos, rotation_scale);
                let (previous_world_pos, previous_rotation_scale) = if is_dynamic_transform {
                    self.current_models.insert(row.id, current);
                    self.previous_models
                        .get(&row.id)
                        .copied()
                        .unwrap_or_else(|| {
                            motion_valid = false;
                            current
                        })
                } else {
                    current
                };

                // Assign either Character UAF dual-frame skin slice OR 12-Bone Foliage Nanite Skin slice (zero WPO!)
                let (skin_offset, prev_skin_offset, skin_count) = if let Some(&(off, cnt)) = skin {
                    let prev_off = entity_prev_skin_slices
                        .get(&source)
                        .filter(|&&(_, pc)| pc == cnt)
                        .map(|&(po, _)| po)
                        .unwrap_or_else(|| {
                            motion_valid = false;
                            off
                        });
                    (off, prev_off, cnt)
                } else if let Some(base) = foliage_skin_base
                    && local.has_joints
                    && wind
                {
                    let variant = foliage_wind_variant(world_pos);
                    let rel_off = (variant * FOLIAGE_BONE_COUNT) as u32;
                    let curr_off = base + rel_off;
                    let prev_off = prev_foliage_skin_base
                        .map(|pb| pb + rel_off)
                        .unwrap_or_else(|| {
                            motion_valid = false;
                            curr_off
                        });
                    (curr_off, prev_off, FOLIAGE_BONE_COUNT as u32)
                } else {
                    (u32::MAX, u32::MAX, 0)
                };

                // Exact world & camera-relative bounding sphere for GPU-driven culling + persistent GPUScene diffing!
                let scl = row.transform.scl();
                let max_scl = scl.x.abs().max(scl.y.abs()).max(scl.z.abs()).max(0.01);
                let bounds_offset_w =
                    rotation_scale.transform_point3(Vec3::from_array(local.center));
                let bounds_center_world = world_pos + bounds_offset_w.as_dvec3();
                let world_radius = (local.radius * max_scl).max(row.bounds[3]);

                cacheable &= !is_dynamic_transform && motion_valid;
                items.entities.push(row.id);
                items.geometry.push(RenderGeometry {
                    mesh: AssetHandle::new(mesh),
                    assembly: asm_id,
                    policy: binding.geometry,
                    cast_shadow: binding.cast,
                    coverage,
                    wind,
                });
                items.surfaces.push(RenderSurface {
                    material: binding.material,
                    tint: binding.tint,
                });
                items.transforms.push(RenderTransform {
                    position: world_pos,
                    rotation_scale,
                });
                items.history.push(RenderMotion {
                    previous: RenderTransform {
                        position: previous_world_pos,
                        rotation_scale: previous_rotation_scale,
                    },
                    valid: motion_valid,
                    dynamic: is_dynamic_transform,
                });
                items.bounds.push(RenderBounds {
                    center: bounds_center_world,
                    radius: world_radius,
                });
                items.skins.push(RenderSkin {
                    offset: skin_offset,
                    previous: prev_skin_offset,
                    count: skin_count,
                });
            }
            if cacheable {
                let page = Arc::new(items.freeze_tail(start));
                if !page.is_empty() {
                    batches.push(RenderBatch::Shared(page.clone()));
                }
                if let Some(old) = render.blocks.get(&bid) {
                    RenderWorld::remove_links(&mut render.dependents, bid, &old.assets);
                }
                for &id in &dependencies {
                    render.dependents.entry(id).or_default().insert(bid);
                }
                let old = render.blocks.insert(
                    bid,
                    StaticBlock {
                        slot: header.chunk_slot,
                        version: header.version,
                        used: true,
                        items: page,
                        assets: dependencies,
                    },
                );
                if old.is_some() {
                    render.stats.updated += 1;
                } else {
                    render.stats.created += 1;
                }
            } else if items.len() > start {
                batches.push(RenderBatch::Transient(start..items.len()));
            }
        });
        render.finish();

        // Zero-entity FastGeoPage extraction fast path driven incrementally by `MessageCursor<FastGeoDelta>`:
        // - Non-assembly `FastGeoStaticCluster`s compile ONCE per mount into immutable `Arc<StaticPage>`s
        //   feeding `StaticFrame::fast_geo_pages` (O(1) GPU persistent `Blocks` slots + parallel `RayScene` emit!).
        // - Steady frames with no `FastGeoDelta` messages and unchanged asset/foliage stamps emit cached
        //   entries directly with zero `world.fast_geo_pages()` scan or `HashSet` allocations.
        let mut fast_geo_static_pages: Vec<Arc<engine_world::static_scene::StaticPage>> = Vec::new();
        let mut fast_geo_static_rows = 0usize;
        let current_asset_rev = render
            .mesh_cursor
            .revision()
            .wrapping_add(render.assembly_cursor.revision());
        let current_foliage = render.foliage_offsets;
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
                let mut page_static_pages: Vec<Arc<engine_world::static_scene::StaticPage>> =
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
                                far_shadow |= cast_shadow && r >= crate::FAR_SHADOW_MIN_RADIUS_M;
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
                        page_static_pages.push(Arc::new(engine_world::static_scene::StaticPage {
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
                            layer_type: engine_world::static_scene::HlodLayerType::Instancing,
                        }));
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
                                Mat4::from_scale_rotation_translation(scale, rotation, Vec3::ZERO);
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
                            let bounds_offset_w = rotation_scale.transform_point3(local_center_v);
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
                    let rotation_scale = Mat4::from_scale_rotation_translation(
                        inst.scale,
                        inst.rotation,
                        Vec3::ZERO,
                    );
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
                    let bounds_offset_w =
                        rotation_scale.transform_point3(Vec3::from_array(local_center));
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
                    fast_geo_static_pages.extend(entry.static_pages.iter().cloned());
                    fast_geo_static_rows += entry.static_page_rows;
                }
                if !entry.columns.is_empty() {
                    batches.push(RenderBatch::Shared(entry.columns.clone()));
                }
            }
        }

        std::mem::swap(&mut self.previous_models, &mut self.current_models);
        let instance_count = batches
            .iter()
            .map(|b| match b {
                RenderBatch::Shared(p) => p.len(),
                RenderBatch::Transient(r) => r.len(),
            })
            .sum();

        let frustum = ViewFrustum::new(&camera);
        let mut secondary_lights = std::mem::take(&mut self.spare.secondary_lights);
        secondary_lights.clear();
        let mut light_history = std::mem::take(&mut self.spare.light_history);
        let (lights, light_entities, primary_shadow_light_idx, light_load) = self.project_lights(
            world,
            &camera,
            &frustum,
            &mut secondary_lights,
            &mut light_history,
        );
        let mut static_frame = engine_world::static_scene::StaticFrame::snapshot(
            world,
            foliage_skin_base,
            prev_foliage_skin_base,
        );
        if !fast_geo_static_pages.is_empty() {
            static_frame.fast_geo_pages = fast_geo_static_pages;
            static_frame.row_count += fast_geo_static_rows;
            if static_frame.wind.is_none() {
                static_frame.wind =
                    foliage_skin_base.map(|b| (b, prev_foliage_skin_base.unwrap_or(b)));
            }
        }
        if let Some(scene) = world.resource::<engine_world::static_scene::StaticScene>() {
            self.handoffs
                .advance(scene.pages(), &mut static_frame, time, |page| {
                    // Only budget visibility fades for potentially visible pages.
                    // A small pad covers raster jitter and wind displacement.
                    frustum.intersects(
                        (page.center - camera.world_pos).as_vec3(),
                        page.radius + 2.,
                        f32::INFINITY,
                    )
                });
        } else {
            self.handoffs = Default::default();
        }
        let vfx = extensions
            .get::<engine_vfx::VfxFramePacket>()
            .cloned()
            .or_else(|| world.resource::<engine_vfx::VfxFramePacket>().cloned())
            .unwrap_or_default();
        let rvt = extensions
            .get::<crate::virtual_texture::RvtFramePacket>()
            .cloned()
            .or_else(|| {
                world
                    .resource::<crate::virtual_texture::RvtFramePacket>()
                    .cloned()
            })
            .unwrap_or_default();
        RenderSnapshot {
            time,
            camera,
            prev_view_proj,
            scene: RenderScene {
                static_frame,
                transient: items,
                instance_count,
                batches,
                lights,
                light_entities,
                light_history,
                secondary_lights,
                light_load,
                primary_shadow_light_idx,
                skin_matrices,
                vfx,
                rvt,
            },
            selected_entity,
            extensions,
        }
    }
}
