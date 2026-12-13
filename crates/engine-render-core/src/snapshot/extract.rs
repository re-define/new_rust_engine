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
    AssemblyComponent, ClusterGeometryComponent, GeometryMode, MaterialComponent,
    MaterialInstanceComponent, MeshComponent, ShadowComponent, SkeletonComponent, SkinComponent,
    TextureOverrideComponent, TintComponent, VisibilityComponent,
};
mod bindings;
mod lights;
use bindings::Binding;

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
    dependents: HashMap<AssetId, HashSet<BlockId>>,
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

#[derive(Default)]
pub struct ExtractionCache {
    spare: SnapshotBuffers,
    last_frame: Option<u64>,
    current_models: FrameColumn<(DVec3, Mat4)>,
    previous_models: FrameColumn<(DVec3, Mat4)>,
    affected: HashSet<BlockId>,
    pub render_world: RenderWorld,
    pub reused_items: usize,
    /// Interpolated visual poses never feed back into simulation or movement.
    pub display: FrameColumn<(DVec3, glam::Quat)>,
}

impl ExtractionCache {
    pub fn invalidate_motion(&mut self, id: EntityId) {
        self.previous_models.remove(&id);
    }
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
    items: Arc<RenderColumns>,
    assets: Vec<AssetId>,
}

/// Only the frame-specific inputs. The cache owns projection and previous transforms.
pub struct SnapshotInput<'a> {
    pub frame_index: u64,
    pub delta_time_s: f32,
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
            frame_index,
            delta_time_s,
            camera,
            prev_view_proj,
            entity_skin_slices,
            entity_prev_skin_slices,
            foliage_skin_base,
            prev_foliage_skin_base,
            skin_matrices,
            selected_entity,
        } = input;
        let render = &mut self.render_world;
        if (render.source != 0 && render.source != world.world_id())
            || self
                .last_frame
                .is_some_and(|prev| frame_index != prev.wrapping_add(1))
        {
            self.previous_models.clear();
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
        let mut mesh_meta_cache: HashMap<AssetId, Option<([f32; 3], f32, bool)>> =
            HashMap::with_capacity(64);
        let mut asm_meta_cache: HashMap<AssetId, Option<([f32; 3], f32, bool)>> =
            HashMap::with_capacity(16);

        world.for_each_block(|bid, chunk_origin, residency, authored| {
            use engine_world::block_soa;
            let header = world.arena().header(bid);
            let start = items.len();
            let affected = authored && self.affected.contains(&bid);
            if authored
                && !affected
                && !render.dirty.contains(&bid)
                && let Some(block) = render.blocks.get_mut(&bid)
                && (block.slot, block.version, block.residency)
                    == (header.chunk_slot, header.version, residency)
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
                let mut row = block_soa::read_row(bytes, i);
                let binding = render.binding(row.id);
                let display = self.display.get(&row.id);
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
                    .intersects(EntityTags::MOVABLE | EntityTags::HAS_SKELETON);
                let Some(binding) = binding.filter(|b| b.visible) else {
                    continue;
                };
                let mesh = binding.mesh;
                let asm_id = if mesh.is_valid() {
                    AssetId::INVALID
                } else {
                    binding.assembly
                };
                if !asm_id.is_valid() && !mesh.is_valid() {
                    continue;
                }
                row.tags.insert(EntityTags::VISIBLE);
                if binding.cast {
                    row.tags.insert(EntityTags::CAST_SHADOW);
                }
                if binding.geometry.mode == GeometryMode::ClusterLod {
                    row.tags.insert(EntityTags::CLUSTER_LOD);
                }
                if cacheable {
                    let id = if asm_id.is_valid() { asm_id } else { mesh };
                    if !dependencies.contains(&id) {
                        dependencies.push(id);
                    }
                }
                let mesh_h = AssetHandle::<MeshAsset>::new(mesh);
                let Some((bounds_center, bounds_radius, has_joints)) = (if asm_id.is_valid() {
                    *asm_meta_cache.entry(asm_id).or_insert_with(|| {
                        let asm = assets.get(
                            AssetHandle::<engine_assets::NaniteAssemblyAsset>::new(asm_id),
                        )?;
                        let mut bmin = Vec3::splat(f32::INFINITY);
                        let mut bmax = Vec3::splat(f32::NEG_INFINITY);
                        // Even a rigid part may inherit a moving parent bone.
                        let mut any_joints =
                            asm.placements.iter().any(|p| p.bone_index != u32::MAX);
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
                    *mesh_meta_cache.entry(mesh).or_insert_with(|| {
                        assets
                            .get(mesh_h)
                            .map(|m| (m.bounds_center, m.bounds_radius, !m.joints.is_empty()))
                    })
                }) else {
                    continue;
                };

                let rotation_scale = Mat4::from_scale_rotation_translation(
                    row.transform.scl(),
                    rotation,
                    Vec3::ZERO,
                );
                const DYNAMIC_MASK: EntityTags = EntityTags(
                    EntityTags::MOVABLE.0
                        | EntityTags::PHYSICS_ACTIVE.0
                        | EntityTags::DYNAMIC_BODY.0
                        | EntityTags::KINEMATIC.0,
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
                let mut motion_valid = !render.discontinuities.contains(&row.id);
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
                let bounds_offset_w =
                    rotation_scale.transform_point3(Vec3::from_array(bounds_center));
                let bounds_center_world = world_pos + bounds_offset_w.as_dvec3();
                let world_radius = (bounds_radius * max_scl).max(row.bounds[3]);

                cacheable &= !is_dynamic_transform && motion_valid;
                items.entities.push(row.id);
                items.geometry.push(RenderGeometry {
                    mesh: mesh_h,
                    assembly: asm_id,
                    policy: binding.geometry,
                    tags: row.tags,
                    residency,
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
                // An assembly's bound also depends on each part mesh.
                for item in page.geometry.iter().filter(|p| p.assembly.is_valid()) {
                    if let Some(asm) = assets.get(
                        AssetHandle::<engine_assets::NaniteAssemblyAsset>::new(item.assembly),
                    ) {
                        for part in &asm.parts {
                            if !dependencies.contains(&part.mesh.id) {
                                dependencies.push(part.mesh.id);
                            }
                        }
                    }
                }
                for &id in &dependencies {
                    render.dependents.entry(id).or_default().insert(bid);
                }
                let old = render.blocks.insert(
                    bid,
                    StaticBlock {
                        slot: header.chunk_slot,
                        version: header.version,
                        residency,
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
        std::mem::swap(&mut self.previous_models, &mut self.current_models);
        let instance_count = batches
            .iter()
            .map(|b| match b {
                RenderBatch::Shared(p) => p.len(),
                RenderBatch::Transient(r) => r.len(),
            })
            .sum();

        let (lights, light_entities, primary_shadow_light_idx) =
            self.project_lights(world, &camera);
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
}
