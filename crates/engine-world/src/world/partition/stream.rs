//! Main per-frame 3-state streaming loop, row publishing, slow-streaming guard, and HLOD handoff.

use super::*;

impl World {
    pub(super) fn publish_rows(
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
            self.mount_fast_geo_page(page);
        }
        let total = rows.counts();
        let mut entered_ids = Vec::new();
        for (index, mut d) in rows.into_rows().into_iter().enumerate() {
            let slot = total.slot(index);
            if !self.prepare_row(coord, slot, &mut d) {
                continue;
            }
            let id = self.spawn_inner(d, Some((coord, slot.0)))?;
            let loc = &mut self.registry.locations[id.index as usize];
            loc.set_source(slot.1 as u32, slot.0.kind() as u8);
            if desired == ChunkResidency::Activated {
                entered_ids.push(id);
            }
            stats.committed_entities += 1;
        }
        let runtime_descs: Vec<EntitySpawnDesc> = self
            .persistence
            .chunk_delta(coord)
            .map(|delta| {
                delta
                    .runtime_entities
                    .iter()
                    .map(|rt| rt.desc.clone())
                    .collect()
            })
            .unwrap_or_default();
        for (rt_idx, mut d) in runtime_descs.into_iter().enumerate() {
            d.tags.insert(EntityTags::SPATIALLY_LOADED);
            d.tags
                .remove(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE);
            let id = self.spawn_inner(d, Some((coord, Layer::Detail)))?;
            let loc = &mut self.registry.locations[id.index as usize];
            loc.set_source(rt_idx as u32, RUNTIME_PERSISTED_SOURCE_LAYER);
            if desired == ChunkResidency::Activated {
                entered_ids.push(id);
            }
            stats.committed_entities += 1;
        }
        if !entered_ids.is_empty() {
            self.emit_residency_batch(&entered_ids, true);
        } else if desired == ChunkResidency::Activated {
            self.events.residency_epoch = self.events.residency_epoch.wrapping_add(1);
        }
        Ok(())
    }

    pub(super) fn collect_resident_stats(&self, stats: &mut StreamingStats) {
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

    pub(super) fn stream(
        &mut self,
        sources: StreamSources,
        budget_frame: Option<u64>,
        view: StreamView,
        dt: Option<f32>,
        transient_sources: &[crate::StreamingSource],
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
        let mut stats = StreamingStats {
            migrations_this_frame: self.migrate_dirty()?,
            ..Default::default()
        };
        self.partition.stream_queue.drain();

        let config_tick = self
            .resource_ticks::<StreamingConfig>()
            .map_or(0, |t| t.changed);
        if config_tick != self.partition.last_config_tick {
            if let Some(&res_cfg) = self.resource::<StreamingConfig>() {
                res_cfg.validate()?;
                let cell_changed = (res_cfg.chunk_size_m - self.config.chunk_size_m).abs() > 1e-6
                    || res_cfg.chunk_height_m != self.config.chunk_height_m;
                self.config = res_cfg;
                if cell_changed {
                    self.partition
                        .configure_cell_grid(res_cfg.chunk_size_m, res_cfg.chunk_height_m);
                }
            }
            self.partition.last_config_tick = config_tick;
        }
        let origins_tick = self
            .resource_ticks::<SimulationOrigins>()
            .map_or(0, |t| t.changed);
        let sources_tick = self
            .resource_ticks::<StreamingSources>()
            .map_or(0, |t| t.changed);
        let cfg = self.config;
        let plan = cfg.plan(sources, view);
        stats.hlod_horizon_m = plan.hlod_horizon();

        let rep_version = self
            .partition
            .representations
            .as_ref()
            .map_or(0, |r| r.residency_version());
        let hash_epoch = self.partition.structural_epoch
            ^ rep_version.rotate_left(13)
            ^ config_tick.rotate_left(23)
            ^ origins_tick.rotate_left(37)
            ^ sources_tick.rotate_left(49);
        let pose_hash = plan.quantized_hash(
            self.simulation_origins(),
            self.streaming_sources(),
            transient_sources,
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

        let active_sources: Vec<crate::StreamingSource> = if transient_sources.is_empty() {
            self.streaming_sources().to_vec()
        } else {
            let base = self.streaming_sources();
            let mut combined = Vec::with_capacity(base.len() + transient_sources.len());
            combined.extend_from_slice(base);
            combined.extend_from_slice(transient_sources);
            combined
        };
        let active_origins: Vec<DVec3> = self.simulation_origins().to_vec();

        let mut changes = std::mem::take(&mut self.partition.changes);
        changes.clear();
        self.partition
            .stream_index
            .visit(&plan, dt, &active_origins, &active_sources, |change| {
                changes.push(change)
            });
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
                self.toggle_residency(coord, desired);
            } else {
                if !change.needs_rows(&self.partition.blueprints[&coord]) {
                    let rt_count = self.spawn_count(coord, CellCounts::default());
                    if !self.has_room(coord, rt_count.blocks()) {
                        if budgeted {
                            continue;
                        }
                        anyhow::bail!("no space for chunk {coord:?}");
                    }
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

        if budgeted {
            self.check_slow_streaming(
                cfg,
                sources,
                &active_sources,
                &changes,
                &committed_flags,
                &mut stats,
            );
        }

        self.resolve_hlod_representations(cfg, &plan, dt);

        self.partition.changes = changes;
        self.partition.last_stream_hash = Some(pose_hash);
        self.partition.last_deferred = stats.deferred_transitions;
        self.collect_resident_stats(&mut stats);
        self.last_streaming_stats = stats;
        Ok(stats)
    }

    fn check_slow_streaming(
        &mut self,
        cfg: StreamingConfig,
        sources: StreamSources,
        active_sources: &[crate::StreamingSource],
        changes: &[Transition],
        committed_flags: &[bool],
        stats: &mut StreamingStats,
    ) {
        use ChunkResidency::Activated;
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
            if committed_flags[ci] || change.desired != Activated || change.current == Activated {
                continue;
            }
            let mut dist = cell_edge_dist(change.coord, sources.authority);
            for &src in active_sources {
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
                        stats.deferred_transitions = stats.deferred_transitions.saturating_sub(1);
                        stats.blocking_flushes += 1;
                    } else {
                        self.cancel_build(change.coord);
                        self.partition.stream_queue.cancel(change.coord);
                        if self.commit_layer(change, stats, None).is_ok() {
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

    fn resolve_hlod_representations(
        &mut self,
        cfg: StreamingConfig,
        plan: &crate::streaming::StreamPlan,
        dt: Option<f32>,
    ) {
        if self.partition.representations.is_none() {
            return;
        }
        let mut unready = std::mem::take(&mut self.partition.unready_scratch);
        unready.clear();
        for &coord in self.partition.blueprints.keys() {
            if self
                .spatial
                .chunks
                .get(&coord)
                .is_none_or(|c| c.residency != ChunkResidency::Activated)
            {
                unready.push((coord.y, coord.z, coord.x));
            }
        }
        unready.sort_unstable();
        if let Some(index) = &mut self.partition.representations {
            let cell_size = cfg.chunk_size_m;
            let cell_height = cfg.chunk_height_m;
            index.resolve_with_cells(plan, dt, |bmin, bmax| {
                if unready.is_empty() {
                    return false;
                }
                let cmin = crate::streaming::chunk_coord_3d(bmin, cell_size, cell_height);
                let cmax = crate::streaming::chunk_coord_3d(bmax, cell_size, cell_height);
                if cmin.x > cmax.x || cmin.y > cmax.y || cmin.z > cmax.z {
                    return false;
                }
                let layer_span = (cmax.y - cmin.y + 1) as usize;
                let row_span = (cmax.z - cmin.z + 1) as usize;
                if layer_span.saturating_mul(row_span) <= 8 {
                    for cy in cmin.y..=cmax.y {
                        for cz in cmin.z..=cmax.z {
                            let pos = unready
                                .partition_point(|&(y, z, x)| (y, z, x) < (cy, cz, cmin.x));
                            if let Some(&(y, z, x)) = unready.get(pos)
                                && y == cy
                                && z == cz
                                && x <= cmax.x
                            {
                                return true;
                            }
                        }
                    }
                    false
                } else {
                    let start = unready.partition_point(|&(y, _, _)| y < cmin.y);
                    for &(y, z, x) in &unready[start..] {
                        if y > cmax.y {
                            break;
                        }
                        if z >= cmin.z && z <= cmax.z && x >= cmin.x && x <= cmax.x {
                            return true;
                        }
                    }
                    false
                }
            });
        }
        self.partition.unready_scratch = unready;
    }
}
