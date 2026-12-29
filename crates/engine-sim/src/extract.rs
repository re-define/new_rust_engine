//! Game thread projection of spatial blocks and ECS components.
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, MaterialKey, MeshAsset, foliage_wind_variant,
};
use engine_core::{AssetHandle, AssetId, BlockId, EntityId, EntityTags};
use engine_render_api::abi::{CameraSnapshot, GpuLight};
use engine_render_api::snapshot::{
    FrameColumn, GpuLightHistory, RenderBatch, RenderBounds, RenderColumns, RenderGeometry,
    RenderMotion, RenderPageStats, RenderScene, RenderSkin, RenderSnapshot, RenderSurface,
    RenderTransform, SkinSlices, SnapshotBuffers, reuse_vec,
};
use engine_world::{
    AssemblyComponent, ClusterGeometryComponent, DrawDistance, LightKind, MaterialComponent,
    MaterialInstanceComponent, MeshComponent, ShadowComponent, SkeletonComponent, SkinComponent,
    TextureOverrideComponent, TintComponent, VisibilityComponent, World,
};
use glam::{DVec3, Mat4, Vec3};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
mod bindings;
mod fast_geo;
use fast_geo::{FastGeoCacheEntry, FastGeoPageIdAllocator, FastGeoSlotAllocator};
mod geometry;
mod lights;
#[cfg(test)]
mod tests;
use bindings::Binding;
use geometry::{BoundsPool, Source};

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
#[derive(Default)]
pub struct ExtractionCache {
    spare: SnapshotBuffers,
    handoffs: engine_world::static_scene::handoff::Handoffs,
    last_frame: Option<u64>,
    current_models: FrameColumn<(DVec3, glam::Mat3)>,
    previous_models: FrameColumn<(DVec3, glam::Mat3)>,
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

struct BlockExtractCtx<'a> {
    camera: &'a CameraSnapshot,
    entity_skin_slices: &'a SkinSlices,
    entity_prev_skin_slices: &'a SkinSlices,
    foliage_skin_base: Option<u32>,
    prev_foliage_skin_base: Option<u32>,
}

struct BlockTarget {
    bid: BlockId,
    chunk_origin: DVec3,
    slot: u32,
    version: u64,
    authored: bool,
    affected: bool,
}

fn resolve_entity_skin(
    ctx: &BlockExtractCtx<'_>,
    source: EntityId,
    skin: Option<&(u32, u32)>,
    world_pos: DVec3,
    wind_skinned: bool,
    motion_valid: &mut bool,
) -> (u32, u32, u32) {
    // Assign either Character UAF dual-frame skin slice OR 12-Bone Foliage Nanite Skin slice (zero WPO!)
    if let Some(&(off, cnt)) = skin {
        let prev_off = ctx
            .entity_prev_skin_slices
            .get(&source)
            .filter(|&&(_, pc)| pc == cnt)
            .map(|&(po, _)| po)
            .unwrap_or_else(|| {
                *motion_valid = false;
                off
            });
        (off, prev_off, cnt)
    } else if let Some(base) = ctx.foliage_skin_base
        && wind_skinned
    {
        let variant = foliage_wind_variant(world_pos);
        let rel_off = (variant * FOLIAGE_BONE_COUNT) as u32;
        let curr_off = base + rel_off;
        let prev_off = ctx
            .prev_foliage_skin_base
            .map(|pb| pb + rel_off)
            .unwrap_or_else(|| {
                *motion_valid = false;
                curr_off
            });
        (curr_off, prev_off, FOLIAGE_BONE_COUNT as u32)
    } else {
        (u32::MAX, u32::MAX, 0)
    }
}

impl ExtractionCache {
    fn reset_history_if_needed(&mut self, world: &World, time: engine_core::time::FrameTime) {
        let switched =
            self.render_world.source != 0 && self.render_world.source != world.world_id();
        if time.resets_history()
            || switched
            || self
                .last_frame
                .is_some_and(|prev| time.frame_id != prev.wrapping_add(1))
        {
            self.previous_models.clear();
            self.handoffs = Default::default();
            self.retained_lights.clear();
            if switched {
                self.reset_fast_geo_cache();
            }
        }
    }

    fn collect_affected_blocks(&mut self, world: &World, entity_skin_slices: &SkinSlices) {
        self.affected.clear();
        for &id in self.display.keys().chain(entity_skin_slices.keys()) {
            if let Some(loc) = world.location(id)
                && loc.is_authored()
            {
                self.affected.insert(loc.block_id);
            }
        }
    }

    fn extract_world_blocks(
        &mut self,
        world: &World,
        ctx: &BlockExtractCtx<'_>,
        items: &mut RenderColumns,
        batches: &mut Vec<RenderBatch>,
    ) {
        world.for_each_block(|bid, chunk_origin, residency, authored| {
            // UE 3-state World Partition: staged `Loaded` cells remain hidden from rendering
            // until promoted to `Activated` (no I/O or entity respawn).
            if authored && residency != engine_world::ChunkResidency::Activated {
                return;
            }
            let header = world.arena().header(bid);
            let affected = authored && self.affected.contains(&bid);
            if authored
                && !affected
                && !self.render_world.dirty.contains(&bid)
                && let Some(block) = self.render_world.blocks.get_mut(&bid)
                && (block.slot, block.version) == (header.chunk_slot, header.version)
            {
                block.used = true;
                self.render_world.stats.shared += 1;
                self.reused_items += block.items.len();
                if !block.items.is_empty() {
                    batches.push(RenderBatch::Shared(block.items.clone()));
                }
                return;
            }
            self.extract_block_rows(
                world,
                BlockTarget {
                    bid,
                    chunk_origin,
                    slot: header.chunk_slot,
                    version: header.version,
                    authored,
                    affected,
                },
                ctx,
                items,
                batches,
            );
        });
    }

    fn extract_block_rows(
        &mut self,
        world: &World,
        block: BlockTarget,
        ctx: &BlockExtractCtx<'_>,
        items: &mut RenderColumns,
        batches: &mut Vec<RenderBatch>,
    ) {
        use engine_world::block_soa;
        const DYNAMIC_MASK: EntityTags = EntityTags(
            EntityTags::MOVABLE.0 | EntityTags::DYNAMIC_BODY.0 | EntityTags::KINEMATIC.0,
        );
        let start = items.len();
        let bytes = world.arena().block_bytes(block.bid);
        let mut cacheable = block.authored && !block.affected;
        let mut dependencies = Vec::new();
        for i in 0..block_soa::block_count(bytes) {
            let row = block_soa::read_row(bytes, i);
            cacheable &= !row
                .tags
                .intersects(EntityTags::MOVABLE | EntityTags::HAS_SKELETON);
            let Some(&binding) = self.render_world.binding(row.id).filter(|b| b.visible) else {
                continue;
            };
            let Some(slot) = binding.bounds else { continue };
            let (geometry, local, continuous) = self.render_world.bounds.get(slot);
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
            let display = self.display.get(&row.id).copied();
            let (world_pos, rotation) = display.unwrap_or_else(|| {
                let pos = if block.slot == engine_world::world::PERSISTENT_CHUNK_SLOT {
                    world.world_position(row.id).unwrap()
                } else {
                    block.chunk_origin + row.transform.pos().as_dvec3()
                };
                (pos, row.transform.rot())
            });
            // Opt-in ranges are evaluated against the current camera,
            // including otherwise shared, authored pages. Reject before
            // building the motion row, so a return starts fresh history.
            let mut coverage = 0;
            if let Some(range) = binding.distance {
                cacheable = false;
                let phase = range.phase(world_pos.distance_squared(ctx.camera.world_pos));
                if phase <= 1e-6 {
                    continue;
                }
                if let Some(code) = engine_world::static_scene::handoff::threshold(phase) {
                    coverage = code | 128;
                }
            }
            let rotation_scale =
                RenderTransform::scale_rotation_mat3(row.transform.scl(), rotation);
            let source = binding.pose_source.unwrap_or(row.id);
            let skin = (source == row.id || world.is_alive(source))
                .then(|| ctx.entity_skin_slices.get(&source))
                .flatten();
            cacheable &= binding.pose_source.is_none();
            let is_dynamic_transform = display.is_some()
                || row.tags.intersects(DYNAMIC_MASK)
                || skin.is_some()
                || binding.socket.is_some();
            let mut motion_valid =
                continuous && !self.render_world.discontinuities.contains(&row.id);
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

            let (skin_offset, prev_skin_offset, skin_count) = resolve_entity_skin(
                ctx,
                source,
                skin,
                world_pos,
                local.has_joints && wind,
                &mut motion_valid,
            );

            // Exact world & camera-relative bounding sphere for GPU-driven culling + persistent GPUScene diffing!
            let max_scl = row.transform.scl().abs().max_element().max(0.01);
            let bounds_offset_w = rotation_scale.mul_vec3(Vec3::from_array(local.center));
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
            let render = &mut self.render_world;
            let page = Arc::new(items.freeze_tail(start));
            if !page.is_empty() {
                batches.push(RenderBatch::Shared(page.clone()));
            }
            if let Some(old) = render.blocks.get(&block.bid) {
                RenderWorld::remove_links(&mut render.dependents, block.bid, &old.assets);
            }
            for &id in &dependencies {
                render.dependents.entry(id).or_default().insert(block.bid);
            }
            let old = render.blocks.insert(
                block.bid,
                StaticBlock {
                    slot: block.slot,
                    version: block.version,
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
    }

    fn build_static_frame(
        &mut self,
        world: &World,
        camera: &CameraSnapshot,
        frustum: &ViewFrustum,
        time: engine_core::time::FrameTime,
        fast_geo: (Vec<Arc<engine_world::static_scene::StaticPage>>, usize),
    ) -> engine_world::static_scene::StaticFrame {
        let (foliage_skin_base, prev_foliage_skin_base) = self.render_world.foliage_offsets;
        let (fast_geo_static_pages, fast_geo_static_rows) = fast_geo;
        let mut static_frame = engine_world::static_scene::StaticScene::snapshot(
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
        static_frame
    }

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
        self.reset_history_if_needed(world, time);
        self.render_world
            .prepare(world, assets, (foliage_skin_base, prev_foliage_skin_base));
        self.reused_items = 0;
        self.collect_affected_blocks(world, entity_skin_slices);
        let mut batches = reuse_vec(std::mem::take(&mut self.spare.batches), 0);
        self.last_frame = Some(time.frame_id);
        self.current_models.clear();
        let mut items = std::mem::take(&mut self.spare.items)
            .reuse(entity_skin_slices.keys().len() + self.display.len());

        let block_ctx = BlockExtractCtx {
            camera: &camera,
            entity_skin_slices,
            entity_prev_skin_slices,
            foliage_skin_base,
            prev_foliage_skin_base,
        };
        self.extract_world_blocks(world, &block_ctx, &mut items, &mut batches);
        self.render_world.finish();

        // Zero-entity FastGeoPage extraction fast path driven incrementally by `MessageCursor<FastGeoDelta>`:
        // - Non-assembly `FastGeoStaticCluster`s compile ONCE per mount into immutable `Arc<StaticPage>`s
        let fast_geo = self.extract_fast_geo_pages(world, assets, &camera, &mut batches);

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
            &extensions,
            &mut secondary_lights,
            &mut light_history,
        );
        let static_frame = self.build_static_frame(world, &camera, &frustum, time, fast_geo);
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
            extensions,
        }
    }
}
