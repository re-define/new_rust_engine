//! Streaming ownership and commit barriers. Spatial blocks remain accessible to render extraction.
use super::*;
mod build;
use crate::streaming::{CellCounts, CellRows, StreamView, Transition};

impl CellCounts {
    fn blocks(self) -> usize {
        self.overlay.div_ceil(BLOCK_ENTITY_CAPACITY) + self.shared.div_ceil(BLOCK_ENTITY_CAPACITY)
    }
    // Original indices are stable within a layer, including after actor promotions.
    fn slot(self, state: ChunkResidency, i: usize) -> (Layer, usize) {
        if i < self.overlay {
            (Layer::overlay(state), i)
        } else {
            (Layer::Shared, i - self.overlay)
        }
    }
    // Physical rows are dense and exclude actors that already left the cell.
    fn location(self, i: usize) -> (usize, usize) {
        if i < self.overlay {
            (i / BLOCK_ENTITY_CAPACITY, i % BLOCK_ENTITY_CAPACITY)
        } else {
            let j = i - self.overlay;
            (
                self.overlay.div_ceil(BLOCK_ENTITY_CAPACITY) + j / BLOCK_ENTITY_CAPACITY,
                j % BLOCK_ENTITY_CAPACITY,
            )
        }
    }
}
#[derive(Clone, Copy)]
enum Retire {
    All,
    Authored,
    Overlay,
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
}
impl World {
    pub fn install_representations(&mut self, index: crate::RepresentationIndex) {
        self.partition.representations = Some(index);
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
    /// Extra simulation volumes in the same coordinate system. View/prefetch stay independent.
    pub fn set_simulation_origins(&mut self, origins: &[DVec3]) -> Result<()> {
        anyhow::ensure!(
            origins.iter().all(|p| p.is_finite()),
            "non-finite simulation origin"
        );
        self.partition.other_origins.clear();
        self.partition.other_origins.extend_from_slice(origins);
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
        Ok(())
    }
    pub fn activity_at(&self, pos: DVec3, primary: DVec3, was: SystemActivity) -> SystemActivity {
        self.config
            .ranges()
            .at_position(pos, primary, self.simulation_origins(), was)
    }
    /// Recycle the entities in this spatial chunk and return all
    /// its 64 KiB `BlockId`s directly back to `WorldMemoryArena`'s free-list with zero heap fragmentation.
    pub fn unload_chunk(&mut self, coord: IVec3) {
        self.partition.stream_index.reset(coord);
        self.retire_blocks(coord, Retire::All);
        self.fast_geo.unmount_primary_for_chunk(coord);
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
    }

    fn retire_blocks(&mut self, coord: IVec3, scope: Retire) {
        if !matches!(scope, Retire::Overlay) {
            self.fast_geo.unmount_primary_for_chunk(coord);
        }
        let Some(mut chunk) = self.spatial.chunks.remove(&coord) else {
            return;
        };
        let retain_shared = matches!(scope, Retire::Overlay)
            && chunk
                .blocks
                .iter()
                .any(|&bid| self.spatial.arena.header(bid).archetype_id == SHARED);
        if !retain_shared {
            self.components.retire_cell(coord, &mut self.registry);
        }
        chunk.blocks.retain(|&bid| {
            let header = self.spatial.arena.header(bid);
            if matches!(scope, Retire::Overlay) && header.archetype_id == SHARED {
                return true;
            }
            if !matches!(scope, Retire::All) && !matches!(header.archetype_id, AUTHORED | SHARED) {
                return true;
            }
            let count = header.count as usize;
            for i in 0..count {
                let bytes = self.spatial.arena.block_bytes(bid);
                let (id, tags) = (block_soa::ids(bytes)[i], block_soa::tags(bytes)[i]);
                self.retire_entity(id, tags);
            }
            self.spatial.arena.free_block(bid);
            false
        });
        if !chunk.blocks.is_empty() {
            chunk.residency = ChunkResidency::Unloaded;
            chunk.activity = SystemActivity::NONE;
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
        if self.partition.blueprints.insert(coord, source).is_none() {
            self.partition.stream_index.add(coord);
        } else {
            self.partition.stream_index.reset(coord);
        }
        self.retire_blocks(coord, Retire::Authored);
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

    /// Finish all reads and transitions now. As in stream_frame_view, only
    /// None signals a cut. Consecutive offline samples retain their horizon
    /// and representation hysteresis even when the IO itself is blocking.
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

    /// dt is elapsed view time in seconds. A cut clears retention immediately.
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
    /// View 0 acts as the primary camera; secondary views are evaluated as high-priority
    /// weighted `StreamingSource` anchors for this frame without losing previously registered anchors.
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
                activates_simulation: true,
            });
        }
        let result = self.stream(primary_src, budget_frame, primary_view, dt);
        self.partition.extra_sources.truncate(saved_len);
        result
    }

    fn set_residency(&mut self, change: Transition) {
        let chunk = self.ensure_chunk(change.coord, change.desired);
        chunk.residency = change.desired;
        chunk.activity = change.activity;
        let activity = change.activity;
        let chunk = &self.spatial.chunks[&change.coord];
        for &bid in &chunk.blocks {
            let owner = self.spatial.arena.header(bid).archetype_id;
            if !matches!(owner, AUTHORED | SHARED) {
                continue;
            }
            let bytes = self.spatial.arena.block_metadata_mut(bid);
            let (ids, tags_col) = block_soa::ids_and_tags_mut(bytes);
            for (&id, tags) in ids.iter().zip(tags_col.iter_mut()) {
                self.components
                    .set_active(&mut self.registry.locations[id.index as usize], activity);
                let had_physics = tags.contains(EntityTags::PHYSICS_ACTIVE);
                activity.apply(tags);
                let has_physics = tags.contains(EntityTags::PHYSICS_ACTIVE);
                if had_physics != has_physics {
                    if has_physics {
                        self.activity.entered_active_physics.push(id)
                    } else {
                        self.activity.exited_active_physics.push(id)
                    }
                }
            }
        }
    }

    fn replace_overlay(&mut self, change: Transition) {
        self.retire_blocks(change.coord, Retire::Overlay);
        self.set_residency(change);
    }

    // After migration the source cell can no longer drive physics or animation.
    // Visit just these actors, without touching the static population.
    fn update_promoted(&mut self, origin: DVec3) {
        let mut changed = Vec::new();
        for (id, _) in self.query::<PromotedActor>() {
            let loc = self.registry.locations[id.index as usize];
            let bytes = self.spatial.arena.block_bytes(loc.block_id);
            let i = loc.row_index as usize;
            let tags = block_soa::tags(bytes)[i];
            let pos = self.chunk_origin(loc.chunk_coord)
                + block_soa::transforms(bytes)[i].pos().as_dvec3();
            let activity = self.activity_at(pos, origin, loc.activity);
            let mut next = tags;
            activity.apply(&mut next);
            if tags != next || loc.activity != activity {
                changed.push((id, activity));
            }
        }
        for (id, activity) in changed {
            self.set_entity_activity(id, activity);
        }
    }

    fn spawn_count(&self, coord: IVec3, desired: ChunkResidency, total: CellCounts) -> CellCounts {
        let mut count = total;
        let overlay_layer = Layer::overlay(desired);
        let promoted = self.partition.promoted.get(&coord);
        if let Some(slots) = promoted {
            for (&(layer, index), &id) in slots {
                if self.is_alive(id) {
                    if layer == Layer::Shared && index < total.shared {
                        count.shared -= 1
                    }
                    if layer == overlay_layer && index < total.overlay {
                        count.overlay -= 1
                    }
                }
            }
        }
        if let Some(delta) = self.persistence.chunk_delta(coord) {
            for &key in &delta.destroyed_slots {
                let idx = key.index as usize;
                let layer = match key.layer {
                    crate::AuthoredLayerKind::Proxy => Layer::Proxy,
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
                if layer == overlay_layer && idx < total.overlay {
                    count.overlay = count.overlay.saturating_sub(1);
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
                .filter(|&&bid| self.spatial.arena.header(bid).archetype_id == AUTHORED)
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

    fn prepare_row(
        &self,
        coord: IVec3,
        activity: SystemActivity,
        slot: (Layer, usize),
        d: &mut EntitySpawnDesc,
    ) -> bool {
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
        if slot.0 == Layer::Proxy {
            d.tags.insert(EntityTags::PROXY_LAYER);
        }
        activity.apply(&mut d.tags);
        true
    }

    // Only small cells are committed directly during an asynchronous frame.
    // A synchronous load deliberately bypasses frame budgets.
    fn commit_layer(
        &mut self,
        change: Transition,
        stats: &mut StreamingStats,
        budget: Option<std::time::Instant>,
    ) -> Result<bool> {
        let Transition { coord, desired, .. } = change;
        let detail = desired >= ChunkResidency::LoadedDormant;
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
                let count = self.spawn_count(coord, desired, total);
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
            if !building.step(self, stats, start) {
                self.partition.building = Some(building);
                return Ok(false);
            }
            building.publish(self);
            return Ok(true);
        } else {
            self.partition.blueprints[&coord].read_on(coord, detail, change.cold(), None)?
        };
        anyhow::ensure!(
            self.has_room(
                coord,
                self.spawn_count(coord, desired, rows.counts()).blocks()
            ),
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
        self.replace_overlay(change);
        if let Some(page) = rows.fast_geo.take() {
            self.fast_geo.mount(page);
        }
        let total = rows.counts();
        for (index, mut d) in rows.into_rows().into_iter().enumerate() {
            let slot = total.slot(desired, index);
            if !self.prepare_row(coord, change.activity, slot, &mut d) {
                continue;
            }
            let phys = d.tags.contains(EntityTags::PHYSICS_ACTIVE);
            let id = self.spawn_inner(d, Some((coord, slot.0)))?;
            let loc = &mut self.registry.locations[id.index as usize];
            loc.source_row = slot.1 as u32;
            loc.source_layer = slot.0.kind() as u8;
            if phys {
                self.activity.entered_active_physics.push(id);
            }
            stats.committed_entities += 1;
        }
        Ok(())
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
        self.update_promoted(sources.simulation);
        self.partition.stream_queue.drain();
        let cfg = self.config;
        let plan = cfg.plan(sources, view);
        stats.proxy_horizon_m = plan.proxy_horizon();
        if let Some(index) = &mut self.partition.representations {
            index.resolve(&plan, dt);
        }
        let mut changes = std::mem::take(&mut self.partition.changes);
        changes.clear();
        stats.unloaded_blueprints = self.partition.stream_index.unloaded();
        self.partition.stream_index.visit(
            &plan,
            dt,
            &self.partition.other_origins,
            &self.partition.extra_sources,
            |change| changes.push(change),
        );
        if let Some(b) = &self.partition.building
            && (!budgeted
                || !changes.iter().any(|c| {
                    c.coord == b.change.coord
                        && c.desired == b.change.desired
                        && c.activity == b.change.activity
                })
                || self.spawn_count(b.change.coord, b.change.desired, b.total) != b.count)
        {
            self.cancel_build(b.change.coord);
        }
        if budgeted {
            let pressure =
                (self.spatial.arena.free_blocks_count() as usize) < cfg.max_transitions_per_frame;
            changes.sort_unstable_by(|a, b| {
                let release = |c: &Transition| pressure && c.desired == Unloaded;
                release(b)
                    .cmp(&release(a))
                    .then_with(|| b.priority.cmp(&a.priority))
                    .then_with(|| a.distance.total_cmp(&b.distance))
                    .then_with(|| a.index.cmp(&b.index))
            });
            for &change in &changes {
                if change.desired == Unloaded || change.toggle() {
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
            // A synchronous teleport may need every block from the previous area.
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
                self.set_residency(change);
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
                } else {
                    stats.chunks_unloaded_this_frame += 1;
                }
            }
            self.partition
                .stream_index
                .set(index, desired, change.activity);
            stats.unloaded_blueprints += u32::from(desired == Unloaded);
            stats.unloaded_blueprints -= u32::from(current == Unloaded);
            stats.deferred_transitions -= 1;
            committed += 1;
            committed_flags[ci] = true;
        }

        // Slow-streaming health detection & optional collision-critical blocking guard.
        if budgeted {
            let active_r = f64::from(cfg.ranges().max_enter().max(cfg.active_radius_m));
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
                if committed_flags[ci]
                    || change.desired != ActiveSim
                    || change.current >= LoadedDormant
                {
                    continue;
                }
                let mut dist = cell_edge_dist(change.coord, sources.simulation);
                for &src in &self.partition.extra_sources {
                    if src.activates_simulation && src.priority <= 64 {
                        dist = dist.min(cell_edge_dist(change.coord, src.position));
                    }
                }
                if dist <= block_r {
                    stats.slow_streaming_state = crate::SlowStreamingState::Blocking;
                    if cfg.slow_streaming.block_on_collision_miss {
                        self.cancel_build(change.coord);
                        self.partition.stream_queue.cancel(change.coord);
                        if self.commit_layer(change, &mut stats, None).is_ok() {
                            self.partition.stream_index.set(
                                change.index,
                                change.desired,
                                change.activity,
                            );
                            stats.unloaded_blueprints -= u32::from(change.current == Unloaded);
                            stats.deferred_transitions =
                                stats.deferred_transitions.saturating_sub(1);
                            stats.chunks_loaded_this_frame += 1;
                            stats.blocking_flushes += 1;
                        }
                    }
                } else if dist <= warn_r {
                    stats.slow_streaming_state = stats
                        .slow_streaming_state
                        .max(crate::SlowStreamingState::Warning);
                }
            }
        }

        self.partition.changes = changes;
        // Gather stats
        for chunk in self.spatial.chunks.values() {
            stats.physics_chunks += u32::from(chunk.activity.physics);
            stats.animation_chunks += u32::from(chunk.activity.animation);
            stats.mover_chunks += u32::from(chunk.activity.mover);
            stats.ai_chunks += u32::from(chunk.activity.ai);
            match chunk.residency {
                ChunkResidency::ActiveSim => stats.active_chunks += 1,
                ChunkResidency::LoadedDormant => stats.dormant_chunks += 1,
                ChunkResidency::ProxyOnly => stats.proxy_chunks += 1,
                ChunkResidency::Unloaded => {}
            }
        }
        stats.pending_builds = u32::from(self.partition.building.is_some());
        stats.pending_reads = self.partition.stream_queue.waiting() as u32;
        stats.total_entities = self.activity.entity_count;
        stats.fast_geo_pages = self.fast_geo.page_count() as u32;
        stats.fast_geo_instances = self.fast_geo.instance_count() as u32;
        stats.fast_geo_colliders = self.fast_geo.collider_count() as u32;
        self.last_streaming_stats = stats;
        Ok(stats)
    }
}
