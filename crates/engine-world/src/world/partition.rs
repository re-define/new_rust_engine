//! UE 5.10 / 6.0-aligned 3-state World Partition streaming (`Unloaded / Loaded / Activated`).
//!
//! Spatial cells exclusively manage residency, async I/O staging, zero-I/O warm transitions,
//! `FastGeoPage` mounting, and HLOD distant representation selection. Simulation module
//! activation (Physics, UAF, Mover, AI) is completely decoupled from `World::stream`.

use super::*;
mod actors;
mod build;
mod stream;
mod timing;
use crate::streaming::{CellCounts, CellRows, Transition};

type LayerRows = std::iter::Enumerate<std::vec::IntoIter<EntitySpawnDesc>>;

// Preserve per-layer slot indices while sharing the input buffers between the
// synchronous and staged publishers. Runtime rows share detail blocks.
struct SourceRows {
    detail: LayerRows,
    runtime: std::ops::Range<usize>,
    shared: LayerRows,
}

impl SourceRows {
    fn new(rows: CellRows, coord: IVec3, delta: Option<&crate::ChunkDelta>) -> Result<Self> {
        // Validate the overlay before acquiring blocks or retiring a published
        // layer. Neither publisher may leak a persistent row into a spatial cell.
        if let Some(delta) = delta {
            delta.validate_for_streaming(coord)?;
        }
        Ok(Self {
            detail: rows.detail.into_iter().enumerate(),
            runtime: 0..delta.map_or(0, |d| d.runtime_entities.len()),
            shared: rows.shared.into_iter().enumerate(),
        })
    }

    fn remaining(&self) -> usize {
        self.detail.len() + self.runtime.len() + self.shared.len()
    }

    // Clone just the descriptor consumed by this step. The save owns the
    // remaining names and gameplay state even across a multi-frame build.
    fn next(
        &mut self,
        delta: Option<&crate::ChunkDelta>,
    ) -> Option<((Layer, usize), EntitySpawnDesc)> {
        self.detail
            .next()
            .map(|(i, d)| ((Layer::Detail, i), d))
            .or_else(|| {
                self.runtime.next().map(|i| {
                    let row = &delta.expect("validated runtime range").runtime_entities[i];
                    ((Layer::Runtime, i), row.desc.clone())
                })
            })
            .or_else(|| self.shared.next().map(|(i, d)| ((Layer::Shared, i), d)))
    }
}

impl CellCounts {
    fn blocks(self) -> usize {
        self.detail.div_ceil(BLOCK_ENTITY_CAPACITY) + self.shared.div_ceil(BLOCK_ENTITY_CAPACITY)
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
    // Authored or runtime-delta slot -> live actor promoted out of its original layer.
    pub(super) promoted: HashMap<IVec3, HashMap<(Layer, usize), EntityId>>,
    stream_index: crate::streaming::StreamIndex,
    stream_queue: StreamQueue,
    ready_history: timing::ReadyHistory,
    changes: Vec<Transition>,
    actors: actors::ActorStreaming,
    frame_sources: Vec<crate::StreamingSource>,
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
    pub(super) fn reset_saved_build(&mut self, store: &crate::WorldPersistenceStore) {
        if let Some(build) = &self.partition.building {
            let coord = build.change.coord;
            if self.persistence.dormant.slots(coord) != store.dormant.slots(coord) {
                self.cancel_build(coord);
            }
        }
    }

    /// Replacing the directory invalidates the meaning of every page ID.
    pub(crate) fn install_static_scene(
        &mut self,
        mut scene: crate::static_scene::StaticScene,
        mut index: crate::RepresentationIndex,
    ) -> Result<()> {
        scene.bind_index(&mut index)?;
        self.insert_resource(scene);
        self.partition.representations = Some(index);
        self.partition.bump_structural_epoch();
        Ok(())
    }

    /// Install or retune an index against the current immutable directory.
    /// Preserve CPU residency and force demand resolution even if frame counters repeat.
    pub fn install_representations(&mut self, mut index: crate::RepresentationIndex) -> Result<()> {
        if let Some(scene) = self.resource_mut::<crate::static_scene::StaticScene>() {
            scene.bind_index(&mut index)?;
            if let Some(previous) = self.partition.representations.as_mut() {
                index.adopt_gpu_feedback(previous);
            }
        }
        self.partition.representations = Some(index);
        self.partition.bump_structural_epoch();
        Ok(())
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
        if self
            .resource::<SimulationOrigins>()
            .is_some_and(|res| res.0 == origins)
        {
            return Ok(());
        }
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
        if self
            .resource::<StreamingSources>()
            .is_some_and(|res| res.0 == sources)
        {
            return Ok(());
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
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
        self.partition.bump_structural_epoch();
    }

    fn retire_blocks(&mut self, coord: IVec3, scope: Retire) {
        self.unmount_fast_geo_page(coord, 0);
        let Some(chunk) = self.spatial.chunks.get(&coord) else {
            return;
        };
        // Hooks may inspect neighbors and enqueue cascades. Read the old chunk as
        // one snapshot and execute deferred mutations only after page retirement.
        let tick = self.components.changes.advance();
        let blocks = chunk.blocks.iter().filter_map(|&bid| {
            let owner = self.spatial.arena.header(bid).archetype_id;
            let authored = matches!(owner, AUTHORED | SHARED);
            if !authored && matches!(scope, Retire::Authored) {
                return None;
            }
            Some((
                authored,
                block_soa::ids(self.spatial.arena.block_bytes(bid)),
            ))
        });
        let mut queue = self.events.take_hook_buffer();
        self.collect_cell_remove_hooks(coord, blocks, tick, &mut queue);
        self.begin_structural_scope();
        self.events.enqueue_hooks(queue);
        let mut chunk = self.spatial.take_chunk(coord);
        let was_activated = chunk.residency == ChunkResidency::Activated;
        chunk.staged_fast_geo = None;
        chunk.has_moved_rows = false;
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
        self.spatial.retire_chunk(chunk);
        self.end_structural_scope();
    }

    pub fn register_chunk_blueprint(&mut self, bp: ChunkBlueprint) {
        self.register_source(bp.coord, ChunkSource::from_memory(bp));
    }

    pub fn register_chunk_file(
        &mut self,
        coord: IVec3,
        file: std::path::PathBuf,
        info: Option<crate::CellFileInfo>,
    ) -> Result<()> {
        self.register_source(coord, ChunkSource::from_file(file, info)?);
        Ok(())
    }

    fn register_source(&mut self, coord: IVec3, source: ChunkSource) {
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
        // Removal hooks inspect the outgoing generation. Their deferred
        // commands run only after the replacement and its indices agree.
        self.begin_structural_scope();
        self.retire_blocks(coord, Retire::Authored);
        let bounds = source.content_bounds();
        if self.partition.blueprints.insert(coord, source).is_none() {
            self.partition.stream_index.add(coord, bounds);
        } else {
            self.persistence.replace_source(coord);
            self.partition.promoted.remove(&coord);
            self.persistence.dormant.detach_source(coord);
            self.partition.stream_index.reset(coord);
            self.partition.stream_index.update_bounds(coord, bounds);
        }
        self.partition.bump_structural_epoch();
        self.end_structural_scope();
    }

    pub fn blueprints(&self) -> &HashMap<IVec3, ChunkSource> {
        &self.partition.blueprints
    }

    pub(super) fn begin_cell_publish(
        &mut self,
        coord: IVec3,
        desired: ChunkResidency,
        fast_geo: Option<std::sync::Arc<crate::FastGeoPage>>,
    ) -> u32 {
        self.retire_blocks(coord, Retire::Authored);
        let slot = {
            let (_, chunk) = self.spatial.set_residency(coord, desired);
            chunk.staged_fast_geo = fast_geo.clone();
            chunk.slot_id
        };
        if desired == ChunkResidency::Activated
            && let Some(page) = fast_geo
        {
            self.mount_fast_geo_page(page);
        }
        slot
    }

    /// Zero-I/O toggle between `Loaded` (staged hidden) and `Activated` (live in world).
    /// No respawn. Residency hooks and revoking active simulation masks still touch each authored row.
    fn toggle_residency(&mut self, coord: IVec3, desired: ChunkResidency) {
        let (prev, chunk) = self.spatial.set_residency(coord, desired);
        if prev == desired {
            return;
        }
        let activated = desired == ChunkResidency::Activated;
        if activated {
            if let Some(page) = chunk.staged_fast_geo.clone() {
                self.mount_fast_geo_page(page);
            }
        } else {
            self.unmount_fast_geo_page(coord, 0);
            for &bid in &self.spatial.chunks[&coord].blocks {
                if !matches!(
                    self.spatial.arena.header(bid).archetype_id,
                    AUTHORED | SHARED
                ) {
                    continue;
                }
                let bytes = self.spatial.arena.block_metadata_mut(bid);
                let (ids, tags) = block_soa::ids_and_tags_mut(bytes);
                let registry = &mut self.registry;
                let components = &mut self.components;
                self.messages
                    .send_batch(ids.iter().zip(tags).filter_map(|(&entity, tags)| {
                        let loc = &mut registry.locations[entity.index as usize];
                        if loc.activity().any() {
                            components.set_active(loc, SystemActivity::NONE);
                        }
                        let active = tags.contains(EntityTags::PHYSICS_ACTIVE);
                        tags.remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
                        active.then_some(crate::PhysicsActivityEvent {
                            entity,
                            active: false,
                        })
                    }));
            }
        }
        self.notify_residency(coord, activated);
    }

    fn notify_residency(&mut self, coord: IVec3, activated: bool) {
        let arena = &self.spatial.arena;
        let ids = self.spatial.chunks[&coord]
            .blocks
            .iter()
            .filter(|&&bid| matches!(arena.header(bid).archetype_id, AUTHORED | SHARED))
            .flat_map(|&bid| block_soa::ids(arena.block_bytes(bid)).iter().copied());
        self.events
            .emit_residency_batch(&mut self.messages, ids, activated);
    }

    fn spawn_count(&self, coord: IVec3, total: CellCounts) -> CellCounts {
        let mut count = total;
        let promoted = self.partition.promoted.get(&coord);
        let delta = self.persistence.chunk_delta(coord);
        let runtime_len = delta.map_or(0, |d| d.runtime_entities.len());
        count.detail += runtime_len;
        let dormant = self.persistence.dormant.slots(coord);
        let live_slots = promoted
            .into_iter()
            .flat_map(|s| s.iter())
            .filter_map(|(&key, &id)| self.is_alive(id).then_some(key));
        let dormant_slots = dormant.into_iter().flat_map(|s| s.keys().copied());
        for (layer, index) in live_slots.chain(dormant_slots) {
            if layer == Layer::Shared && index < total.shared {
                count.shared -= 1;
            }
            if (layer == Layer::Detail && index < total.detail)
                || (layer == Layer::Runtime && index < runtime_len)
            {
                count.detail -= 1;
            }
        }
        if let Some(delta) = delta {
            for &key in &delta.destroyed_slots {
                let idx = key.index as usize;
                let layer = Layer::from_source(key.layer as u8);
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

    fn authored_rows(&self, coord: IVec3) -> u32 {
        self.spatial.chunks.get(&coord).map_or(0, |chunk| {
            chunk
                .blocks
                .iter()
                .filter_map(|&block| {
                    let header = self.spatial.arena.header(block);
                    matches!(header.archetype_id, AUTHORED | SHARED)
                        .then_some(u32::from(header.count))
                })
                .sum()
        })
    }

    /// Atomic layer work has a separate soft cap from hidden preparation.
    /// Always admit one oversized layer, so even a one-row budget converges.
    fn allows_layer(&self, stats: &StreamingStats, rows: usize) -> bool {
        let charged = stats.published_entities as usize
            + stats.retired_entities as usize
            + stats.toggled_entities as usize;
        rows == 0
            || charged == 0
            || rows <= self.config.max_spawns_per_frame.saturating_sub(charged)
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

    fn prepare_row(
        &self,
        coord: IVec3,
        slot: (Layer, usize),
        delta: Option<&crate::ChunkDelta>,
        d: &mut EntitySpawnDesc,
    ) -> bool {
        if self
            .persistence
            .dormant
            .slots(coord)
            .is_some_and(|s| s.contains_key(&slot))
            || self
                .partition
                .promoted
                .get(&coord)
                .and_then(|slots| slots.get(&slot))
                .is_some_and(|&id| self.is_alive(id))
        {
            return false;
        }
        if let Some(delta) = delta
            && let Some(layer) = crate::AuthoredLayerKind::from_u8(slot.0 as u8)
        {
            let key = crate::AuthoredSlotKey {
                layer,
                index: slot.1 as u32,
            };
            if delta.destroyed_slots.contains(&key) {
                return false;
            }
            if let Some(saved) = delta.mutated_slots.get(&key) {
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
        let stage = std::time::Instant::now();
        let staging = self
            .partition
            .building
            .as_ref()
            .is_some_and(|b| b.change.coord == coord);
        if !staging {
            if budget.is_none() {
                let pending = self.partition.stream_queue.finish_pending(coord)?;
                let (rows, receipt) = match pending {
                    Some((rows, receipt)) => (rows, Some(receipt)),
                    None => (
                        self.partition.blueprints[&coord].read_on(coord, None)?,
                        None,
                    ),
                };
                anyhow::ensure!(
                    self.has_room(coord, self.spawn_count(coord, rows.counts()).blocks()),
                    "no space for chunk {coord:?}"
                );
                self.publish_rows(change, rows, stats)?;
                if let Some(receipt) = receipt {
                    receipt.finish("CellPublished", self.partition.stream_queue.frame);
                }
                return Ok(true);
            }
            let Some((total, payload_bytes)) = self.partition.stream_queue.ready(coord) else {
                return Ok(false);
            };
            let count = self.spawn_count(coord, total);
            let len = count.total();
            let large = len > self.config.max_spawns_per_frame.min(256);
            if !self.has_room(coord, count.blocks())
                || large && self.partition.building.is_some()
                || !large
                    && (stats.committed_entities as usize + len > self.config.max_spawns_per_frame
                        || !self.allows_layer(stats, len))
            {
                return Ok(false);
            }
            let (rows, receipt) = self
                .partition
                .stream_queue
                .finish_pending(coord)?
                .expect("ready cell");
            if !large {
                self.publish_rows(change, rows, stats)?;
                receipt.finish("CellPublished", self.partition.stream_queue.frame);
                if change.desired == ChunkResidency::Activated {
                    self.partition.ready_history.published(receipt.frame);
                }
                return Ok(true);
            }
            self.partition.building = Some(build::Build::new(
                self,
                change,
                rows,
                count,
                payload_bytes,
                receipt,
            )?);
        }
        let mut building = self.partition.building.take().unwrap();
        building.change.desired = change.desired;
        let before = stats.staged_entities;
        let ready = building.step(self, stats, budget);
        stats.stage_ms += stage.elapsed().as_secs_f32() * 1000.;
        if !ready
            || budget.is_some_and(|start| {
                !self.allows_layer(stats, building.row_count())
                    || (stats.staged_entities != before
                        && start.elapsed().as_secs_f32() * 1000. >= self.config.commit_budget_ms)
            })
        {
            if budget.is_none() {
                building.cancel(self);
                anyhow::bail!("no space to publish chunk {coord:?}");
            }
            self.partition.building = Some(building);
            return Ok(false);
        }
        let requested = building.requested_frame();
        let count = building.row_count();
        let start = std::time::Instant::now();
        building.publish(self);
        stats.publish_ms += start.elapsed().as_secs_f32() * 1000.;
        stats.published_entities += count as u32;
        if budget.is_some() && change.desired == ChunkResidency::Activated {
            self.partition.ready_history.published(requested);
        }
        Ok(true)
    }
}
