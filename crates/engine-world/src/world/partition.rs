//! Streaming ownership and commit barriers. Spatial blocks remain accessible to render extraction.
use super::*;

#[derive(Default)]
pub(super) struct WorldPartition {
    pub(super) blueprints: HashMap<IVec3, ChunkSource>,
    // Authored slot -> live actor promoted out of its original layer.
    pub(super) promoted: HashMap<IVec3, HashMap<(bool, usize), EntityId>>,
    stream_index: crate::streaming::StreamIndex,
    stream_queue: StreamQueue,
    other_origins: Vec<DVec3>,
}
impl World {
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
        self.partition.stream_queue.cancel(coord);
    }

    fn retire_blocks(&mut self, coord: IVec3, authored_only: bool) {
        let Some(mut chunk) = self.spatial.chunks.remove(&coord) else {
            return;
        };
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
        self.stream(sources, false)
    }

    pub fn stream_frame(&mut self, sources: StreamSources) -> Result<StreamingStats> {
        self.stream(sources, true)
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
            let was_active = tags.intersects(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
            let pos = self.chunk_origin(loc.chunk_coord)
                + block_soa::transforms(bytes)[i].pos().as_dvec3();
            let active = self.simulation_active(pos, origin, was_active);
            let mut next = tags;
            apply_residency_tags(&mut next, active);
            if tags != next {
                changed.push((id, next));
            }
        }
        for (id, tags) in changed {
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

    fn stream(&mut self, sources: StreamSources, budgeted: bool) -> Result<StreamingStats> {
        use ChunkResidency::*;
        // A physics result can move an authored row in the same frame that
        // streaming retires its source cell. Transfer ownership first.
        let mut stats = StreamingStats {
            migrations_this_frame: self.migrate_dirty()?,
            ..Default::default()
        };
        self.update_promoted(sources.simulation);
        self.partition.stream_queue.drain();
        let cfg = self.config;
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
                    changes.push((coord, current, desired, distance, toggle, index));
                }
            },
        );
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
                if !toggle && desired != Unloaded {
                    self.partition.stream_queue.request(
                        coord,
                        desired >= LoadedDormant,
                        &self.partition.blueprints[&coord],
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
                && committed > 0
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
                let detail = desired >= LoadedDormant;
                let rows = if budgeted {
                    let Some(len) = self.partition.stream_queue.ready(coord) else {
                        continue;
                    };
                    let len = self.spawn_count(coord, detail, len);
                    // A single large cell may consume a whole frame to avoid starvation.
                    if (committed > 0
                        && stats.committed_entities as usize + len > cfg.max_spawns_per_frame)
                        || !self.has_room(coord, len)
                    {
                        continue;
                    }
                    stats.prepared_chunks += 1;
                    self.partition.stream_queue.take(coord)?
                } else {
                    let rows = self.partition.blueprints[&coord].read(coord, detail)?;
                    anyhow::ensure!(
                        self.has_room(coord, self.spawn_count(coord, detail, rows.len())),
                        "no space for chunk {coord:?}"
                    );
                    rows
                };
                // All data and arena capacity are guaranteed before retiring the old proxy.
                self.retire_blocks(coord, true);
                self.ensure_chunk(coord, desired).residency = desired;
                for (index, mut d) in rows.into_iter().enumerate() {
                    if self
                        .partition
                        .promoted
                        .get(&coord)
                        .and_then(|m| m.get(&(detail, index)))
                        .is_some_and(|&id| self.is_alive(id))
                    {
                        continue;
                    }
                    stats.committed_entities += 1;
                    d.tags.insert(EntityTags::SPATIALLY_LOADED);
                    if desired == ProxyOnly {
                        d.tags.insert(EntityTags::HLOD_PROXY);
                    }
                    apply_residency_tags(&mut d.tags, desired == ActiveSim);
                    let phys = d.tags.contains(EntityTags::PHYSICS_ACTIVE);
                    let id = self.spawn_inner(d, Some(coord))?;
                    self.registry.locations[id.index as usize].source_row = index as u32;
                    if phys {
                        self.activity.entered_active_physics.push(id);
                    }
                }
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
        stats.total_entities = self.activity.entity_count;
        self.last_streaming_stats = stats;
        Ok(stats)
    }
}
