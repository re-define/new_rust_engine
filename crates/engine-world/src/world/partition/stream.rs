//! Main per-frame 3-state streaming loop, row publishing, slow-streaming guard, and HLOD handoff.

use super::*;
use crate::streaming::StreamView;

impl World {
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
        self.stream(primary_src, budget_frame, primary_view, dt, &views[1..])
    }

    pub(super) fn publish_rows(
        &mut self,
        change: Transition,
        mut rows: CellRows,
        stats: &mut StreamingStats,
    ) -> Result<()> {
        let Transition { coord, desired, .. } = change;
        let start = std::time::Instant::now();
        let before = stats.committed_entities;
        let fast_geo = rows.fast_geo.take();
        let snapshot = self.persistence.snapshot_delta(coord);
        let delta = snapshot.as_deref();
        let mut source = SourceRows::new(rows, coord, delta)?;
        self.begin_cell_publish(coord, desired, fast_geo);
        while let Some((slot, mut d)) = source.next(delta) {
            if !self.prepare_row(coord, slot, delta, &mut d) {
                continue;
            }
            let id = self.spawn_inner(d, SpawnOwner::Streamed(coord, slot.0))?;
            let loc = &mut self.registry.locations[id.index as usize];
            loc.set_source(slot.1 as u32, slot.0 as u8);
            stats.committed_entities += 1;
        }
        if desired == ChunkResidency::Activated {
            self.notify_residency(coord, true);
        }
        stats.publish_ms += start.elapsed().as_secs_f32() * 1000.;
        stats.published_entities += stats.committed_entities - before;
        Ok(())
    }

    pub(super) fn collect_resident_stats(&self, stats: &mut StreamingStats) {
        stats.dormant_entities = self.persistence.dormant_count() as u32;
        stats.activated_chunks = self.spatial.counts.activated;
        stats.loaded_chunks = self.spatial.counts.loaded;
        stats.unloaded_blueprints = self.partition.stream_index.unloaded();
        stats.pending_builds = u32::from(self.partition.building.is_some());
        self.partition.stream_queue.collect_stats(stats);
        if let Some(build) = &self.partition.building {
            stats.ready_bytes += build.payload_bytes;
        }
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

    fn sync_config_resource(&mut self) -> Result<u64> {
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
        Ok(config_tick)
    }

    pub(super) fn stream(
        &mut self,
        sources: StreamSources,
        budget_frame: Option<u64>,
        view: StreamView,
        dt: Option<f32>,
        secondary: &[(StreamSources, StreamView)],
    ) -> Result<StreamingStats> {
        anyhow::ensure!(
            dt.is_none_or(|s| s.is_finite() && s >= 0.),
            "invalid view delta"
        );
        self.partition.ready_history.begin(budget_frame, dt);
        if let Some(frame) = budget_frame {
            self.partition.stream_queue.frame = frame;
        }
        let budgeted = budget_frame.is_some();
        let mut stats = StreamingStats::default();
        self.partition.stream_queue.drain();

        let config_tick = self.sync_config_resource()?;
        let origins_tick = self
            .resource_ticks::<SimulationOrigins>()
            .map_or(0, |t| t.changed);
        let sources_tick = self
            .resource_ticks::<StreamingSources>()
            .map_or(0, |t| t.changed);
        let cfg = self.config;
        let mut plan = cfg.plan(sources, view);
        plan.extend_views(secondary);
        stats.migrations_this_frame = self.migrate_for_stream(&plan, &mut stats, budgeted)?;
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
            && !self.partition.actors.retaining
            && !hlod_needs_tick;
        if can_skip {
            stats.skipped_updates = 1;
            self.collect_resident_stats(&mut stats);
            self.last_streaming_stats = stats;
            return Ok(stats);
        }

        // Transitions can retire the old view before a later read fails.
        // Only a completed pass may publish a reusable view hash below.
        self.partition.last_stream_hash = None;
        let mut active_sources = std::mem::take(&mut self.partition.frame_sources);
        active_sources.clear();
        active_sources.extend_from_slice(self.streaming_sources());
        let active_origins = self
            .resources
            .resource::<SimulationOrigins>()
            .map_or(&[][..], |origins| origins.0.as_slice());
        let mut changes = std::mem::take(&mut self.partition.changes);
        changes.clear();
        self.partition
            .stream_index
            .visit(&plan, dt, active_origins, &active_sources, |change| {
                changes.push(change)
            });
        self.plan_actors(&plan, dt, &active_sources, &mut changes);
        self.prepare_transitions(&mut changes, budgeted)?;
        self.apply_transitions(&changes, budgeted, &mut stats)?;
        if budgeted && stats.deferred_transitions > 0 {
            self.check_slow_streaming(cfg, &plan, &active_sources, &changes, &mut stats)?;
        }
        self.partition.frame_sources = active_sources;
        self.resolve_hlod_representations(cfg, &plan, dt);

        self.partition.changes = changes;
        self.partition.last_stream_hash = Some(pose_hash);
        self.partition.last_deferred = stats.deferred_transitions;
        self.collect_resident_stats(&mut stats);
        self.last_streaming_stats = stats;
        Ok(stats)
    }

    fn prepare_transitions(&mut self, changes: &mut [Transition], budgeted: bool) -> Result<()> {
        use ChunkResidency::*;
        let cfg = self.config;
        if let Some(build) = &self.partition.building {
            let coord = build.change.coord;
            let requested = changes
                .iter()
                .any(|c| c.index.is_some() && c.coord == coord && c.desired >= Loaded);
            if !requested || !build.can_resume(self) {
                self.cancel_build(coord);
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
                    .then_with(|| a.index.is_none().cmp(&b.index.is_none()))
                    .then_with(|| a.index.cmp(&b.index))
                    .then_with(|| {
                        (a.coord.z, a.coord.x, a.coord.y).cmp(&(b.coord.z, b.coord.x, b.coord.y))
                    })
            });
            let staging_bytes = self
                .partition
                .building
                .as_ref()
                .map_or(0, |b| b.payload_bytes);
            for &change in changes.iter() {
                if !change.cold() {
                    continue;
                }
                let source = &self.partition.blueprints[&change.coord];
                if self.needs_payload(change)
                    && self
                        .partition
                        .building
                        .as_ref()
                        .is_none_or(|b| b.change.coord != change.coord)
                {
                    self.partition.stream_queue.request(
                        change,
                        source,
                        cfg.io_workers,
                        staging_bytes,
                    )?;
                }
            }
        } else {
            changes.sort_by_key(|c| {
                (
                    c.desired != Unloaded,
                    c.index.is_none(),
                    c.coord.z,
                    c.coord.x,
                    c.coord.y,
                )
            });
            for change in changes.iter().filter(|c| c.cold()) {
                self.partition.stream_queue.keep(change.coord);
            }
        }
        self.partition.stream_queue.discard_unrequested();
        Ok(())
    }

    fn apply_transitions(
        &mut self,
        changes: &[Transition],
        budgeted: bool,
        stats: &mut StreamingStats,
    ) -> Result<()> {
        use ChunkResidency::*;
        let cfg = self.config;
        let start = std::time::Instant::now();
        let mut committed = 0;
        let free = self.spatial.arena.free_blocks_count() as usize;
        let can_defer_retirement = budgeted
            && free > 0
            && !((free < cfg.max_transitions_per_frame
                || cfg.slow_streaming.block_on_collision_miss)
                && changes
                    .iter()
                    .any(|c| c.current == Unloaded && c.desired != Unloaded));
        stats.deferred_transitions = changes.len() as u32 + u32::from(stats.deferred_migrations);
        for &change in changes {
            let Transition {
                coord,
                current,
                desired,
                index,
                ..
            } = change;
            if budgeted
                && (committed > 0 || stats.committed_entities > 0 || stats.archived_this_frame > 0)
                && (committed >= cfg.max_transitions_per_frame
                    || start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms)
            {
                break;
            }
            let Some(index) = index else {
                let before = (stats.archived_this_frame, stats.restored_this_frame);
                if self.stream_actors(change, stats, budgeted.then_some(start))? {
                    stats.deferred_transitions -= 1;
                    if before != (stats.archived_this_frame, stats.restored_this_frame) {
                        committed += 1;
                    }
                }
                continue;
            };
            if desired == Unloaded {
                if can_defer_retirement
                    && !self.allows_layer(stats, self.authored_rows(coord) as usize)
                {
                    continue;
                }
                if !self.archive_cell(coord, true, stats, budgeted.then_some(start))? {
                    continue;
                }
                let rows = self.authored_rows(coord);
                if can_defer_retirement
                    && current == Activated
                    && rows as usize > cfg.max_spawns_per_frame
                {
                    // Withdraw the entire layer first. Re-evaluate demand next
                    // frame so a turn back can reuse its untouched handles.
                    self.toggle_layer(
                        Transition {
                            desired: Loaded,
                            ..change
                        },
                        rows,
                        stats,
                    );
                    self.partition.stream_index.set(index, Loaded);
                    committed += 1;
                    continue;
                }
                let retire = std::time::Instant::now();
                stats.retired_entities += rows;
                self.retire_blocks(coord, Retire::Authored);
                stats.retire_ms += retire.elapsed().as_secs_f32() * 1000.;
                stats.chunks_unloaded_this_frame += 1;
            } else if change.toggle() {
                let count = self.authored_rows(coord);
                if budgeted && !self.allows_layer(stats, count as usize) {
                    continue;
                }
                self.toggle_layer(change, count, stats);
            } else {
                if !self.needs_payload(change) {
                    let rt_count = self.spawn_count(coord, CellCounts::default());
                    if !self.has_room(coord, rt_count.blocks()) {
                        if budgeted {
                            continue;
                        }
                        anyhow::bail!("no space for chunk {coord:?}");
                    }
                    self.publish_rows(change, CellRows::default(), stats)?;
                } else {
                    if !self.commit_layer(change, stats, budgeted.then_some(start))? {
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
        }

        Ok(())
    }

    fn toggle_layer(&mut self, change: Transition, count: u32, stats: &mut StreamingStats) {
        let start = std::time::Instant::now();
        self.toggle_residency(change.coord, change.desired);
        stats.toggled_entities += count;
        stats.toggle_ms += start.elapsed().as_secs_f32() * 1000.;
    }

    // An empty authored layer may still own a large persisted population.
    fn needs_payload(&self, change: Transition) -> bool {
        change.needs_rows(&self.partition.blueprints[&change.coord])
            || self
                .persistence
                .chunk_delta(change.coord)
                .is_some_and(|d| !d.runtime_entities.is_empty())
    }

    fn check_slow_streaming(
        &mut self,
        cfg: StreamingConfig,
        plan: &crate::streaming::StreamPlan,
        active_sources: &[crate::StreamingSource],
        changes: &[Transition],
        stats: &mut StreamingStats,
    ) -> Result<()> {
        use ChunkResidency::Activated;
        let active_r = f64::from(cfg.loading_range_m);
        let warn_r = active_r * f64::from(cfg.slow_streaming.warning_ratio);
        let block_r = active_r * f64::from(cfg.slow_streaming.block_ratio);
        let size = f64::from(cfg.chunk_size_m);
        let edge = DVec3::new(size, cfg.chunk_height_m.map_or(0., f64::from), size);
        for &change in changes {
            let Some(index) = change.index else { continue };
            if change.desired != Activated || self.partition.stream_index.state(index) == Activated
            {
                continue;
            }
            let min = change.coord.as_dvec3() * edge;
            let [min, max] = self.partition.blueprints[&change.coord]
                .content_bounds()
                .unwrap_or([min, min + edge]);
            let distance = |pos: DVec3| {
                let mut delta = pos - pos.clamp(min, max);
                if cfg.chunk_height_m.is_none() {
                    delta.y = 0.;
                }
                delta.length()
            };
            let mut dist = plan
                .anchors()
                .map(|source| distance(source.authority))
                .fold(f64::INFINITY, f64::min);
            for &src in active_sources {
                if src.target_state == Activated && src.priority <= 64 {
                    dist = dist.min(distance(src.position));
                }
            }
            if dist <= block_r {
                stats.slow_streaming_state = crate::SlowStreamingState::Blocking;
                if cfg.slow_streaming.block_on_collision_miss {
                    if change.toggle() {
                        self.toggle_layer(change, self.authored_rows(change.coord), stats);
                    } else {
                        self.commit_layer(change, stats, None)?;
                        stats.chunks_loaded_this_frame += 1;
                    }
                    self.partition.stream_index.set(index, Activated);
                    stats.deferred_transitions -= 1;
                    stats.blocking_flushes += 1;
                }
            } else if dist <= warn_r {
                stats.slow_streaming_state = stats
                    .slow_streaming_state
                    .max(crate::SlowStreamingState::Warning);
            }
        }
        Ok(())
    }

    fn resolve_hlod_representations(
        &mut self,
        cfg: StreamingConfig,
        plan: &crate::streaming::StreamPlan,
        dt: Option<f32>,
    ) {
        let cells = &self.partition.stream_index;
        if let Some(index) = &mut self.partition.representations {
            let cell = |point| {
                crate::streaming::chunk_coord_3d(point, cfg.chunk_size_m, cfg.chunk_height_m)
            };
            index.resolve_with_cells(plan, dt, |min, max| cells.has_unready(cell(min), cell(max)));
        }
    }
}
