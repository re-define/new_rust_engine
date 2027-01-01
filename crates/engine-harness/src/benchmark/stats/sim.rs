//! CPU simulation stage timings, UAF evaluation, agent rosters, and world streaming accumulators.

fn add_usize<const N: usize>(dst: &mut [usize; N], src: [usize; N]) {
    for (sum, count) in dst.iter_mut().zip(src) {
        *sum += count;
    }
}

#[derive(Default)]
pub(in super::super) struct CpuSimAccum {
    pub(in super::super) stages: [Vec<f32>; 9],
    pub(in super::super) poses: u64,
    pub(in super::super) pose_counts: Vec<usize>,
    pub(in super::super) display_age: (f64, usize, f32),
    pub(in super::super) publication: [u64; 4],
    pub(in super::super) joints: [u64; 2],
    pub(in super::super) agents: [usize; 11],
    pub(in super::super) pages: [usize; 4],
    pub(in super::super) stream: StreamAccum,
    pub(in super::super) reused: u64,
    pub(in super::super) sum_gt: f64,
    pub(in super::super) sum_contacts: u64,
    actor_rows: engine_render_api::FrameColumn<usize>,
    pub(in super::super) visited: Vec<(u16, u64, u64)>,
    pub(in super::super) animation_events: usize,
    pub(in super::super) tasks: u64,
    pub(in super::super) samples: u64,
    pub(in super::super) cache_hits: u64,
    pub(in super::super) max_depth: usize,
}

impl CpuSimAccum {
    pub(in super::super) fn new(engine: &engine_runtime::EngineRuntime, frames: u32) -> Self {
        // A streamed actor can enter after the benchmark starts or reuse a
        // departed actor's index. Keep historical counters by full generation.
        let mut actor_rows = engine_render_api::FrameColumn::default();
        let mut visited = Vec::with_capacity(engine.agent_ids().len());
        for actor in engine.npcs() {
            actor_rows.insert(actor.entity, visited.len());
            visited.push((
                0u16,
                actor.uaf.last_evaluation.revision,
                actor.uaf.last_update.revision,
            ));
        }
        Self {
            stages: std::array::from_fn(|_| Vec::with_capacity(frames as usize)),
            pose_counts: Vec::with_capacity(frames as usize),
            actor_rows,
            visited,
            stream: StreamAccum::new(),
            ..Default::default()
        }
    }

    pub(in super::super) fn record_frame(
        &mut self,
        engine: &engine_runtime::EngineRuntime,
        out: &engine_runtime::FrameOutcome,
    ) {
        self.record_animation(engine, out);
        self.record_stages(engine, out);
        self.stream.record(
            &engine.world.last_streaming_stats,
            engine.world.arena().used_blocks_count(),
        );
    }

    fn record_animation(
        &mut self,
        engine: &engine_runtime::EngineRuntime,
        out: &engine_runtime::FrameOutcome,
    ) {
        let events = engine
            .world
            .resource::<engine_runtime::AnimationEvents>()
            .unwrap();
        debug_assert_eq!(events.frame_id, out.time.frame_id);
        self.animation_events += events.entries.len();

        for actor in engine.npcs() {
            let row = if let Some(&row) = self.actor_rows.get(&actor.entity) {
                row
            } else {
                let row = self.visited.len();
                self.actor_rows.insert(actor.entity, row);
                self.visited.push((0, 0, 0));
                row
            };
            let (mask, revision, update) = &mut self.visited[row];
            if *update != actor.uaf.last_update.revision {
                *update = actor.uaf.last_update.revision;
                let age = actor.uaf.display_age_s();
                self.display_age.0 += f64::from(age);
                self.display_age.1 += 1;
                self.display_age.2 = self.display_age.2.max(age);
            }
            let stats = &actor.uaf.last_evaluation;
            if stats.revision != *revision {
                *revision = stats.revision;
                self.tasks += stats.task_count as u64;
                self.samples += stats.samples as u64;
                self.cache_hits += stats.cache_hits as u64;
                self.max_depth = self.max_depth.max(stats.blend_depth);
            }
            if !actor.uaf.graph.initialized() {
                continue;
            }
            if actor.uaf.graph.state.id() < 15 {
                *mask |= 1 << actor.uaf.graph.state.id();
            }
            if actor.uaf.graph.hit_weight > 0. {
                *mask |= 1 << 15;
            }
        }
    }

    fn record_stages(
        &mut self,
        engine: &engine_runtime::EngineRuntime,
        out: &engine_runtime::FrameOutcome,
    ) {
        let t = out.timings;
        for (samples, value) in self.stages.iter_mut().zip([
            t.physics_receive,
            t.physics_solve,
            t.physics_query_sync,
            t.streaming,
            t.scene_systems,
            t.movement,
            t.animation,
            t.migration,
            t.extraction,
        ]) {
            samples.push(value);
        }
        self.sum_gt += out.gt_ms as f64;
        self.sum_contacts += out.contacts_this_frame as u64;
        self.poses += engine.evaluated_poses as u64;
        self.pose_counts.push(engine.evaluated_poses);
        let published = engine.pose_publication();
        self.joints[0] += published.solved_joints as u64;
        self.joints[1] += published.total_joints as u64;
        for (total, value) in self.publication.iter_mut().zip([
            published.written,
            published.crowd_aliased,
            published.restored,
            published.reused,
        ]) {
            *total += value as u64;
        }
        self.reused += engine.extraction_cache.reused_items as u64;
        let a = engine.agent_counts();
        add_usize(
            &mut self.agents,
            [
                a.active,
                a.reduced,
                a.background,
                a.dormant,
                a.checked,
                a.cold,
                a.background_ticks,
                a.physics,
                a.animation,
                a.mover,
                a.ai,
            ],
        );
        let stats = engine.extraction_cache.render_world.stats();
        add_usize(
            &mut self.pages,
            [stats.created, stats.updated, stats.retired, stats.shared],
        );
    }
}

/// Aggregated at the end of each measured simulation frame, including frames
/// with an empty queue. In-flight reservations and decoded data can peak apart.
#[derive(Default)]
pub(in super::super) struct StreamAccum {
    pub(in super::super) peak_rows: u32,
    pub(in super::super) staged: u64,
    pub(in super::super) peak_layer_ms: [f32; 4],
    pub(in super::super) peak_layer_rows: [u32; 3],
    pub(in super::super) blocking_flushes: u64,
    pub(in super::super) peak_reads: u32,
    pub(in super::super) peak_pending_read_bytes: u64,
    pub(in super::super) peak_ready_bytes: u64,
    pub(in super::super) building_frames: u32,
    pub(in super::super) prepared: u64,
    pub(in super::super) max_deferred: u32,
    pub(in super::super) horizon: (f32, f32),
    pub(in super::super) activated_cells: (u32, u32),
    pub(in super::super) skipped_updates: u64,
    pub(in super::super) hlod_warmup_held: u64,
    pub(in super::super) peak_blocks: u32,
    pub(in super::super) sum_migrations: u64,
    pub(in super::super) sum_chunks_loaded: u64,
    pub(in super::super) sum_chunks_unloaded: u64,
}

impl StreamAccum {
    fn new() -> Self {
        Self {
            horizon: (f32::MAX, 0.0),
            activated_cells: (u32::MAX, 0),
            ..Default::default()
        }
    }

    fn record(&mut self, stream: &engine_world::StreamingStats, used_blocks: u32) {
        self.horizon = (
            self.horizon.0.min(stream.hlod_horizon_m),
            self.horizon.1.max(stream.hlod_horizon_m),
        );
        self.activated_cells = (
            self.activated_cells.0.min(stream.activated_chunks),
            self.activated_cells.1.max(stream.activated_chunks),
        );
        self.skipped_updates += u64::from(stream.skipped_updates);
        self.hlod_warmup_held += u64::from(stream.hlod_warmup_held);
        self.peak_blocks = self.peak_blocks.max(used_blocks);
        self.peak_rows = self.peak_rows.max(stream.committed_entities);
        self.staged += u64::from(stream.staged_entities);
        for (peak, ms) in self.peak_layer_ms.iter_mut().zip([
            stream.stage_ms,
            stream.publish_ms,
            stream.toggle_ms,
            stream.retire_ms,
        ]) {
            *peak = peak.max(ms);
        }
        for (peak, rows) in self.peak_layer_rows.iter_mut().zip([
            stream.published_entities,
            stream.toggled_entities,
            stream.retired_entities,
        ]) {
            *peak = (*peak).max(rows);
        }
        self.blocking_flushes += u64::from(stream.blocking_flushes);
        self.peak_reads = self.peak_reads.max(stream.pending_reads);
        self.peak_pending_read_bytes = self.peak_pending_read_bytes.max(stream.pending_read_bytes);
        self.peak_ready_bytes = self.peak_ready_bytes.max(stream.ready_bytes);
        self.building_frames += stream.pending_builds;
        self.prepared += stream.prepared_chunks as u64;
        self.max_deferred = self.max_deferred.max(stream.deferred_transitions);
        self.sum_migrations += stream.migrations_this_frame as u64;
        self.sum_chunks_loaded += stream.chunks_loaded_this_frame as u64;
        self.sum_chunks_unloaded += stream.chunks_unloaded_this_frame as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::StreamAccum;
    use engine_world::StreamingStats;

    #[test]
    fn stream_peaks_use_independent_measured_frames_even_after_drain() {
        let mut totals = StreamAccum::new();
        let mut frame = StreamingStats {
            stage_ms: 0.75,
            published_entities: 77,
            blocking_flushes: 1,
            pending_reads: 4,
            pending_read_bytes: 40_000,
            ready_bytes: 200,
            activated_chunks: 7,
            hlod_horizon_m: 384.0,
            ..Default::default()
        };
        totals.record(&frame, 9);
        frame.stage_ms = 0.;
        frame.published_entities = 0;
        frame.retired_entities = 13;
        frame.retire_ms = 1.25;
        frame.blocking_flushes = 0;
        frame.pending_reads = 1;
        frame.pending_read_bytes = 600;
        frame.ready_bytes = 19_000;
        frame.activated_chunks = 3;
        totals.record(&frame, 12);
        frame.pending_reads = 0;
        frame.pending_read_bytes = 0;
        frame.ready_bytes = 0;
        totals.record(&frame, 5);
        assert_eq!(totals.peak_layer_ms, [0.75, 0., 0., 1.25]);
        assert_eq!(totals.peak_layer_rows, [77, 0, 13]);
        assert_eq!(totals.blocking_flushes, 1);
        assert_eq!(totals.peak_pending_read_bytes, 40_000);
        assert_eq!(totals.peak_ready_bytes, 19_000);
        assert_eq!(totals.activated_cells, (3, 7));
        assert_eq!(totals.horizon, (384.0, 384.0));
    }
}
