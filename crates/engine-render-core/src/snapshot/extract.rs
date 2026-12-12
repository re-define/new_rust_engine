//! Game thread projection of spatial blocks and ECS components.
use super::*;
fn reuse_vec<T>(mut buffer: Vec<T>, needed: usize) -> Vec<T> {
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

use engine_core::BlockId;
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
    overrides: HashMap<EntityId, RenderComponent>,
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

    fn invalidate(&mut self, world: &World, id: EntityId, discontinuous: bool) {
        if let Some(loc) = world.location(id) {
            self.dirty.insert(loc.block_id);
            if discontinuous {
                self.discontinuities.insert(id);
            }
        }
    }
    fn prepare(&mut self, world: &World, revision: u64, offsets: (Option<u32>, Option<u32>)) {
        self.stats = Default::default();
        self.dirty.clear();
        self.discontinuities.clear();
        let switched = self.source != world.world_id();
        if switched || self.asset_revision != revision || self.foliage_offsets != offsets {
            self.stats.retired = self.blocks.len();
            self.blocks.clear();
            self.asset_revision = revision;
            self.foliage_offsets = offsets;
        }
        if switched {
            self.source = world.world_id();
            self.tick = 0;
            self.overrides.clear();
        }
        if let Some(removed) = world.removed_since::<RenderComponent>(self.tick) {
            for id in removed {
                self.overrides.remove(&id);
                self.invalidate(world, id, true);
            }
        } else {
            // A slow consumer missed part of the removal log.
            for (id, _) in std::mem::take(&mut self.overrides) {
                self.invalidate(world, id, true);
            }
            self.tick = 0;
        }
        for (id, &next) in world.query_changed::<RenderComponent>(self.tick) {
            let prev = self.overrides.insert(id, next);
            if prev != Some(next) {
                let discontinuous = prev.is_none_or(|v| {
                    (v.visible, v.mesh, v.material) != (next.visible, next.mesh, next.material)
                });
                self.invalidate(world, id, discontinuous);
            }
        }
        self.tick = world.change_tick();
    }

    fn finish(&mut self) {
        let before = self.blocks.len();
        self.blocks
            .retain(|_, block| std::mem::take(&mut block.used));
        self.stats.retired += before - self.blocks.len();
    }
}

#[derive(Default)]
pub struct ExtractionCache {
    spare: SnapshotBuffers,
    last_frame: Option<u64>,
    current_models: HashMap<EntityId, (DVec3, Mat4)>,
    affected: HashSet<BlockId>,
    pub render_world: RenderWorld,
    pub reused_items: usize,
    /// Interpolated visual poses never feed back into simulation or movement.
    pub display: HashMap<EntityId, (DVec3, glam::Quat)>,
}

impl ExtractionCache {
    pub fn begin_frame(&mut self, buffers: SnapshotBuffers, skin_capacity: usize) -> Vec<Mat4> {
        self.spare = buffers;
        reuse_vec(std::mem::take(&mut self.spare.skin), skin_capacity)
    }
}

struct StaticBlock {
    slot: u32,
    version: u64,
    residency: ChunkResidency,
    used: bool,
    items: Arc<[ExtractedRenderItem]>,
}

/// Extract an immutable `RenderSnapshot` from the chunked `World` at the end of a Game Thread tick.
/// Keeps instance positions in world space and packs camera-relative lights
/// into 64B `GpuLight`s.
#[allow(clippy::too_many_arguments)]
pub fn extract_snapshot(
    frame_index: u64,
    delta_time_s: f32,
    world: &World,
    assets: &AssetRegistry,
    camera: CameraSnapshot,
    prev_view_proj: Mat4,
    prev_world_models: &mut HashMap<EntityId, (DVec3, Mat4)>,
    entity_skin_slices: &HashMap<EntityId, (u32, u32)>,
    entity_prev_skin_slices: &HashMap<EntityId, (u32, u32)>,
    foliage_skin_base: Option<u32>,
    prev_foliage_skin_base: Option<u32>,
    skin_matrices: Vec<Mat4>,
    selected_entity: Option<EntityId>,
) -> RenderSnapshot {
    extract_snapshot_cached(
        frame_index,
        delta_time_s,
        world,
        assets,
        camera,
        prev_view_proj,
        prev_world_models,
        entity_skin_slices,
        entity_prev_skin_slices,
        foliage_skin_base,
        prev_foliage_skin_base,
        skin_matrices,
        selected_entity,
        &mut ExtractionCache::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn extract_snapshot_cached(
    frame_index: u64,
    delta_time_s: f32,
    world: &World,
    assets: &AssetRegistry,
    camera: CameraSnapshot,
    prev_view_proj: Mat4,
    prev_world_models: &mut HashMap<EntityId, (DVec3, Mat4)>,
    entity_skin_slices: &HashMap<EntityId, (u32, u32)>,
    entity_prev_skin_slices: &HashMap<EntityId, (u32, u32)>,
    foliage_skin_base: Option<u32>,
    prev_foliage_skin_base: Option<u32>,
    skin_matrices: Vec<Mat4>,
    selected_entity: Option<EntityId>,
    cache: &mut ExtractionCache,
) -> RenderSnapshot {
    let render = &mut cache.render_world;
    if (render.source != 0 && render.source != world.world_id())
        || cache
            .last_frame
            .is_some_and(|prev| frame_index != prev.wrapping_add(1))
    {
        prev_world_models.clear();
    }
    render.prepare(
        world,
        assets.revision(),
        (foliage_skin_base, prev_foliage_skin_base),
    );
    cache.reused_items = 0;
    cache.affected.clear();
    let mut touch = |id| {
        if let Some(loc) = world.location(id) {
            cache.affected.insert(loc.block_id);
        }
    };
    for (id, _) in world.query::<engine_world::LightComponent>() {
        touch(id);
    }
    for &id in cache.display.keys().chain(entity_skin_slices.keys()) {
        touch(id);
    }
    let mut batches = reuse_vec(std::mem::take(&mut cache.spare.batches), 0);
    cache.last_frame = Some(frame_index);
    cache.current_models.clear();
    let mut items = reuse_vec(
        std::mem::take(&mut cache.spare.items),
        entity_skin_slices.len() + cache.display.len(),
    );
    let mut dir_lights: Vec<(EntityId, GpuLight, bool)> = Vec::new();
    let mut local_lights = Vec::new();
    let mut mesh_meta_cache: HashMap<AssetId, Option<([f32; 3], f32, bool)>> =
        HashMap::with_capacity(64);
    let mut asm_meta_cache: HashMap<AssetId, Option<([f32; 3], f32, bool)>> =
        HashMap::with_capacity(16);

    world.for_each_block(|bid, chunk_origin, residency, authored| {
        use engine_world::block_soa;
        let header = world.arena().header(bid);
        let start = items.len();
        let affected = cache.affected.contains(&bid);
        if authored
            && !affected
            && !render.dirty.contains(&bid)
            && let Some(block) = render.blocks.get_mut(&bid)
            && (block.slot, block.version, block.residency)
                == (header.chunk_slot, header.version, residency)
        {
            block.used = true;
            render.stats.shared += 1;
            cache.reused_items += block.items.len();
            if !block.items.is_empty() {
                batches.push(RenderBatch::Shared(block.items.clone()));
            }
            return;
        }
        let bytes = world.arena().block_bytes(bid);
        let mut cacheable = authored && !affected;
        for i in 0..block_soa::block_count(bytes) {
            let mut row = block_soa::read_row(bytes, i);
            let overrides = render.overrides.get(&row.id);
            if let Some(o) = overrides {
                if let Some(v) = o.mesh {
                    row.mesh = v;
                }
                if let Some(v) = o.material {
                    row.material = v;
                }
                if let Some(v) = o.tint {
                    row.tint = v;
                }
                for (flag, value) in [
                    (EntityTags::VISIBLE, o.visible),
                    (EntityTags::CAST_SHADOW, o.cast_shadow),
                ] {
                    match value {
                        Some(true) => row.tags.insert(flag),
                        Some(false) => row.tags.remove(flag),
                        None => {}
                    }
                }
            }
            let display = cache.display.get(&row.id);
            let (world_pos, rotation) = display.copied().unwrap_or_else(|| {
                let pos = if header.chunk_slot == engine_world::world::PERSISTENT_CHUNK_SLOT {
                    world.world_position(row.id).unwrap()
                } else {
                    chunk_origin + row.transform.pos().as_dvec3()
                };
                (pos, row.transform.rot())
            });
            cacheable &= !row
                .tags
                .intersects(EntityTags::LIGHT | EntityTags::MOVABLE | EntityTags::HAS_SKELETON);
            // 1. Light Entities -> 64B GpuLight
            if affected && let Some(light) = world.component::<engine_world::LightComponent>(row.id)
            {
                let rel_pos = (world_pos - camera.world_pos).as_vec3();
                let aim_dir = (rotation * Vec3::NEG_Z).normalize_or_zero();
                let (mut shape_params, range) = match light.kind {
                    LightKind::Directional {
                        angular_radius_deg,
                        sky_fraction,
                    } => ([angular_radius_deg, 0.0, sky_fraction, 0.0], 0.0),
                    LightKind::Point { range, radius } => ([radius, 0.0, 0.0, 0.0], range),
                    LightKind::Spot {
                        range,
                        inner_cone_deg,
                        outer_cone_deg,
                        radius,
                    } => (
                        [
                            radius,
                            inner_cone_deg.to_radians().cos(),
                            outer_cone_deg.to_radians().cos(),
                            0.0,
                        ],
                        range,
                    ),
                    LightKind::RectArea {
                        width,
                        height,
                        range,
                        two_sided,
                    } => (
                        [width, height, 0.0, if two_sided { 1.0 } else { 0.0 }],
                        range,
                    ),
                    LightKind::DiskArea {
                        radius,
                        range,
                        two_sided,
                    } => ([radius, 0.0, 0.0, if two_sided { 1.0 } else { 0.0 }], range),
                    LightKind::TubeArea {
                        length,
                        radius,
                        range,
                    } => ([radius, length, 0.0, 0.0], range),
                    LightKind::Hemisphere { ground_color } => (
                        [ground_color[0], ground_color[1], ground_color[2], 0.0],
                        0.0,
                    ),
                };
                // Integer flags in a float lane preserve the 64-byte light ABI.
                if light.casts_shadows {
                    shape_params[3] += 2.0;
                }
                let gpu_l = GpuLight {
                    pos_and_range: [rel_pos.x, rel_pos.y, rel_pos.z, range],
                    dir_and_type: [
                        aim_dir.x,
                        aim_dir.y,
                        aim_dir.z,
                        light.kind.type_code() as f32,
                    ],
                    color_and_power: [
                        light.color[0],
                        light.color[1],
                        light.color[2],
                        light.intensity,
                    ],
                    shape_params,
                };
                if matches!(light.kind, LightKind::Directional { .. }) {
                    dir_lights.push((row.id, gpu_l, light.casts_shadows));
                } else {
                    local_lights.push((row.id, gpu_l));
                }
            }

            // 2. Visible Renderable Entities -> ExtractedRenderItem (regular mesh OR GPU-native Nanite Assembly!)
            if !row.tags.contains(EntityTags::VISIBLE) {
                continue;
            }
            let asm_id = if overrides.is_some_and(|o| o.mesh.is_some()) {
                AssetId::INVALID
            } else {
                world
                    .assemblies()
                    .get(&row.id)
                    .copied()
                    .unwrap_or(AssetId::INVALID)
            };
            if !asm_id.is_valid() && !row.mesh.is_valid() {
                continue;
            }
            let mesh_h = AssetHandle::<MeshAsset>::new(row.mesh);
            let mat_h = AssetHandle::<MaterialAsset>::new(if row.material.is_valid() {
                row.material
            } else {
                AssetId::INVALID
            });
            let Some((bounds_center, bounds_radius, has_joints)) = (if asm_id.is_valid() {
                *asm_meta_cache.entry(asm_id).or_insert_with(|| {
                    let asm = assets.get(
                        AssetHandle::<engine_assets::NaniteAssemblyAsset>::new(asm_id),
                    )?;
                    let mut bmin = Vec3::splat(f32::INFINITY);
                    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
                    // Even a rigid part may inherit a moving parent bone.
                    let mut any_joints = asm.placements.iter().any(|p| p.bone_index != u32::MAX);
                    let mut part_spheres: Vec<([f32; 3], f32, bool)> =
                        Vec::with_capacity(asm.parts.len());
                    for part in &asm.parts {
                        if let Some(pm) = assets.get(part.mesh) {
                            if !pm.joints.is_empty() {
                                any_joints = true;
                            }
                            part_spheres.push((
                                pm.bounds_center,
                                pm.bounds_radius,
                                !pm.joints.is_empty(),
                            ));
                        } else {
                            part_spheres.push(([0.0; 3], 1.0, false));
                        }
                    }
                    for pl in &asm.placements {
                        if let Some(&(pc, pr, _)) = part_spheres.get(pl.part_index as usize) {
                            let c = pl.local_transform.transform_point3(Vec3::from_array(pc));
                            let sx = pl.local_transform.x_axis.truncate().length();
                            let sy = pl.local_transform.y_axis.truncate().length();
                            let sz = pl.local_transform.z_axis.truncate().length();
                            let r = pr * sx.max(sy).max(sz).max(0.01);
                            bmin = bmin.min(c - Vec3::splat(r));
                            bmax = bmax.max(c + Vec3::splat(r));
                        }
                    }
                    let (bc, br) = if bmax.x >= bmin.x {
                        let c = 0.5 * (bmin + bmax);
                        let r = (0.5 * (bmax - bmin)).length().max(asm.bounds_radius);
                        (c.to_array(), r)
                    } else {
                        (
                            [0.0, asm.bounds_radius * 0.5, 0.0],
                            asm.bounds_radius.max(1.0),
                        )
                    };
                    Some((bc, br, any_joints))
                })
            } else {
                *mesh_meta_cache.entry(row.mesh).or_insert_with(|| {
                    assets
                        .get(mesh_h)
                        .map(|m| (m.bounds_center, m.bounds_radius, !m.joints.is_empty()))
                })
            }) else {
                continue;
            };

            let rotation_scale =
                Mat4::from_scale_rotation_translation(row.transform.scl(), rotation, Vec3::ZERO);
            const DYNAMIC_MASK: EntityTags = EntityTags(
                EntityTags::MOVABLE.0
                    | EntityTags::PHYSICS_ACTIVE.0
                    | EntityTags::DYNAMIC_BODY.0
                    | EntityTags::KINEMATIC.0,
            );
            let is_dynamic_transform = display.is_some()
                || row.tags.intersects(DYNAMIC_MASK)
                || entity_skin_slices.contains_key(&row.id)
                || world.bone_attachments().contains_key(&row.id);
            let mut motion_valid = !render.discontinuities.contains(&row.id);
            let current = (world_pos, rotation_scale);
            let (previous_world_pos, previous_rotation_scale) = if is_dynamic_transform {
                cache.current_models.insert(row.id, current);
                prev_world_models.get(&row.id).copied().unwrap_or_else(|| {
                    motion_valid = false;
                    current
                })
            } else {
                current
            };

            // Assign either Character UAF dual-frame skin slice OR 12-Bone Foliage Nanite Skin slice (zero WPO!)
            let (skin_offset, prev_skin_offset, skin_count) =
                if let Some(&(off, cnt)) = entity_skin_slices.get(&row.id) {
                    let prev_off = entity_prev_skin_slices
                        .get(&row.id)
                        .filter(|&&(_, pc)| pc == cnt)
                        .map(|&(po, _)| po)
                        .unwrap_or_else(|| {
                            motion_valid = false;
                            off
                        });
                    (off, prev_off, cnt)
                } else if let Some(base) = foliage_skin_base
                    && has_joints
                    && (row.tags.contains(EntityTags::WIND_ANIMATED)
                        || row.tags.contains(EntityTags::VOXEL_FOLIAGE))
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
            let bounds_offset_w = rotation_scale.transform_point3(Vec3::from_array(bounds_center));
            let bounds_center_world = world_pos + bounds_offset_w.as_dvec3();
            let world_radius = (bounds_radius * max_scl).max(row.bounds[3]);

            items.push(ExtractedRenderItem {
                entity: row.id,
                mesh: mesh_h,
                material: mat_h,
                assembly: asm_id,
                tags: row.tags,
                rotation_scale,
                previous_rotation_scale,
                previous_world_pos,
                motion_valid,
                tint: row.tint,
                skin_offset,
                prev_skin_offset,
                skin_count,
                residency,
                bounds_radius: world_radius,
                world_pos,
                bounds_center_world,
                is_dynamic_transform,
            });
        }
        if cacheable
            && !items[start..]
                .iter()
                .any(|item| item.is_dynamic_transform || !item.motion_valid)
        {
            let page: Arc<[_]> = Arc::from(&items[start..]);
            items.truncate(start);
            if !page.is_empty() {
                batches.push(RenderBatch::Shared(page.clone()));
            }
            let old = render.blocks.insert(
                bid,
                StaticBlock {
                    slot: header.chunk_slot,
                    version: header.version,
                    residency,
                    used: true,
                    items: page,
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
    std::mem::swap(prev_world_models, &mut cache.current_models);
    let instance_count = batches
        .iter()
        .map(|b| match b {
            RenderBatch::Shared(p) => p.len(),
            RenderBatch::Transient(r) => r.len(),
        })
        .sum();

    // Explicit shadow-casting light index (zero `"sun"` string heuristics!)
    let mut primary_shadow_light_idx = u32::MAX;
    let count = dir_lights.len() + local_lights.len();
    let mut lights = reuse_vec(std::mem::take(&mut cache.spare.lights), count);
    let mut light_entities = reuse_vec(std::mem::take(&mut cache.spare.light_entities), count);
    for (id, gpu_l, casts_shadows) in dir_lights {
        light_entities.push(id);
        if casts_shadows && primary_shadow_light_idx == u32::MAX {
            primary_shadow_light_idx = lights.len() as u32;
        }
        lights.push(gpu_l);
    }
    for (id, light) in local_lights {
        light_entities.push(id);
        lights.push(light);
    }

    RenderSnapshot {
        frame_index,
        delta_time_s,
        camera,
        prev_view_proj,
        scene: RenderScene {
            transient: items,
            instance_count,
            batches,
            lights,
            light_entities,
            primary_shadow_light_idx,
            skin_matrices,
        },
        selected_entity,
    }
}
