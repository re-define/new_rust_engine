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
    asset_revision: u64,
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

struct FastGeoCacheEntry {
    ptr: usize,
    asset_revision: u64,
    foliage_offsets: (Option<u32>, Option<u32>),
    slot_range: (u32, u32),
    slot_gen: u32,
    columns: Arc<RenderColumns>,
}

#[derive(Default)]
pub struct ExtractionCache {
    spare: SnapshotBuffers,
    handoffs: crate::static_scene::handoff::Handoffs,
    last_frame: Option<u64>,
    current_models: FrameColumn<(DVec3, Mat4)>,
    previous_models: FrameColumn<(DVec3, Mat4)>,
    affected: HashSet<BlockId>,
    retained_lights: HashMap<EntityId, (u32, f32)>,
    fast_geo_cache: HashMap<engine_world::FastGeoPageKey, FastGeoCacheEntry>,
    fast_geo_slots: FastGeoSlotAllocator,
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
                    if let Some(code) = crate::static_scene::handoff::threshold(phase) {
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

        // Zero-entity FastGeoPage extraction fast path: each immutable page compiles once into
        // a shared RenderColumns batch and is reused in O(1) across frames with zero ECS overhead.
        if world.fast_geo_page_count() == 0 {
            if !self.fast_geo_cache.is_empty() {
                self.fast_geo_cache.clear();
                self.fast_geo_slots.reset();
            }
        } else {
            let active_fg_keys: HashSet<engine_world::FastGeoPageKey> =
                world.fast_geo_pages().map(|p| p.key()).collect();
            self.fast_geo_cache.retain(|k, entry| {
                if active_fg_keys.contains(k) {
                    true
                } else {
                    self.fast_geo_slots.free(entry.slot_range);
                    false
                }
            });
            for page in world.fast_geo_pages() {
                let key = page.key();
                let ptr = Arc::as_ptr(page) as usize;
                let stamp = (ptr, render.asset_revision, render.foliage_offsets);
                if let Some(entry) = self.fast_geo_cache.get(&key)
                    && (entry.ptr, entry.asset_revision, entry.foliage_offsets) == stamp
                {
                    self.reused_items += entry.columns.len();
                    if !entry.columns.is_empty() {
                        batches.push(RenderBatch::Shared(entry.columns.clone()));
                    }
                    continue;
                }
                let total_instances = page.total_instance_count();
                let needed = total_instances as u32;
                let (slot_range, slot_gen) = if let Some(old) = self.fast_geo_cache.remove(&key) {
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
                cols.entities.reserve(total_instances);
                cols.geometry.reserve(total_instances);
                cols.surfaces.reserve(total_instances);
                cols.transforms.reserve(total_instances);
                cols.history.reserve(total_instances);
                cols.bounds.reserve(total_instances);
                cols.skins.reserve(total_instances);

                let mut seq_idx = 0u32;

                // Fast path 1: type-homogeneous FastGeoStaticCluster batches (resolves mesh/assembly
                // ONCE per cluster instead of per instance, decoding FP32 or FP64 transforms tightly).
                for cluster in &page.clusters {
                    if !cluster.tags.contains(EntityTags::VISIBLE) || cluster.is_empty() {
                        continue;
                    }
                    let Some(source) = Source::new(cluster.mesh, cluster.assembly) else {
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
                    let wind = cluster
                        .tags
                        .intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE);
                    let policy = ClusterGeometryComponent::from_tags(cluster.tags);
                    let cast_shadow = cluster.tags.contains(EntityTags::CAST_SHADOW);
                    let surface = RenderSurface {
                        material: MaterialKey::new(cluster.material),
                        tint: cluster.tint,
                    };
                    let geom = RenderGeometry {
                        mesh: AssetHandle::new(mesh),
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
                if !arc.is_empty() {
                    batches.push(RenderBatch::Shared(arc.clone()));
                }
                self.fast_geo_cache.insert(
                    key,
                    FastGeoCacheEntry {
                        ptr: stamp.0,
                        asset_revision: stamp.1,
                        foliage_offsets: stamp.2,
                        slot_range,
                        slot_gen,
                        columns: arc,
                    },
                );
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
        let mut static_frame = crate::static_scene::StaticFrame::snapshot(
            world,
            foliage_skin_base,
            prev_foliage_skin_base,
        );
        if let Some(scene) = world.resource::<crate::static_scene::StaticScene>() {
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
            },
            selected_entity,
        }
    }
}
