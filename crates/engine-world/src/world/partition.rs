//! UE 5.10 / 6.0-aligned 3-state World Partition streaming (`Unloaded / Loaded / Activated`).
//!
//! Spatial cells exclusively manage residency, async I/O staging, O(1) activation toggles,
//! `FastGeoPage` mounting, and HLOD distant representation selection. Simulation module
//! activation (Physics, UAF, Mover, AI) is completely decoupled from `World::stream`.

use super::*;
mod build;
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
    representations: Option<crate::RepresentationIndex>,
    building: Option<build::Build>,
    other_origins: Vec<DVec3>,
    extra_sources: Vec<crate::StreamingSource>,
    last_stream_hash: Option<u64>,
    policy_epoch: u64,
    last_deferred: u32,
}

impl WorldPartition {
    pub(super) fn configure_cell_size(&mut self, chunk_size_m: f32) {
        self.stream_index.configure_cell_size(chunk_size_m);
    }

    fn invalidate_hash(&mut self) {
        self.policy_epoch = self.policy_epoch.wrapping_add(1);
        self.last_stream_hash = None;
    }
}

impl World {
    pub fn install_representations(&mut self, index: crate::RepresentationIndex) {
        self.partition.representations = Some(index);
        self.partition.invalidate_hash();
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
    pub fn set_simulation_origins(&mut self, origins: &[DVec3]) -> Result<()> {
        anyhow::ensure!(
            origins.iter().all(|p| p.is_finite()),
            "non-finite streaming anchor origin"
        );
        self.partition.other_origins.clear();
        self.partition.other_origins.extend_from_slice(origins);
        self.partition.invalidate_hash();
        Ok(())
    }
    pub fn simulation_origins(&self) -> &[DVec3] {
        &self.partition.other_origins
    }
    /// Register weighted streaming anchors (split-screen players, portals, cinematic targets).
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
        self.partition.extra_sources.clear();
        self.partition.extra_sources.extend_from_slice(sources);
        self.partition.invalidate_hash();
        Ok(())
    }
    pub fn streaming_sources(&self) -> &[crate::StreamingSource] {
        &self.partition.extra_sources
    }
    /// Override slow-streaming warning / collision-blocking policy at runtime.
    pub fn set_slow_streaming_policy(&mut self, policy: crate::SlowStreamingPolicy) -> Result<()> {
        let mut next = self.config;
        next.slow_streaming = policy;
        next.validate()?;
        self.config = next;
        self.partition.invalidate_hash();
        Ok(())
    }

    /// Recycle the entities in this spatial chunk and return all
    /// its 64 KiB `BlockId`s directly back to `WorldMemoryArena`'s free-list with zero heap fragmentation.
    pub fn unload_chunk(&mut self, coord: IVec3) {
        self.partition.stream_index.reset(coord);
        self.retire_blocks(coord, Retire::All);
        self.fast_geo.unmount_primary_for_chunk(coord);
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
        self.partition.invalidate_hash();
    }

    fn retire_blocks(&mut self, coord: IVec3, scope: Retire) {
        self.fast_geo.unmount_primary_for_chunk(coord);
        let Some(mut chunk) = self.spatial.chunks.remove(&coord) else {
            return;
        };
        let was_activated = chunk.residency == ChunkResidency::Activated;
        chunk.staged_fast_geo = None;
        self.components.retire_cell(coord, &mut self.registry);
        let mut exited_any = false;
        chunk.blocks.retain(|&bid| {
            let header = self.spatial.arena.header(bid);
            let is_authored = matches!(header.archetype_id, AUTHORED | SHARED);
            if !matches!(scope, Retire::All) && !is_authored {
                return true;
            }
            let count = header.count as usize;
            for i in 0..count {
                let bytes = self.spatial.arena.block_bytes(bid);
                let (id, tags) = (block_soa::ids(bytes)[i], block_soa::tags(bytes)[i]);
                if was_activated || !is_authored {
                    self.activity.residency_exited.push(id);
                    exited_any = true;
                }
                self.retire_entity(id, tags);
            }
            self.spatial.arena.free_block(bid);
            false
        });
        if exited_any {
            self.activity.residency_epoch = self.activity.residency_epoch.wrapping_add(1);
        }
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
        self.partition.invalidate_hash();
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
        self.stream(sources, None, view, dt)
    }

    pub fn stream_frame(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(
            sources,
            Some(self.partition.stream_queue.frame),
            StreamView::default(),
            None,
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
        self.stream(sources, Some(frame_id), view, dt)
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
        let saved_len = self.partition.extra_sources.len();
        for &(src, _) in views.iter().skip(1) {
            self.partition.extra_sources.push(crate::StreamingSource {
                position: src.view,
                forward: (src.predicted - src.view).normalize_or_zero(),
                priority: 16,
                radius_override_m: 0.0,
                sector_half_angle_rad: std::f32::consts::PI,
                target_state: ChunkResidency::Activated,
            });
        }
        let result = self.stream(primary_src, budget_frame, primary_view, dt);
        self.partition.extra_sources.truncate(saved_len);
        result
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
                self.fast_geo.mount(page);
            }
            let chunk = &self.spatial.chunks[&coord];
            for &bid in &chunk.blocks {
                let owner = self.spatial.arena.header(bid).archetype_id;
                if !matches!(owner, AUTHORED | SHARED) {
                    continue;
                }
                let bytes = self.spatial.arena.block_bytes(bid);
                self.activity
                    .residency_entered
                    .extend_from_slice(block_soa::ids(bytes));
            }
            self.activity.residency_epoch = self.activity.residency_epoch.wrapping_add(1);
        } else if desired == ChunkResidency::Loaded {
            self.fast_geo.unmount_primary_for_chunk(coord);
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
                        self.activity.exited_active_physics.push(id);
                    }
                    tags.remove(EntityTags::UAF_ACTIVE);
                    self.activity.residency_exited.push(id);
                }
            }
            self.activity.residency_epoch = self.activity.residency_epoch.wrapping_add(1);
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
                    crate::AuthoredLayerKind::Proxy => continue,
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
            .remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE | EntityTags::PROXY_LAYER);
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

    fn publish_rows(
        &mut self,
        change: Transition,
        mut rows: CellRows,
        stats: &mut StreamingStats,
    ) -> Result<()> {
        let Transition { coord, desired, .. } = change;
        self.retire_blocks(coord, Retire::Authored);
        let fast_geo = rows.fast_geo.take();
        {
            let chunk = self.ensure_chunk(coord, desired);
            chunk.residency = desired;
            chunk.staged_fast_geo = fast_geo.clone();
        }
        if desired == ChunkResidency::Activated
            && let Some(page) = fast_geo
        {
            self.fast_geo.mount(page);
        }
        let total = rows.counts();
        let mut entered = false;
        for (index, mut d) in rows.into_rows().into_iter().enumerate() {
            let slot = total.slot(index);
            if !self.prepare_row(coord, slot, &mut d) {
                continue;
            }
            let id = self.spawn_inner(d, Some((coord, slot.0)))?;
            let loc = &mut self.registry.locations[id.index as usize];
            loc.source_row = slot.1 as u32;
            loc.source_layer = slot.0.kind() as u8;
            if desired == ChunkResidency::Activated {
                self.activity.residency_entered.push(id);
                entered = true;
            }
            stats.committed_entities += 1;
        }
        if entered || desired == ChunkResidency::Activated {
            self.activity.residency_epoch = self.activity.residency_epoch.wrapping_add(1);
        }
        Ok(())
    }

    fn collect_resident_stats(&self, stats: &mut StreamingStats) {
        stats.activated_chunks = 0;
        stats.loaded_chunks = 0;
        for chunk in self.spatial.chunks.values() {
            match chunk.residency {
                ChunkResidency::Activated => stats.activated_chunks += 1,
                ChunkResidency::Loaded => stats.loaded_chunks += 1,
                ChunkResidency::Unloaded => {}
            }
        }
        stats.unloaded_blueprints = self.partition.stream_index.unloaded();
        stats.pending_builds = u32::from(self.partition.building.is_some());
        stats.pending_reads = self.partition.stream_queue.waiting() as u32;
        stats.total_entities = self.activity.entity_count;
        stats.fast_geo_pages = self.fast_geo.page_count() as u32;
        stats.fast_geo_instances = self.fast_geo.instance_count() as u32;
        stats.fast_geo_colliders = self.fast_geo.collider_count() as u32;
        stats.fast_geo_clusters = self.fast_geo_cluster_count() as u32;
        if let Some(index) = &self.partition.representations {
            stats.hlod_visible_pages = index.selection.stats.aggregates;
            stats.hlod_prewarm_pages = index.selection.stats.prewarm;
            stats.hlod_warmup_held = index.selection.stats.warmup_held;
        }
    }

    fn stream(
        &mut self,
        sources: StreamSources,
        budget_frame: Option<u64>,
        view: StreamView,
        dt: Option<f32>,
    ) -> Result<StreamingStats> {
        use ChunkResidency::*;
        anyhow::ensure!(
            dt.is_none_or(|s| s.is_finite() && s >= 0.),
            "invalid view delta"
        );
        if let Some(frame) = budget_frame {
            self.partition.stream_queue.frame = frame;
        }
        let budgeted = budget_frame.is_some();
        // A physics result can move an authored row in the same frame that
        // streaming retires its source cell. Transfer ownership first.
        let mut stats = StreamingStats {
            migrations_this_frame: self.migrate_dirty()?,
            ..Default::default()
        };
        self.partition.stream_queue.drain();
        let cfg = self.config;
        let plan = cfg.plan(sources, view);
        stats.hlod_horizon_m = plan.hlod_horizon();

        // UE `UWorldPartitionStreamingPolicy::ComputeUpdateStreamingHash` quantized pose skip:
        // when the camera/sources stay inside their 4 m / 10 deg quantization buckets with no
        // pending I/O, staged builds, deferred transitions, retention timers, or HLOD warmup,
        // skip the grid scan in O(1).
        let rep_version = self
            .partition
            .representations
            .as_ref()
            .map_or(0, |r| r.residency_version());
        let hash_epoch = self.partition.policy_epoch ^ rep_version.rotate_left(17);
        let pose_hash = plan.quantized_hash(
            &self.partition.other_origins,
            &self.partition.extra_sources,
            hash_epoch,
        );
        let hlod_needs_tick = self
            .partition
            .representations
            .as_ref()
            .is_some_and(|r| r.needs_tick());
        let can_skip = budgeted
            && dt.is_some()
            && self.partition.last_stream_hash == Some(pose_hash)
            && self.partition.last_deferred == 0
            && !self.partition.stream_queue.has_pending()
            && self.partition.building.is_none()
            && !self.partition.stream_index.has_active_retention()
            && !hlod_needs_tick;
        if can_skip {
            stats.skipped_updates = 1;
            self.collect_resident_stats(&mut stats);
            self.last_streaming_stats = stats;
            return Ok(stats);
        }

        let mut changes = std::mem::take(&mut self.partition.changes);
        changes.clear();
        self.partition.stream_index.visit(
            &plan,
            dt,
            &self.partition.other_origins,
            &self.partition.extra_sources,
            |change| changes.push(change),
        );
        if let Some((b_coord, b_total, b_count)) = self
            .partition
            .building
            .as_ref()
            .map(|b| (b.change.coord, b.total, b.count))
        {
            let matching = changes
                .iter()
                .find(|c| c.coord == b_coord && c.desired >= Loaded)
                .copied();
            if !budgeted || matching.is_none() || self.spawn_count(b_coord, b_total) != b_count {
                self.cancel_build(b_coord);
            } else if let Some(m) = matching {
                // Loaded and Activated stage identical rows; retarget seamlessly without discarding!
                self.partition.building.as_mut().unwrap().change.desired = m.desired;
            }
        }
        if budgeted {
            let pressure =
                (self.spatial.arena.free_blocks_count() as usize) < cfg.max_transitions_per_frame;
            changes.sort_unstable_by(|a, b| {
                let release = |c: &Transition| pressure && c.desired == Unloaded;
                release(b)
                    .cmp(&release(a))
                    .then_with(|| b.priority.cmp(&a.priority))
                    .then_with(|| a.sort_priority.total_cmp(&b.sort_priority))
                    .then_with(|| a.distance.total_cmp(&b.distance))
                    .then_with(|| a.index.cmp(&b.index))
            });
            for &change in &changes {
                if !change.cold() {
                    continue;
                }
                let source = &self.partition.blueprints[&change.coord];
                if change.needs_rows(source)
                    && self
                        .partition
                        .building
                        .as_ref()
                        .is_none_or(|b| b.change.coord != change.coord)
                {
                    self.partition
                        .stream_queue
                        .request(change, source, cfg.io_workers)?;
                }
            }
        } else if changes.iter().any(|c| c.desired == Unloaded) {
            // A synchronous teleport frees old blocks before allocating destination blocks.
            changes.sort_by_key(|c| c.desired != Unloaded);
        }
        self.partition.stream_queue.discard_unrequested();
        let start = std::time::Instant::now();
        let mut committed = 0;
        let mut committed_flags = vec![false; changes.len()];
        stats.deferred_transitions = changes.len() as u32;
        for (ci, &change) in changes.iter().enumerate() {
            let Transition {
                coord,
                current,
                desired,
                index,
                ..
            } = change;
            if budgeted
                && (committed > 0 || stats.committed_entities > 0)
                && (committed >= cfg.max_transitions_per_frame
                    || start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms)
            {
                break;
            }
            if desired == Unloaded {
                self.retire_blocks(coord, Retire::Authored);
                stats.chunks_unloaded_this_frame += 1;
            } else if change.toggle() {
                // O(1) Loaded <-> Activated flip without I/O or entity respawn.
                self.toggle_residency(coord, desired);
            } else {
                if !change.needs_rows(&self.partition.blueprints[&coord]) {
                    self.publish_rows(change, CellRows::default(), &mut stats)?;
                } else {
                    if !self.commit_layer(change, &mut stats, budgeted.then_some(start))? {
                        continue;
                    }
                    stats.prepared_chunks += u32::from(budgeted);
                }
                if desired > current {
                    stats.chunks_loaded_this_frame += 1;
                }
            }
            self.partition.stream_index.set(index, desired);
            stats.deferred_transitions -= 1;
            committed += 1;
            committed_flags[ci] = true;
        }

        // Slow-streaming health detection & optional collision-critical blocking guard
        // (UE `SlowStreamingRatio = 0.25 / 0.50` relative to `loading_range_m`).
        if budgeted {
            let active_r = f64::from(cfg.loading_range_m);
            let warn_r = active_r * f64::from(cfg.slow_streaming.warning_ratio);
            let block_r = active_r * f64::from(cfg.slow_streaming.block_ratio);
            let size = f64::from(cfg.chunk_size_m);
            let half = glam::DVec2::splat(0.5 * size);
            let cell_edge_dist = |coord: IVec3, pos: DVec3| -> f64 {
                let center = (glam::DVec2::new(f64::from(coord.x), f64::from(coord.z))
                    + glam::DVec2::splat(0.5))
                    * size;
                let delta = center - glam::DVec2::new(pos.x, pos.z);
                (delta.abs() - half).max(glam::DVec2::ZERO).length()
            };

            for (ci, &change) in changes.iter().enumerate() {
                if committed_flags[ci] || change.desired != Activated || change.current == Activated
                {
                    continue;
                }
                let mut dist = cell_edge_dist(change.coord, sources.authority);
                for &src in &self.partition.extra_sources {
                    if src.target_state == Activated && src.priority <= 64 {
                        dist = dist.min(cell_edge_dist(change.coord, src.position));
                    }
                }
                if dist <= block_r {
                    stats.slow_streaming_state = crate::SlowStreamingState::Blocking;
                    if cfg.slow_streaming.block_on_collision_miss {
                        if change.toggle() {
                            self.toggle_residency(change.coord, Activated);
                            self.partition.stream_index.set(change.index, Activated);
                            stats.deferred_transitions =
                                stats.deferred_transitions.saturating_sub(1);
                            stats.blocking_flushes += 1;
                        } else {
                            self.cancel_build(change.coord);
                            self.partition.stream_queue.cancel(change.coord);
                            if self.commit_layer(change, &mut stats, None).is_ok() {
                                self.partition
                                    .stream_index
                                    .set(change.index, change.desired);
                                stats.deferred_transitions =
                                    stats.deferred_transitions.saturating_sub(1);
                                stats.chunks_loaded_this_frame += 1;
                                stats.blocking_flushes += 1;
                            }
                        }
                    }
                } else if dist <= warn_r {
                    stats.slow_streaming_state = stats
                        .slow_streaming_state
                        .max(crate::SlowStreamingState::Warning);
                }
            }
        }

        // Resolve HLOD representations AFTER cell transitions complete so newly Activated
        // 128 m cells immediately hand off cleanly while unready cells keep HLOD visible.
        if let Some(index) = &mut self.partition.representations {
            let blueprints = &self.partition.blueprints;
            let chunks = &self.spatial.chunks;
            let cell_size = cfg.chunk_size_m;
            index.resolve_with_cells(&plan, dt, |bmin, bmax| {
                if blueprints.is_empty() {
                    return false;
                }
                let cmin = crate::streaming::chunk_coord(bmin, cell_size);
                let cmax = crate::streaming::chunk_coord(bmax, cell_size);
                for cz in cmin.z..=cmax.z {
                    for cx in cmin.x..=cmax.x {
                        let coord = IVec3::new(cx, 0, cz);
                        if blueprints.contains_key(&coord)
                            && chunks
                                .get(&coord)
                                .is_none_or(|c| c.residency != ChunkResidency::Activated)
                        {
                            return true;
                        }
                    }
                }
                false
            });
        }

        self.partition.changes = changes;
        self.partition.last_stream_hash = Some(pose_hash);
        self.partition.last_deferred = stats.deferred_transitions;
        self.collect_resident_stats(&mut stats);
        self.last_streaming_stats = stats;
        Ok(stats)
    }
}
