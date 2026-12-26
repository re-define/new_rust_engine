use anyhow::Result;
use std::{fs::File, io::BufWriter};

pub(super) fn add_u32<const N: usize>(dst: &mut [u64; N], src: [u32; N]) {
    for (sum, count) in dst.iter_mut().zip(src) {
        *sum += u64::from(count);
    }
}

fn traversal_counters(dag: engine_render_core::DagTraversalStats) -> [(&'static str, u32); 14] {
    [
        ("cell_frustum", dag.cell_frustum),
        ("cell_hiz", dag.cell_hiz),
        ("complex", dag.complex),
        ("deferred", dag.deferred),
        ("fused_groups", dag.fused_groups),
        ("overflow", dag.overflow),
        ("range_clusters", dag.range_clusters),
        ("ranges", dag.ranges),
        ("recovered", dag.recovered),
        ("requests", dag.requests),
        ("shadow_ranges", dag.shadow_ranges),
        ("shadow_shared", dag.shadow_shared),
        ("shadow_spill", dag.shadow_spill),
        ("simple", dag.simple),
    ]
}

pub(super) struct RenderAccum {
    pub(super) sum_rt: f64,
    pub(super) sum_rhi: f64,
    pub(super) sum_gpu_wait: f64,
    pub(super) clustered_candidates: u64,
    pub(super) indexed_candidates: u64,
    pub(super) indexed_main: u64,
    pub(super) sum_frustum_vis: u64,
    pub(super) sum_hiz_culled: u64,
    pub(super) sum_hiz_recovered: u64,
    pub(super) world_cache: [u64; 16],
    pub(super) specular_reuse: [u64; 4],
    pub(super) direct_history: [u64; 4],
    pub(super) gather_history: [u64; 4],
    pub(super) mega_work: [u64; 4],
    pub(super) mega_traversal: [u64; 4],
    pub(super) mega_guidance: [u64; 4],
    pub(super) directional: [u64; 9],
    pub(super) peak_radiance_pages: [u32; 2],
    pub(super) radiance_pages: [u64; 4],
    pub(super) irradiance: [u64; 15],
    pub(super) probe_directions: [u64; 7],
    pub(super) gi_traversal: [u64; 8],
    pub(super) hit_lighting: [u64; 5],
    pub(super) probe_recovery: [u64; 2],
    pub(super) adaptive_allocation: [u64; 3],
    pub(super) probe_coverage: [u64; 3],
    pub(super) radiance: [u64; 6],
    pub(super) merged: u64,
    pub(super) disoccluded: u64,
    pub(super) light_work: [u64; 4],
    pub(super) sum_vsm_req: u64,
    pub(super) sum_vsm_hits: u64,
    pub(super) sum_vsm_dirty: u64,
    pub(super) sum_bvh_nodes: u64,
    pub(super) sum_dag_groups: u64,
    pub(super) sum_tri_cl_p1: u64,
    pub(super) sum_tri_cl_hiz: u64,
    pub(super) sum_tri_cl_rec: u64,
    pub(super) sum_soft_tri_cl: u64,
    pub(super) sum_bvh_hiz_culled: u64,
    pub(super) sum_instances: u64,
    pub(super) blocks: [u64; 11],
    pub(super) wind: [u64; 4],
    pub(super) ray_dyn_sum: u64,
    pub(super) ray_dyn_peak: u32,
    pub(super) ray_dyn_cap: u32,
    pub(super) ray_dyn_dropped: u64,
    pub(super) light_sum: [u64; 3],
    pub(super) peak_lights: [u32; 3],
    pub(super) peak_traditional: u32,
    pub(super) sum_dirty_patches: u64,
    pub(super) sum_voxel_bricks: u64,
    pub(super) sum_soft_bricks: u64,
    pub(super) sum_voxel_clusters: u64,
    pub(super) sum_root_early_term: u64,
    pub(super) sum_sw_early_z_rej: u64,
    pub(super) sum_sw_traced_px: u64,
    pub(super) sum_eff_tris_main: u64,
    pub(super) sum_eff_tris_shadow: u64,
    pub(super) sum_sh_near_cl: u64,
    pub(super) sum_sh_far_cl: u64,
    pub(super) sum_shadow_bricks: u64,
    pub(super) traversal: [(&'static str, u64); 14],
    pub(super) dag_peaks: [[u32; 2]; 6],
    pub(super) dag_overflow_frames: u32,
    pub(super) dag_worst_overflow: u32,
    pub(super) shadow_peaks: [u32; 4],
    pub(super) shadow_drops: [u64; 4],
    pub(super) overflow_frames: u32,
    pub(super) shadow_requests: u64,
    pub(super) prefetched: u64,
    pub(super) shadow_installs: u64,
    pub(super) probe_failures: u64,
    pub(super) vt_probe_failures: u64,
    pub(super) peak_bias: f32,
    pub(super) page_peaks: [u32; 8],
    pub(super) page_sums: [u64; 8],
    pub(super) sum_mat_pixels: u64,
    pub(super) raster_work: [u64; 14],
    pub(super) fixed_opaque_frames: u32,
    pub(super) peak_tiles: u32,
    pub(super) peak_ready: u64,
    pub(super) sum_bin_pixels: [u64; engine_render_core::layout::MATERIAL_BIN_COUNT],
}

impl Default for RenderAccum {
    fn default() -> Self {
        Self {
            sum_rt: 0.0,
            sum_rhi: 0.0,
            sum_gpu_wait: 0.0,
            clustered_candidates: 0,
            indexed_candidates: 0,
            indexed_main: 0,
            sum_frustum_vis: 0,
            sum_hiz_culled: 0,
            sum_hiz_recovered: 0,
            world_cache: [0; 16],
            specular_reuse: [0; 4],
            direct_history: [0; 4],
            gather_history: [0; 4],
            mega_work: [0; 4],
            mega_traversal: [0; 4],
            mega_guidance: [0; 4],
            directional: [0; 9],
            peak_radiance_pages: [0; 2],
            radiance_pages: [0; 4],
            irradiance: [0; 15],
            probe_directions: [0; 7],
            gi_traversal: [0; 8],
            hit_lighting: [0; 5],
            probe_recovery: [0; 2],
            adaptive_allocation: [0; 3],
            probe_coverage: [0; 3],
            radiance: [0; 6],
            merged: 0,
            disoccluded: 0,
            light_work: [0; 4],
            sum_vsm_req: 0,
            sum_vsm_hits: 0,
            sum_vsm_dirty: 0,
            sum_bvh_nodes: 0,
            sum_dag_groups: 0,
            sum_tri_cl_p1: 0,
            sum_tri_cl_hiz: 0,
            sum_tri_cl_rec: 0,
            sum_soft_tri_cl: 0,
            sum_bvh_hiz_culled: 0,
            sum_instances: 0,
            blocks: [0; 11],
            wind: [0; 4],
            ray_dyn_sum: 0,
            ray_dyn_peak: 0,
            ray_dyn_cap: 0,
            ray_dyn_dropped: 0,
            light_sum: [0; 3],
            peak_lights: [0; 3],
            peak_traditional: 0,
            sum_dirty_patches: 0,
            sum_voxel_bricks: 0,
            sum_soft_bricks: 0,
            sum_voxel_clusters: 0,
            sum_root_early_term: 0,
            sum_sw_early_z_rej: 0,
            sum_sw_traced_px: 0,
            sum_eff_tris_main: 0,
            sum_eff_tris_shadow: 0,
            sum_sh_near_cl: 0,
            sum_sh_far_cl: 0,
            sum_shadow_bricks: 0,
            traversal: traversal_counters(Default::default()).map(|(name, _)| (name, 0u64)),
            dag_peaks: [[0; 2]; 6],
            dag_overflow_frames: 0,
            dag_worst_overflow: 0,
            shadow_peaks: [0; 4],
            shadow_drops: [0; 4],
            overflow_frames: 0,
            shadow_requests: 0,
            prefetched: 0,
            shadow_installs: 0,
            probe_failures: 0,
            vt_probe_failures: 0,
            peak_bias: 0.0,
            page_peaks: [0; 8],
            page_sums: [0; 8],
            sum_mat_pixels: 0,
            raster_work: [0; 14],
            fixed_opaque_frames: 0,
            peak_tiles: 0,
            peak_ready: 0,
            sum_bin_pixels: [0; engine_render_core::layout::MATERIAL_BIN_COUNT],
        }
    }
}

impl RenderAccum {
    /// Feed the same render result to all consumers. With one outstanding
    /// frame this excludes the final warm-up and includes the reply at flush.
    pub(super) fn record(
        &mut self,
        metrics: &engine_runtime::RenderThreadMetrics,
        first_frame: u64,
        index: u32,
        raster_audit: bool,
        memory: &mut Option<crate::memory_report::Report<BufWriter<File>>>,
    ) -> Result<()> {
        let expected = first_frame + u64::from(index);
        anyhow::ensure!(
            metrics.frame_id == expected && metrics.gpu_memory.frame_id == expected,
            "expected render frame {expected}, got {} with memory frame {}",
            metrics.frame_id,
            metrics.gpu_memory.frame_id
        );
        if let Some(report) = memory {
            report.record(metrics)?;
        }
        self.sum_rt += metrics.rt_ms as f64;
        self.sum_rhi += metrics.rhi.last_submit_ms as f64;
        self.sum_gpu_wait += metrics.gpu_wait_ms as f64;
        let gs = metrics.gpu_stream;
        self.clustered_candidates += gs.candidate_triangles.clustered;
        self.indexed_candidates += gs.candidate_triangles.indexed;
        self.indexed_main += u64::from(gs.effective_indexed_tris_main);
        self.sum_frustum_vis += gs.frustum_visible as u64;
        self.sum_hiz_culled += gs.hiz_culled_pass1 as u64;
        self.sum_hiz_recovered += gs.hiz_recovered_pass2 as u64;
        add_u32(&mut self.light_work, gs.light_work);
        add_u32(&mut self.world_cache, gs.world_cache);
        for (peak, count) in self
            .peak_radiance_pages
            .iter_mut()
            .zip(&gs.radiance_pages[2..])
        {
            *peak = (*peak).max(*count);
        }
        add_u32(&mut self.irradiance, gs.irradiance_field);
        add_u32(&mut self.radiance_pages, gs.radiance_pages);
        add_u32(&mut self.hit_lighting, gs.hit_lighting);
        add_u32(&mut self.gi_traversal, gs.gi_traversal);
        add_u32(&mut self.probe_directions, gs.probe_directions);
        add_u32(&mut self.probe_recovery, gs.probe_recovery);
        add_u32(&mut self.adaptive_allocation, gs.adaptive_allocation);
        add_u32(&mut self.probe_coverage, gs.probe_coverage);
        add_u32(&mut self.directional, gs.directional);
        add_u32(&mut self.mega_work, gs.mega_work);
        add_u32(&mut self.mega_traversal, gs.mega_traversal);
        add_u32(&mut self.mega_guidance, gs.mega_guidance);
        add_u32(&mut self.direct_history, gs.direct_history);
        add_u32(&mut self.gather_history, gs.gather_history);
        add_u32(&mut self.specular_reuse, gs.reflection_resampling);
        self.merged += u64::from(gs.radiance_merged);
        self.disoccluded += u64::from(gs.gi_disoccluded);
        add_u32(&mut self.radiance, gs.radiance);
        self.sum_vsm_req += gs.vsm_pages_requested as u64;
        self.sum_vsm_hits += gs.vsm_cache_hits as u64;
        self.sum_vsm_dirty += gs.vsm_dirty_updates as u64;
        for ((_, total), (_, value)) in self
            .traversal
            .iter_mut()
            .zip(traversal_counters(gs.traversal))
        {
            *total += u64::from(value);
        }
        self.sum_bvh_nodes += gs.bvh_nodes_visited as u64;
        self.sum_dag_groups += gs.dag_groups_selected as u64;
        self.sum_tri_cl_p1 += gs.tri_clusters_pass1 as u64;
        self.sum_tri_cl_hiz += gs.tri_clusters_hiz_culled as u64;
        self.sum_tri_cl_rec += gs.tri_clusters_recovered as u64;
        self.sum_soft_tri_cl += gs.soft_tri_clusters_rendered as u64;
        self.sum_bvh_hiz_culled += gs.bvh_nodes_hiz_culled as u64;
        self.sum_instances += u64::from(gs.gpu_scene_instances);
        add_u32(&mut self.light_sum, gs.lights);
        for (peak, v) in self.peak_lights.iter_mut().zip(gs.lights) {
            *peak = (*peak).max(v);
        }
        add_u32(&mut self.wind, gs.ray_wind);
        let [dyn_emitted, dyn_cap, dyn_drop] = gs.ray_dyn_instances;
        self.ray_dyn_sum += u64::from(dyn_emitted);
        self.ray_dyn_peak = self.ray_dyn_peak.max(dyn_emitted);
        self.ray_dyn_cap = self.ray_dyn_cap.max(dyn_cap);
        self.ray_dyn_dropped += u64::from(dyn_drop);
        let b = gs.static_blocks;
        add_u32(
            &mut self.blocks,
            [
                b.pages,
                b.rows,
                b.indexed_rows,
                b.aggregated_pages,
                b.merged_rows_saved,
                b.warmed_pages,
                b.reused_rows,
                b.patched_rows,
                b.switches,
                b.transition_rows,
                b.skipped_transitions,
            ],
        );
        self.peak_traditional = self
            .peak_traditional
            .max(gs.gpu_scene_instances - gs.dag_instances_active);
        self.sum_dirty_patches += gs.gpu_scene_dirty_patches as u64;
        self.sum_voxel_bricks += gs.voxel_bricks_rendered as u64;
        self.sum_soft_bricks += gs.soft_bricks_rendered as u64;
        self.sum_voxel_clusters += gs.voxel_clusters_visible as u64;
        self.sum_root_early_term += gs.root_early_term_clusters as u64;
        self.sum_sw_early_z_rej += gs.sw_bricks_early_z_rejected as u64;
        self.sum_sw_traced_px += gs.sw_bricks_traced_pixels as u64;
        self.sum_eff_tris_main += gs.effective_cluster_tris_main as u64;
        self.sum_eff_tris_shadow += gs.effective_cluster_tris_shadow as u64;
        self.sum_sh_near_cl += gs.shadow_near_clusters as u64;
        self.sum_sh_far_cl += gs.shadow_far_clusters as u64;
        self.sum_shadow_bricks += gs.shadow_bricks as u64;
        for (peak, load) in self.dag_peaks.iter_mut().zip(gs.traversal.queue_demand) {
            for (high, current) in peak.iter_mut().zip(load) {
                *high = (*high).max(current);
            }
        }
        self.dag_overflow_frames += u32::from(gs.traversal.overflow != 0);
        self.dag_worst_overflow = self.dag_worst_overflow.max(gs.traversal.overflow);
        for (peak, count) in self.shadow_peaks.iter_mut().zip(gs.shadow_jobs) {
            *peak = (*peak).max(count);
        }
        add_u32(&mut self.shadow_drops, gs.shadow_jobs_dropped);
        self.shadow_requests += u64::from(gs.geom_shadow_requests);
        self.prefetched += u64::from(gs.geom_prefetched_pages);
        self.shadow_installs += u64::from(gs.geom_shadow_installs);
        self.probe_failures += u64::from(gs.geom_feedback_probe_failures);
        self.peak_tiles = self.peak_tiles.max(gs.svt_io.pending);
        self.peak_ready = self.peak_ready.max(gs.svt_io.ready_bytes);
        self.vt_probe_failures += u64::from(gs.svt_feedback_probe_failures);
        self.peak_bias = self.peak_bias.max(gs.svt_residency_mip_bias);
        let demand = [
            gs.geom_feedback_requests,
            gs.geom_pages_uploaded_this_frame,
            gs.geom_io_pending,
            gs.svt_feedback_requests,
            gs.svt_tiles_uploaded_this_frame,
            gs.svt_tiles_resident,
            gs.svt_cache_misses,
            gs.svt_tiles_evicted,
        ];
        add_u32(&mut self.page_sums, demand);
        for (peak, count) in self.page_peaks.iter_mut().zip(demand) {
            *peak = (*peak).max(count);
        }
        self.overflow_frames += u32::from(gs.shadow_retried);
        self.sum_mat_pixels += gs.material_pixels_binned as u64;
        if raster_audit {
            self.fixed_opaque_frames += u32::from(gs.fixed_opaque_surfaces);
            add_u32(&mut self.raster_work, gs.raster_work);
        }
        add_u32(&mut self.sum_bin_pixels, gs.material_bin_pixels);
        Ok(())
    }
}

pub(super) struct CpuSimAccum {
    pub(super) stages: [Vec<f32>; 9],
    pub(super) poses: u64,
    pub(super) pose_counts: Vec<usize>,
    pub(super) display_age: (f64, usize, f32),
    pub(super) publication: [u64; 4],
    pub(super) joints: [u64; 2],
    pub(super) agents: [usize; 11],
    pub(super) pages: [usize; 4],
    pub(super) peak_rows: u32,
    pub(super) staged: u64,
    pub(super) peak_reads: u32,
    pub(super) building_frames: u32,
    pub(super) reused: u64,
    pub(super) prepared: u64,
    pub(super) max_deferred: u32,
    pub(super) horizon: (f32, f32),
    pub(super) activated_cells: (u32, u32),
    pub(super) skipped_updates: u64,
    pub(super) hlod_warmup_held: u64,
    pub(super) peak_blocks: u32,
    pub(super) sum_gt: f64,
    pub(super) sum_contacts: u64,
    pub(super) sum_migrations: u64,
    pub(super) sum_chunks_loaded: u64,
    pub(super) sum_chunks_unloaded: u64,
    actor_rows: engine_render_core::snapshot::FrameColumn<usize>,
    pub(super) visited: Vec<(u16, u64, u64)>,
    pub(super) animation_events: usize,
    pub(super) tasks: u64,
    pub(super) samples: u64,
    pub(super) cache_hits: u64,
    pub(super) max_depth: usize,
}

impl CpuSimAccum {
    pub(super) fn new(engine: &engine_runtime::EngineRuntime, frames: u32) -> Self {
        // A streamed actor can enter after the benchmark starts or reuse a
        // departed actor's index. Keep historical counters by full generation.
        let mut actor_rows = engine_render_core::snapshot::FrameColumn::default();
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
            stages: [const { Vec::new() }; 9],
            poses: 0,
            pose_counts: Vec::with_capacity(frames as usize),
            display_age: (0.0, 0, 0.0),
            publication: [0; 4],
            joints: [0; 2],
            agents: [0; 11],
            pages: [0; 4],
            peak_rows: 0,
            staged: 0,
            peak_reads: 0,
            building_frames: 0,
            reused: 0,
            prepared: 0,
            max_deferred: 0,
            horizon: (f32::MAX, 0.0),
            activated_cells: (u32::MAX, 0),
            skipped_updates: 0,
            hlod_warmup_held: 0,
            peak_blocks: 0,
            sum_gt: 0.0,
            sum_contacts: 0,
            sum_migrations: 0,
            sum_chunks_loaded: 0,
            sum_chunks_unloaded: 0,
            actor_rows,
            visited,
            animation_events: 0,
            tasks: 0,
            samples: 0,
            cache_hits: 0,
            max_depth: 0,
        }
    }

    pub(super) fn record_frame(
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
        for (sum, v) in self.agents.iter_mut().zip([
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
        ]) {
            *sum += v;
        }
        let stats = engine.extraction_cache.render_world.stats();
        for (sum, value) in
            self.pages
                .iter_mut()
                .zip([stats.created, stats.updated, stats.retired, stats.shared])
        {
            *sum += value;
        }
        let stream = engine.world.last_streaming_stats;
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
        self.peak_blocks = self
            .peak_blocks
            .max(engine.world.arena().used_blocks_count());
        self.peak_rows = self.peak_rows.max(stream.committed_entities);
        self.staged += u64::from(stream.staged_entities);
        self.peak_reads = self.peak_reads.max(stream.pending_reads);
        self.building_frames += stream.pending_builds;
        self.prepared += stream.prepared_chunks as u64;
        self.max_deferred = self.max_deferred.max(stream.deferred_transitions);
        self.sum_migrations += stream.migrations_this_frame as u64;
        self.sum_chunks_loaded += stream.chunks_loaded_this_frame as u64;
        self.sum_chunks_unloaded += stream.chunks_unloaded_this_frame as u64;
    }
}
