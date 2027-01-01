//! Game thread projection of spatial blocks and ECS components.
use engine_assets::AssetRegistry;
use engine_core::{BlockId, EntityId};
use engine_render_api::abi::CameraSnapshot;
use engine_render_api::snapshot::{
    FrameColumn, RenderBatch, RenderColumns, RenderPageStats, RenderScene, RenderSnapshotBuilder,
    SharedRenderPage, SkinSlices, SnapshotBuffers, reuse_vec,
};
use engine_world::World;
use glam::{DVec3, Mat4, Vec3};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
mod bindings;
mod blocks;
mod fast_geo;
mod geometry;
mod lights;
#[cfg(test)]
mod tests;
use bindings::Binding;
use blocks::BlockExtractCtx;
use fast_geo::{FastGeoCacheEntry, FastGeoPageIdAllocator, FastGeoSlotAllocator};
use geometry::{BoundsPool, Source};

/// Persistent projection owned by the game thread. Published snapshots own
/// their own strong references and never need to replay an earlier delta.
#[derive(Default)]
pub struct RenderWorld {
    cursor: engine_world::DeltaCursor,
    blocks: HashMap<BlockId, StaticBlock>,
    bindings: Vec<Binding>,
    bounds: BoundsPool,
    dependents: HashMap<Source, HashSet<BlockId>>,
    dirty: HashSet<BlockId>,
    discontinuities: HashSet<EntityId>,
    mesh_cursor: engine_assets::AssetCursor,
    foliage_cursor: engine_assets::AssetCursor,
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
    history: ViewHistory,
    other_views: HashMap<u64, ViewHistory>,
    current_models: FrameColumn<(DVec3, glam::Mat3)>,
    affected: HashSet<BlockId>,
    light_directional: Vec<lights::DirectionalLightEntry>,
    light_local: Vec<lights::LocalLightEntry>,
    fast_geo_world: u64,
    fast_geo_cursor: engine_world::MessageCursor<engine_world::FastGeoDelta>,
    fast_geo_dependents: HashMap<Source, HashSet<engine_world::FastGeoPageKey>>,
    fast_geo_wind_columns: HashSet<engine_world::FastGeoPageKey>,
    fast_geo_foliage_offsets: (Option<u32>, Option<u32>),
    fast_geo_cache: HashMap<engine_world::FastGeoPageKey, FastGeoCacheEntry>,
    fast_geo_slots: FastGeoSlotAllocator,
    fast_geo_page_ids: FastGeoPageIdAllocator,
    pub render_world: RenderWorld,
    pub reused_items: usize,
    /// Interpolated visual poses never feed back into simulation or movement.
    pub display: FrameColumn<(DVec3, glam::Quat)>,
}

#[derive(Default)]
struct ViewHistory {
    source: Option<(u64, u64, u64)>,
    handoffs: engine_world::static_scene::handoff::Handoffs,
    previous_models: FrameColumn<(DVec3, glam::Mat3)>,
    retained_lights: HashMap<EntityId, (u32, f32)>,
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
    /// Forget both the projection history and interpolated transform on a discontinuity.
    pub fn invalidate_motion(&mut self, id: EntityId) {
        self.history.previous_models.remove(&id);
        for view in self.other_views.values_mut() {
            view.previous_models.remove(&id);
        }
        self.display.remove(&id);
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
    items: SharedRenderPage,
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
    fn reset_history_if_needed(&mut self, world: &World, time: engine_core::time::FrameTime) {
        let source = (world.world_id(), time.history_epoch, time.frame_id);
        let previous = self.history.source.replace(source);
        if time.resets_history()
            || previous.is_some_and(|(world, epoch, frame)| {
                (world, epoch, frame.wrapping_add(1)) != source
            })
        {
            self.history.previous_models.clear();
            self.history.handoffs = Default::default();
            self.history.retained_lights.clear();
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
            self.history
                .handoffs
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
            self.history.handoffs = Default::default();
        }
        static_frame
    }

    /// Construct the primary projection. Call `finish` before handing the frame to a consumer.
    pub fn extract(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        input: SnapshotInput<'_>,
    ) -> RenderSnapshotBuilder {
        self.other_views.clear();
        self.project(world, assets, input, true)
    }

    /// Project a single immutable world cut in input order. View 0 is the
    /// single-view path. Supply camera-relative packets for each view separately.
    /// Omitting a view retires its temporal state, even if its ID is reused.
    pub fn extract_views(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        views: Vec<(u64, SnapshotInput<'_>)>,
    ) -> anyhow::Result<Vec<(u64, RenderSnapshotBuilder)>> {
        let mut seen = HashSet::with_capacity(views.len());
        for (id, input) in &views {
            anyhow::ensure!(seen.insert(*id), "duplicate viewport {id}");
            let primary = &views[0].1;
            anyhow::ensure!(
                input.time.frame_id == primary.time.frame_id
                    && input.foliage_skin_base == primary.foliage_skin_base
                    && input.prev_foliage_skin_base == primary.prev_foliage_skin_base
                    && std::ptr::eq(input.entity_skin_slices, primary.entity_skin_slices)
                    && std::ptr::eq(
                        input.entity_prev_skin_slices,
                        primary.entity_prev_skin_slices
                    ),
                "viewport {id} does not share the simulation frame and skin layout"
            );
        }
        self.other_views.retain(|id, _| seen.contains(id));
        if !seen.contains(&0) {
            self.history = ViewHistory::default();
        }
        let mut output = Vec::with_capacity(views.len());
        for (id, input) in views {
            if id != 0 {
                std::mem::swap(&mut self.history, self.other_views.entry(id).or_default());
            }
            let frame = self.project(world, assets, input, output.is_empty());
            if id != 0 {
                std::mem::swap(&mut self.history, self.other_views.get_mut(&id).unwrap());
            }
            output.push((id, frame));
        }
        Ok(output)
    }

    fn project(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        input: SnapshotInput<'_>,
        first: bool,
    ) -> RenderSnapshotBuilder {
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
        let compiled = if first {
            self.reused_items = 0;
            self.collect_affected_blocks(world, entity_skin_slices);
            let changes = self.render_world.prepare(
                world,
                assets,
                (foliage_skin_base, prev_foliage_skin_base),
            );
            self.prepare_fast_geo_pages(world, assets, changes.as_ref())
        } else {
            // Reuse pages built by the first projection without clearing per-row
            // discontinuities or replaying the asset journal for every viewport.
            self.render_world.dirty.clear();
            0
        };
        let mut batches = reuse_vec(std::mem::take(&mut self.spare.batches), 0);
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

        let fast_geo = self.extract_fast_geo_pages(&camera, compiled, &mut batches);

        std::mem::swap(&mut self.history.previous_models, &mut self.current_models);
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
        RenderSnapshotBuilder {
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
