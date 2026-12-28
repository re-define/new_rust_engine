//! UE 5.10 / 6.0-aligned 3-state World Partition streaming (`Unloaded / Loaded / Activated`).
//!
//! Spatial cells exclusively manage residency, async I/O staging, O(1) activation toggles,
//! `FastGeoPage` mounting, and HLOD distant representation selection. Simulation module
//! activation (Physics, UAF, Mover, AI) is completely decoupled from `World::stream`.

use super::*;
mod build;
mod stream;
use crate::streaming::{CellCounts, CellRows, StreamView, Transition};

impl CellCounts {
    fn blocks(self) -> usize {
        self.detail.div_ceil(BLOCK_ENTITY_CAPACITY) + self.shared.div_ceil(BLOCK_ENTITY_CAPACITY)
    }
    // Original indices are stable within a layer, including after actor promotions.
    fn slot(self, i: usize) -> (Layer, usize) {
        if i < self.detail {
            (Layer::Detail, i)
        } else {
            (Layer::Shared, i - self.detail)
        }
    }
    // Physical rows are dense and exclude actors that already left the cell.
    fn location(self, i: usize) -> (usize, usize) {
        if i < self.detail {
            (i / BLOCK_ENTITY_CAPACITY, i % BLOCK_ENTITY_CAPACITY)
        } else {
            let j = i - self.detail;
            (
                self.detail.div_ceil(BLOCK_ENTITY_CAPACITY) + j / BLOCK_ENTITY_CAPACITY,
                j % BLOCK_ENTITY_CAPACITY,
            )
        }
    }
}

#[derive(Clone, Copy)]
enum Retire {
    All,
    Authored,
}

#[derive(Default)]
pub(super) struct WorldPartition {
    pub(super) blueprints: HashMap<IVec3, ChunkSource>,
    // Authored slot -> live actor promoted out of its original layer.
    pub(super) promoted: HashMap<IVec3, HashMap<(Layer, usize), EntityId>>,
    stream_index: crate::streaming::StreamIndex,
    stream_queue: StreamQueue,
    changes: Vec<Transition>,
    /// Reusable sorted `(z, x)` unready cell list for zero-alloc HLOD handoff queries.
    unready_scratch: Vec<(i32, i32, i32)>,
    representations: Option<crate::RepresentationIndex>,
    building: Option<build::Build>,
    last_stream_hash: Option<u64>,
    last_config_tick: u64,
    /// Monotonic counter for structural blueprint/chunk/representation registry edits.
    /// Config/origin/source edits invalidate `last_stream_hash` automatically via `World` resource ticks.
    structural_epoch: u64,
    last_deferred: u32,
}

impl WorldPartition {
    pub(super) fn configure_cell_grid(&mut self, chunk_size_m: f32, chunk_height_m: Option<f32>) {
        self.stream_index
            .configure_cell_grid(chunk_size_m, chunk_height_m);
    }

    pub(super) fn bump_structural_epoch(&mut self) {
        self.structural_epoch = self.structural_epoch.wrapping_add(1);
        self.last_stream_hash = None;
    }
}

impl World {
    pub fn install_representations(&mut self, index: crate::RepresentationIndex) {
        self.partition.representations = Some(index);
        self.partition.bump_structural_epoch();
    }
    pub fn representation_index(&self) -> Option<&crate::RepresentationIndex> {
        self.partition.representations.as_ref()
    }
    pub fn representation_index_mut(&mut self) -> Option<&mut crate::RepresentationIndex> {
        self.partition.representations.as_mut()
    }
    pub fn representation_selection(&self) -> Option<&crate::RepresentationSelection> {
        self.partition
            .representations
            .as_ref()
            .map(|r| &r.selection)
    }

    pub fn set_io_pool(&mut self, pool: &engine_jobs::io::IoPool) {
        self.partition.stream_queue.use_pool(pool);
    }
    /// Extra world-partition anchor volumes in the same coordinate system.
    /// Stored in `SimulationOrigins` resource so its change tick automatically invalidates streaming hashes.
    pub fn set_simulation_origins(&mut self, origins: &[DVec3]) -> Result<()> {
        anyhow::ensure!(
            origins.iter().all(|p| p.is_finite()),
            "non-finite streaming anchor origin"
        );
        if let Some(res) = self.resource_mut::<SimulationOrigins>() {
            res.0.clear();
            res.0.extend_from_slice(origins);
        } else {
            self.insert_resource(SimulationOrigins(origins.to_vec()));
        }
        Ok(())
    }
    pub fn simulation_origins(&self) -> &[DVec3] {
        self.resource::<SimulationOrigins>()
            .map_or(&[], |res| res.0.as_slice())
    }
    /// Register weighted streaming anchors (split-screen players, portals, cinematic targets).
    /// Stored in `StreamingSources` resource so its change tick automatically invalidates streaming hashes.
    pub fn set_streaming_sources(&mut self, sources: &[crate::StreamingSource]) -> Result<()> {
        for s in sources {
            anyhow::ensure!(
                s.position.is_finite()
                    && s.forward.is_finite()
                    && s.radius_override_m.is_finite()
                    && s.radius_override_m >= 0.0
                    && s.sector_half_angle_rad.is_finite()
                    && s.sector_half_angle_rad >= 0.0,
                "invalid StreamingSource"
            );
        }
        if let Some(res) = self.resource_mut::<StreamingSources>() {
            res.0.clear();
            res.0.extend_from_slice(sources);
        } else {
            self.insert_resource(StreamingSources(sources.to_vec()));
        }
        Ok(())
    }
    pub fn streaming_sources(&self) -> &[crate::StreamingSource] {
        self.resource::<StreamingSources>()
            .map_or(&[], |res| res.0.as_slice())
    }
    /// Override slow-streaming warning / collision-blocking policy at runtime.
    pub fn set_slow_streaming_policy(&mut self, policy: crate::SlowStreamingPolicy) -> Result<()> {
        let mut next = self.config;
        next.slow_streaming = policy;
        next.validate()?;
        self.config = next;
        if let Some(cfg) = self.resource_mut::<StreamingConfig>() {
            *cfg = next;
        } else {
            self.insert_resource(next);
        }
        Ok(())
    }

    /// Recycle the entities in this spatial chunk and return all
    /// its 64 KiB `BlockId`s directly back to `WorldMemoryArena`'s free-list with zero heap fragmentation.
    pub fn unload_chunk(&mut self, coord: IVec3) {
        self.partition.stream_index.reset(coord);
        self.retire_blocks(coord, Retire::All);
        self.unmount_fast_geo_page(coord, 0);
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
        self.partition.bump_structural_epoch();
    }

    fn retire_blocks(&mut self, coord: IVec3, scope: Retire) {
        self.unmount_fast_geo_page(coord, 0);
        let Some(mut chunk) = self.spatial.chunks.remove(&coord) else {
            return;
        };
        let was_activated = chunk.residency == ChunkResidency::Activated;
        chunk.staged_fast_geo = None;
        self.components.retire_cell(coord, &mut self.registry);
        chunk.blocks.retain(|&bid| {
            let header = self.spatial.arena.header(bid);
            let is_authored = matches!(header.archetype_id, AUTHORED | SHARED);
            if !matches!(scope, Retire::All) && !is_authored {
                return true;
            }
            let count = header.count as usize;
            let entity_was_activated = was_activated || !is_authored;
            for i in 0..count {
                let bytes = self.spatial.arena.block_bytes(bid);
                let (id, tags) = (block_soa::ids(bytes)[i], block_soa::tags(bytes)[i]);
                self.retire_entity(id, tags, entity_was_activated);
            }
            self.spatial.arena.free_block(bid);
            false
        });
        if !chunk.blocks.is_empty() {
            chunk.residency = ChunkResidency::Unloaded;
            self.spatial.chunks.insert(coord, chunk);
        }
    }

    pub fn register_chunk_blueprint(&mut self, bp: ChunkBlueprint) {
        self.register_source(bp.coord, ChunkSource::Memory(std::sync::Arc::new(bp)));
    }

    pub fn register_chunk_file(&mut self, coord: IVec3, file: std::path::PathBuf) {
        self.register_source(coord, ChunkSource::File(file));
    }

    fn register_source(&mut self, coord: IVec3, source: ChunkSource) {
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
        self.partition.promoted.remove(&coord);
        let bounds = source.content_bounds();
        if self.partition.blueprints.insert(coord, source).is_none() {
            self.partition.stream_index.add(coord, bounds);
        } else {
            self.partition.stream_index.reset(coord);
            self.partition.stream_index.update_bounds(coord, bounds);
        }
        self.retire_blocks(coord, Retire::Authored);
        self.partition.bump_structural_epoch();
    }

    pub fn blueprints(&self) -> &HashMap<IVec3, ChunkSource> {
        &self.partition.blueprints
    }

    /// Synchronous for initial placement, deterministic captures and explicit teleports.
    pub fn update_streaming(&mut self, position: DVec3) -> Result<StreamingStats> {
        self.stream_sync(StreamSources::camera(position))
    }

    pub fn stream_sync(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream_sync_view(sources, StreamView::default(), None)
    }

    /// Finish all reads and transitions now. Only `None` signals a camera cut.
    pub fn stream_sync_view(
        &mut self,
        sources: StreamSources,
        view: StreamView,
        dt: Option<f32>,
    ) -> Result<StreamingStats> {
        self.stream(sources, None, view, dt, &[])
    }

    pub fn stream_frame(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(
            sources,
            Some(self.partition.stream_queue.frame),
            StreamView::default(),
            None,
            &[],
        )
    }

    /// `dt` is elapsed view time in seconds. `None` signals a camera cut (clears retention immediately).
    pub fn stream_frame_view(
        &mut self,
        sources: StreamSources,
        view: StreamView,
        frame_id: u64,
        dt: Option<f32>,
    ) -> Result<StreamingStats> {
        self.stream(sources, Some(frame_id), view, dt, &[])
    }

    /// Stream concurrently across multiple camera viewports (split-screen, portals, PiP).
    pub fn stream_multi_view(
        &mut self,
        views: &[(StreamSources, StreamView)],
        budget_frame: Option<u64>,
        dt: Option<f32>,
    ) -> Result<StreamingStats> {
        let Some(&(primary_src, primary_view)) = views.first() else {
            return Ok(self.last_streaming_stats);
        };
        let extra_views: Vec<crate::StreamingSource> = views
            .iter()
            .skip(1)
            .map(|&(src, _)| crate::StreamingSource {
                position: src.view,
                forward: (src.predicted - src.view).normalize_or_zero(),
                priority: 16,
                radius_override_m: 0.0,
                sector_half_angle_rad: std::f32::consts::PI,
                target_state: ChunkResidency::Activated,
            })
            .collect();
        self.stream(primary_src, budget_frame, primary_view, dt, &extra_views)
    }

    /// O(1) toggle between `Loaded` (staged hidden) and `Activated` (live in world).
    /// Performs zero disk I/O, zero entity allocation, and never activates simulation tags.
    fn toggle_residency(&mut self, coord: IVec3, desired: ChunkResidency) {
        let prev = self
            .spatial
            .chunks
            .get(&coord)
            .map_or(ChunkResidency::Unloaded, |c| c.residency);
        let chunk = self.ensure_chunk(coord, desired);
        chunk.residency = desired;
        if prev == desired {
            return;
        }
        let staged_fg = chunk.staged_fast_geo.clone();
        if desired == ChunkResidency::Activated {
            if let Some(page) = staged_fg {
                self.mount_fast_geo_page(page);
            }
            let mut entered_ids = Vec::new();
            let chunk = &self.spatial.chunks[&coord];
            for &bid in &chunk.blocks {
                let owner = self.spatial.arena.header(bid).archetype_id;
                if !matches!(owner, AUTHORED | SHARED) {
                    continue;
                }
                let bytes = self.spatial.arena.block_bytes(bid);
                entered_ids.extend_from_slice(block_soa::ids(bytes));
            }
            if !entered_ids.is_empty() {
                self.emit_residency_batch(&entered_ids, true);
            } else {
                self.events.residency_epoch = self.events.residency_epoch.wrapping_add(1);
            }
        } else if desired == ChunkResidency::Loaded {
            self.unmount_fast_geo_page(coord, 0);
            let mut exited_ids = Vec::new();
            let mut physics_exited = Vec::new();
            let chunk = &self.spatial.chunks[&coord];
            for &bid in &chunk.blocks {
                let owner = self.spatial.arena.header(bid).archetype_id;
                if !matches!(owner, AUTHORED | SHARED) {
                    continue;
                }
                let bytes = self.spatial.arena.block_metadata_mut(bid);
                let (ids, tags_col) = block_soa::ids_and_tags_mut(bytes);
                for (&id, tags) in ids.iter().zip(tags_col.iter_mut()) {
                    // Leaving Activated revokes eligibility for all simulation modules immediately.
                    self.components.set_active(
                        &mut self.registry.locations[id.index as usize],
                        SystemActivity::NONE,
                    );
                    if tags.contains(EntityTags::PHYSICS_ACTIVE) {
                        tags.remove(EntityTags::PHYSICS_ACTIVE);
                        physics_exited.push(id);
                    }
                    tags.remove(EntityTags::UAF_ACTIVE);
                    exited_ids.push(id);
                }
            }
            if !physics_exited.is_empty() {
                self.emit_physics_activity_batch(&physics_exited, false);
            }
            if !exited_ids.is_empty() {
                self.emit_residency_batch(&exited_ids, false);
            } else {
                self.events.residency_epoch = self.events.residency_epoch.wrapping_add(1);
            }
        }
    }

    fn spawn_count(&self, coord: IVec3, total: CellCounts) -> CellCounts {
        let mut count = total;
        let promoted = self.partition.promoted.get(&coord);
        if let Some(slots) = promoted {
            for (&(layer, index), &id) in slots {
                if self.is_alive(id) {
                    if layer == Layer::Shared && index < total.shared {
                        count.shared -= 1;
                    }
                    if layer == Layer::Detail && index < total.detail {
                        count.detail -= 1;
                    }
                }
            }
        }
        if let Some(delta) = self.persistence.chunk_delta(coord) {
            for &key in &delta.destroyed_slots {
                let idx = key.index as usize;
                let layer = match key.layer {
                    crate::AuthoredLayerKind::Detail => Layer::Detail,
                    crate::AuthoredLayerKind::Shared => Layer::Shared,
                };
                if promoted
                    .and_then(|s| s.get(&(layer, idx)))
                    .is_some_and(|&id| self.is_alive(id))
                {
                    continue;
                }
                if layer == Layer::Shared && idx < total.shared {
                    count.shared = count.shared.saturating_sub(1);
                }
                if layer == Layer::Detail && idx < total.detail {
                    count.detail = count.detail.saturating_sub(1);
                }
            }
            count.detail += delta.runtime_entities.len();
        }
        count
    }

    fn has_room(&self, coord: IVec3, blocks: usize) -> bool {
        let reclaim = self.spatial.chunks.get(&coord).map_or(0, |chunk| {
            chunk
                .blocks
                .iter()
                .filter(|&&bid| {
                    matches!(
                        self.spatial.arena.header(bid).archetype_id,
                        AUTHORED | SHARED
                    )
                })
                .count()
        });
        blocks <= self.spatial.arena.free_blocks_count() as usize + reclaim
    }

    fn cancel_build(&mut self, coord: IVec3) {
        if self
            .partition
            .building
            .as_ref()
            .is_some_and(|b| b.change.coord == coord)
        {
            self.partition.building.take().unwrap().cancel(self);
        }
    }

    fn prepare_row(&self, coord: IVec3, slot: (Layer, usize), d: &mut EntitySpawnDesc) -> bool {
        if self
            .partition
            .promoted
            .get(&coord)
            .and_then(|slots| slots.get(&slot))
            .is_some_and(|&id| self.is_alive(id))
        {
            return false;
        }
        if !self.persistence.is_empty() {
            let key = crate::AuthoredSlotKey {
                layer: slot.0.kind(),
                index: slot.1 as u32,
            };
            if self.persistence.is_destroyed(coord, key) {
                return false;
            }
            if let Some(saved) = self.persistence.mutated_state(coord, key) {
                d.world_position = saved.world_position;
                d.rotation = saved.rotation;
                d.scale = saved.scale;
                if let Some(tags) = saved.tags {
                    d.tags = tags;
                }
            }
        }
        d.tags.insert(EntityTags::SPATIALLY_LOADED);
        // Streaming never activates simulation flags; Physics / UAF / Mover / AI own activation.
        d.tags
            .remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
        true
    }

    fn commit_layer(
        &mut self,
        change: Transition,
        stats: &mut StreamingStats,
        budget: Option<std::time::Instant>,
    ) -> Result<bool> {
        let Transition { coord, .. } = change;
        let rows = if let Some(start) = budget {
            let staging = self
                .partition
                .building
                .as_ref()
                .is_some_and(|b| b.change.coord == coord);
            if !staging {
                let Some(total) = self.partition.stream_queue.ready(coord) else {
                    return Ok(false);
                };
                let count = self.spawn_count(coord, total);
                let len = count.total();
                if !self.has_room(coord, count.blocks()) {
                    return Ok(false);
                }
                let large = len > self.config.max_spawns_per_frame.min(256);
                if large && self.partition.building.is_some()
                    || !large
                        && stats.committed_entities as usize + len
                            > self.config.max_spawns_per_frame
                {
                    return Ok(false);
                }
                let (rows, receipt) = self.partition.stream_queue.take(coord)?;
                if large {
                    self.partition.building =
                        Some(build::Build::new(self, change, rows, count, receipt)?);
                } else {
                    self.publish_rows(change, rows, stats)?;
                    receipt.finish("CellPublished", self.partition.stream_queue.frame);
                    return Ok(true);
                }
            }
            let mut building = self.partition.building.take().unwrap();
            building.change.desired = change.desired;
            if !building.step(self, stats, start) {
                self.partition.building = Some(building);
                return Ok(false);
            }
            building.publish(self);
            return Ok(true);
        } else {
            self.partition.blueprints[&coord].read_on(coord, None)?
        };
        anyhow::ensure!(
            self.has_room(coord, self.spawn_count(coord, rows.counts()).blocks()),
            "no space for chunk {coord:?}"
        );
        self.publish_rows(change, rows, stats)?;
        Ok(true)
    }
}
