//! Spatial block traversal and static-page column caching for ECS renderable entities.

use super::*;
use engine_assets::{FOLIAGE_BONE_COUNT, foliage_wind_variant};
use engine_core::{AssetHandle, AssetId, EntityTags};
use engine_render_api::snapshot::{
    RenderBounds, RenderGeometry, RenderMotion, RenderSkin, RenderSurface, RenderTransform,
};

pub(super) struct BlockExtractCtx<'a> {
    pub(super) camera: &'a CameraSnapshot,
    pub(super) entity_skin_slices: &'a SkinSlices,
    pub(super) entity_prev_skin_slices: &'a SkinSlices,
    pub(super) foliage_skin_base: Option<u32>,
    pub(super) prev_foliage_skin_base: Option<u32>,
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
    pub(super) fn extract_world_blocks(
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
                self.history
                    .previous_models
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
            self.cache_static_block(block, start, dependencies, items, batches);
        } else if items.len() > start {
            batches.push(RenderBatch::Transient(start..items.len()));
        }
    }

    fn cache_static_block(
        &mut self,
        block: BlockTarget,
        start: usize,
        dependencies: Vec<Source>,
        items: &mut RenderColumns,
        batches: &mut Vec<RenderBatch>,
    ) {
        let render = &mut self.render_world;
        let page = SharedRenderPage::new(items.freeze_tail(start));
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
    }
}
