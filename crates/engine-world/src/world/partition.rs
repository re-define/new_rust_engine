//! Streaming ownership and commit barriers. Spatial blocks remain accessible to render extraction.
use super::*;
mod build;

#[derive(Default)]
pub(super) struct WorldPartition {
    pub(super) blueprints: HashMap<IVec3, ChunkSource>,
    // Authored slot -> live actor promoted out of its original layer.
    pub(super) promoted: HashMap<IVec3, HashMap<(bool, usize), EntityId>>,
    stream_index: crate::streaming::StreamIndex,
    stream_queue: StreamQueue,
    building: Option<build::Build>,
    other_origins: Vec<DVec3>,
}
impl World {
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
    pub fn simulation_active(&self, pos: DVec3, primary: DVec3, was_active: bool) -> bool {
        std::iter::once(primary)
            .chain(self.simulation_origins().iter().copied())
            .any(|origin| self.config.simulation_active(pos, origin, was_active))
    }
    /// Recycle the entities in this spatial chunk and return all
    /// its 64 KiB `BlockId`s directly back to `WorldMemoryArena`'s free-list with zero heap fragmentation.
    pub fn unload_chunk(&mut self, coord: IVec3) {
        self.partition.stream_index.reset(coord);
        self.retire_blocks(coord, false);
        self.cancel_build(coord);
        self.partition.stream_queue.cancel(coord);
    }

    fn retire_blocks(&mut self, coord: IVec3, authored_only: bool) {
        let Some(mut chunk) = self.spatial.chunks.remove(&coord) else {
            return;
        };
        self.components.retire_cell(coord, &mut self.registry);
        chunk.blocks.retain(|&bid| {
            if authored_only && self.spatial.arena.header(bid).archetype_id != AUTHORED {
                return true;
            }
            let count = self.spatial.arena.header(bid).count as usize;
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
        self.retire_blocks(coord, true);
    }

    pub fn blueprints(&self) -> &HashMap<IVec3, ChunkSource> {
        &self.partition.blueprints
    }

    /// Synchronous for initial placement, deterministic captures and explicit teleports.
    pub fn update_streaming(&mut self, position: DVec3) -> Result<StreamingStats> {
        self.stream_sync(StreamSources::camera(position))
    }

    pub fn stream_sync(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(sources, false, DVec3::ZERO)
    }

    pub fn stream_frame(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(sources, true, DVec3::ZERO)
    }

    /// Prefer the front of the proxy ring without evicting content on camera turns.
    pub fn stream_frame_facing(
        &mut self,
        sources: StreamSources,
        direction: DVec3,
        frame_id: u64,
    ) -> Result<StreamingStats> {
        self.partition.stream_queue.frame = frame_id;
        self.stream(sources, true, direction.normalize_or_zero())
    }

    fn toggle_simulation(&mut self, coord: IVec3, desired: ChunkResidency) {
        let chunk = self
            .spatial
            .chunks
            .get_mut(&coord)
            .expect("resident detail layer");
        chunk.residency = desired;
        let active = desired == ChunkResidency::ActiveSim;
        for &bid in &chunk.blocks {
            if self.spatial.arena.header(bid).archetype_id != AUTHORED {
                continue;
            }
            let bytes = self.spatial.arena.block_bytes_mut(bid);
            for (&id, &tags) in block_soa::ids(bytes).iter().zip(block_soa::tags(bytes)) {
                self.components
                    .set_active(&mut self.registry.locations[id.index as usize], active);
                if tags.contains(EntityTags::PHYSICS_CAPABLE)
                    && tags.contains(EntityTags::PHYSICS_ACTIVE) != active
                {
                    if active {
                        self.activity.entered_active_physics.push(id)
                    } else {
                        self.activity.exited_active_physics.push(id)
                    }
                }
            }
            for tags in block_soa::tags_mut(bytes) {
                apply_residency_tags(tags, active);
            }
        }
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
            let was_active = loc.sim_active;
            let pos = self.chunk_origin(loc.chunk_coord)
                + block_soa::transforms(bytes)[i].pos().as_dvec3();
            let active = self.simulation_active(pos, origin, was_active);
            let mut next = tags;
            apply_residency_tags(&mut next, active);
            if tags != next || loc.sim_active != active {
                changed.push((id, next, active));
            }
        }
        for (id, tags, active) in changed {
            self.components
                .set_active(&mut self.registry.locations[id.index as usize], active);
            self.set_tags(id, tags);
        }
    }

    fn spawn_count(&self, coord: IVec3, detail: bool, rows: usize) -> usize {
        let moved = self.partition.promoted.get(&coord).map_or(0, |slots| {
            slots
                .iter()
                .filter(|&(&(layer, index), &id)| {
                    layer == detail && index < rows && self.is_alive(id)
                })
                .count()
        });
        rows - moved
    }

    fn has_room(&self, coord: IVec3, rows: usize) -> bool {
        let reclaim = self.spatial.chunks.get(&coord).map_or(0, |chunk| {
            chunk
                .blocks
                .iter()
                .filter(|&&bid| self.spatial.arena.header(bid).archetype_id == AUTHORED)
                .count()
        });
        rows.div_ceil(BLOCK_ENTITY_CAPACITY)
            <= self.spatial.arena.free_blocks_count() as usize + reclaim
    }

    fn cancel_build(&mut self, coord: IVec3) {
        if self
            .partition
            .building
            .as_ref()
            .is_some_and(|b| b.coord == coord)
        {
            self.partition.building.take().unwrap().cancel(self);
        }
    }

    fn prepare_row(
        &self,
        coord: IVec3,
        desired: ChunkResidency,
        index: usize,
        d: &mut EntitySpawnDesc,
    ) -> bool {
        let detail = desired >= ChunkResidency::LoadedDormant;
        if self
            .partition
            .promoted
            .get(&coord)
            .and_then(|slots| slots.get(&(detail, index)))
            .is_some_and(|&id| self.is_alive(id))
        {
            return false;
        }
        d.tags.insert(EntityTags::SPATIALLY_LOADED);
        if desired == ChunkResidency::ProxyOnly {
            d.tags.insert(EntityTags::HLOD_PROXY);
        }
        apply_residency_tags(&mut d.tags, desired == ChunkResidency::ActiveSim);
        true
    }

    // Only small cells are committed directly during an asynchronous frame.
    // A synchronous load deliberately bypasses frame budgets.
    fn commit_layer(
        &mut self,
        coord: IVec3,
        desired: ChunkResidency,
        stats: &mut StreamingStats,
        budget: Option<std::time::Instant>,
    ) -> Result<bool> {
        let detail = desired >= ChunkResidency::LoadedDormant;
        let rows = if let Some(start) = budget {
            let staging = self
                .partition
                .building
                .as_ref()
                .is_some_and(|b| b.coord == coord);
            if !staging {
                let Some(total) = self.partition.stream_queue.ready(coord) else {
                    return Ok(false);
                };
                let len = self.spawn_count(coord, detail, total);
                if !self.has_room(coord, len) {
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
                        Some(build::Build::new(self, coord, desired, rows, len, receipt)?);
                } else {
                    self.publish_rows(coord, desired, rows, stats)?;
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
            self.partition.blueprints[&coord].read(coord, detail)?
        };
        anyhow::ensure!(
            self.has_room(coord, self.spawn_count(coord, detail, rows.len())),
            "no space for chunk {coord:?}"
        );
        self.publish_rows(coord, desired, rows, stats)?;
        Ok(true)
    }

    fn publish_rows(
        &mut self,
        coord: IVec3,
        desired: ChunkResidency,
        rows: Vec<EntitySpawnDesc>,
        stats: &mut StreamingStats,
    ) -> Result<()> {
        self.retire_blocks(coord, true);
        self.ensure_chunk(coord, desired).residency = desired;
        for (index, mut d) in rows.into_iter().enumerate() {
            if !self.prepare_row(coord, desired, index, &mut d) {
                continue;
            }
            let phys = d.tags.contains(EntityTags::PHYSICS_ACTIVE);
            let id = self.spawn_inner(d, Some(coord))?;
            self.registry.locations[id.index as usize].source_row = index as u32;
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
        budgeted: bool,
        forward: DVec3,
    ) -> Result<StreamingStats> {
        use ChunkResidency::*;
        // A physics result can move an authored row in the same frame that
        // streaming retires its source cell. Transfer ownership first.
        let mut stats = StreamingStats {
            migrations_this_frame: self.migrate_dirty()?,
            ..Default::default()
        };
        self.update_promoted(sources.simulation);
        self.partition.stream_queue.drain();
        let mut cfg = self.config;
        cfg.proxy_radius_m = cfg.proxy_horizon(sources);
        stats.proxy_horizon_m = cfg.proxy_radius_m;
        let size = f64::from(cfg.chunk_size_m);
        let mut changes = Vec::new();
        stats.unloaded_blueprints = self.partition.stream_index.unloaded();
        self.partition.stream_index.visit(
            &cfg,
            sources,
            &self.partition.other_origins,
            |index, coord, current| {
                let center = DVec3::new(
                    (coord.x as f64 + 0.5) * size,
                    0.,
                    (coord.z as f64 + 0.5) * size,
                );
                let (desired, distance) =
                    sources.target_with(center, current, &cfg, &self.partition.other_origins);
                let toggle = current >= LoadedDormant && desired >= LoadedDormant;
                if current != desired {
                    let priority = if desired == ProxyOnly && current == Unloaded {
                        // Downward views naturally reduce the horizontal bias to zero.
                        let delta = center - sources.view;
                        let alignment = DVec3::new(delta.x, 0., delta.z)
                            .normalize_or_zero()
                            .dot(forward);
                        distance * (1. - 0.65 * alignment)
                    } else {
                        distance
                    };
                    changes.push((coord, current, desired, priority, toggle, index));
                }
            },
        );
        if let Some(b) = &self.partition.building
            && (!budgeted
                || !changes.iter().any(|c| c.0 == b.coord && c.2 == b.desired)
                || self.spawn_count(b.coord, b.desired >= LoadedDormant, b.total) != b.count)
        {
            self.cancel_build(b.coord);
        }
        if budgeted {
            // Make space, then prioritize active simulation and near full-detail cells.
            changes.sort_by(|a, b| {
                let rank = |state| match state {
                    Unloaded => 0,
                    ActiveSim => 1,
                    LoadedDormant => 2,
                    ProxyOnly => 3,
                };
                rank(a.2).cmp(&rank(b.2)).then_with(|| a.3.total_cmp(&b.3))
            });
            for &(coord, _, desired, _, toggle, _) in &changes {
                if !toggle
                    && desired != Unloaded
                    && self
                        .partition
                        .building
                        .as_ref()
                        .is_none_or(|b| b.coord != coord)
                {
                    self.partition.stream_queue.request(
                        coord,
                        desired,
                        &self.partition.blueprints[&coord],
                        cfg.io_workers,
                    )?;
                }
            }
        } else if changes.iter().any(|c| c.2 == Unloaded) {
            // A synchronous teleport may need every block from the previous area.
            changes.sort_by_key(|c| c.2 != Unloaded);
        }

        self.partition.stream_queue.discard_unrequested();
        let start = std::time::Instant::now();
        let mut committed = 0;
        stats.deferred_transitions = changes.len() as u32;
        for (coord, current, desired, _, toggle, index) in changes {
            if budgeted
                && (committed > 0 || stats.committed_entities > 0)
                && (committed >= cfg.max_transitions_per_frame
                    || start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms)
            {
                break;
            }
            if desired == Unloaded {
                self.retire_blocks(coord, true);
                stats.chunks_unloaded_this_frame += 1;
            } else if toggle {
                self.toggle_simulation(coord, desired);
            } else {
                if !self.commit_layer(coord, desired, &mut stats, budgeted.then_some(start))? {
                    continue;
                }
                stats.prepared_chunks += u32::from(budgeted);
                if desired > current {
                    stats.chunks_loaded_this_frame += 1;
                } else {
                    stats.chunks_unloaded_this_frame += 1;
                }
            }
            self.partition.stream_index.set(index, desired);
            stats.unloaded_blueprints += u32::from(desired == Unloaded);
            stats.unloaded_blueprints -= u32::from(current == Unloaded);
            stats.deferred_transitions -= 1;
            committed += 1;
        }

        // Gather stats
        for chunk in self.spatial.chunks.values() {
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
        self.last_streaming_stats = stats;
        Ok(stats)
    }
}
