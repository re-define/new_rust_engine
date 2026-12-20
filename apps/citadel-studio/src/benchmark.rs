use crate::gpu_report;
use crate::packages::StudioScene;
use crate::{
    camera::{jitter, make_camera},
    packages,
};
use anyhow::Result;
use engine_runtime::FrameInput;
use std::path::Path;
use std::time::Instant;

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

pub(crate) const WARMUP_FRAMES: u64 = 10;

/// Measure pure live Vulkan GPU/CPU rendering throughput (no RGBA8 GPU->CPU readback or video encode).
pub(super) fn run_benchmark(
    scene: StudioScene,
    assets_root: &Path,
    run: packages::StudioRun,
    frames: u32,
    options: crate::cli::BenchmarkOptions,
    stream_report: Option<&Path>,
) -> Result<()> {
    let [width, height] = run.size;
    let t_boot = Instant::now();
    println!("=== NewRustEngine Live Benchmark ({}) ===", scene.label());
    let (mut engine, mut clock) = packages::load_offscreen(&scene, assets_root, &run)?;
    engine.render_config.page_budgets.shadow_job_limit = options.shadow_limit;
    engine.render_config.gpu_memory_budget_bytes = options.gpu_budget_bytes;
    let geometry = options.geometry;
    engine.render_config.geometry = geometry;
    println!("NDAG settings {geometry:?}");
    engine.use_scene_camera = true;
    let start = packages::scene_view(&scene, &engine, 0.);
    {
        let _scope = run.trace.startup().span("Startup", "PrimeView");
        crate::camera::prime_view(&mut engine.world, scene.camera(), start, run.size)?;
    }
    if let Some(cache) = engine
        .world
        .resource::<engine_render_core::static_scene::ReductionCache>()
    {
        println!(
            "HLOD templates  hits={} misses={} rejected={} write_errors={}",
            cache.hits, cache.misses, cache.rejected, cache.write_errors
        );
    }
    let sc = engine.world.config();
    println!(
        "Scene built in {:.2}s | GPU: {} | {}x{} | Entities: {} | NPCs: {} | Blocks: {}/{}",
        t_boot.elapsed().as_secs_f32(),
        engine.render_thread.device_name,
        width,
        height,
        engine.world.last_streaming_stats.total_entities,
        engine.agent_ids().len(),
        engine.world.arena().used_blocks_count(),
        engine.world.arena().total_blocks(),
    );
    let ranges = sc.ranges();
    println!(
        "Simulation enter/exit (m)  physics {}/{} | animation {}/{} | mover {}/{} | AI {}/{} | background {}",
        ranges.physics.enter_m,
        ranges.physics.exit_m,
        ranges.animation.enter_m,
        ranges.animation.exit_m,
        ranges.mover.enter_m,
        ranges.mover.exit_m,
        ranges.ai.enter_m,
        ranges.ai.exit_m,
        ranges.background_ai_m,
    );
    println!(
        "Streaming Config: Chunk {:.0}m | Detail {:.0}m | Horizon {:.0}m | Chunks A:{} D:{} P:{} U:{}",
        sc.chunk_size_m,
        sc.prefetch_radius_m,
        engine.world.last_streaming_stats.proxy_horizon_m,
        engine.world.last_streaming_stats.active_chunks,
        engine.world.last_streaming_stats.dormant_chunks,
        engine.world.last_streaming_stats.proxy_chunks,
        engine.world.last_streaming_stats.unloaded_blueprints,
    );

    let t_warm = Instant::now();
    let input = FrameInput::BENCHMARK;
    // Warmup 10 frames so pipelines, meshes, mipmaps & streaming settle, then flush cleanly before timing
    for _ in 0..WARMUP_FRAMES {
        let cel = clock.publish_daylight(
            &mut engine.world,
            engine.hour_override,
            engine.day_cycle_enabled,
            input,
        );
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(
            scene.camera(),
            (eye, target),
            [width, height],
            [width, height],
            &cel,
            [0.0, 0.0],
        );
        let _ = engine.step_frame(cam, input, false, None, cel.phase)?;
    }
    engine.flush_gpu()?;
    let warmup_s = t_warm.elapsed().as_secs_f32();
    // Keep the warm-up frames out of the GPU sample set.
    let first_frame = engine.frame_time().frame_id + 1;
    let resolved_before = engine.reconstruction.evaluations();
    let mut report = options
        .profile
        .as_deref()
        .map(|path| {
            gpu_report::Report::start(
                path,
                options.profile_mode,
                engine.render_thread.gpu_profiler.clone(),
                first_frame,
            )
        })
        .transpose()?;
    let mut memory = options
        .memory_report
        .as_deref()
        .map(|path| crate::memory_report::Report::start(path, first_frame))
        .transpose()?;

    let mut streaming = stream_report
        .map(|path| crate::stream_report::Report::start(path, &engine.world))
        .transpose()?;
    let t0 = Instant::now();
    let mut stages = [const { Vec::new() }; 9];
    let mut poses = 0u64;
    let mut pose_counts = Vec::with_capacity(frames as usize);
    let mut display_age = (0.0_f64, 0usize, 0.0_f32);
    let mut publication = [0u64; 3];
    let mut joints = [0u64; 2];
    let mut agents = [0usize; 11];
    let mut pages = [0_usize; 4];
    let (mut peak_rows, mut staged, mut peak_reads, mut building_frames) = (0u32, 0u64, 0u32, 0u32);
    let (mut reused, mut prepared, mut max_deferred) = (0u64, 0u64, 0u32);
    let mut horizon = (f32::MAX, 0.0_f32);
    let mut proxies = (u32::MAX, 0_u32);
    let mut peak_blocks = 0;
    let mut sum_gt = 0.0f64;
    let mut sum_rt = 0.0f64;
    let mut sum_rhi = 0.0f64;
    let mut sum_gpu_wait = 0.0f64;
    let mut clustered_candidates = 0u64;
    let mut indexed_candidates = 0u64;
    let mut indexed_main = 0u64;
    let mut sum_contacts = 0u64;
    let mut sum_migrations = 0u64;
    let mut sum_chunks_loaded = 0u64;
    let mut sum_chunks_unloaded = 0u64;
    let mut sum_frustum_vis = 0u64;
    let mut sum_hiz_culled = 0u64;
    let mut sum_hiz_recovered = 0u64;
    let mut world_cache = [0u64; 16];
    let mut specular_reuse = [0u64; 4];
    let mut direct_history = [0u64; 4];
    let mut gather_history = [0u64; 4];
    let mut mega_work = [0u64; 4];
    let mut mega_traversal = [0u64; 4];
    let mut mega_guidance = [0u64; 4];
    let mut directional = [0u64; 9];
    let mut peak_radiance_pages = [0u32; 2];
    let mut radiance_pages = [0u64; 4];
    let mut irradiance = [0u64; 15];
    let mut probe_directions = [0u64; 7];
    let mut gi_traversal = [0u64; 8];
    let mut hit_lighting = [0u64; 5];
    let mut probe_recovery = [0u64; 2];
    let mut adaptive_allocation = [0u64; 3];
    let mut probe_coverage = [0u64; 3];
    let mut radiance = [0u64; 6];
    let (mut merged, mut disoccluded) = (0u64, 0u64);
    let mut light_work = [0u64; 4];
    let mut sum_vsm_req = 0u64;
    let mut sum_vsm_hits = 0u64;
    let mut sum_vsm_dirty = 0u64;
    let mut sum_bvh_nodes = 0u64;
    let mut sum_dag_groups = 0u64;
    let mut sum_tri_cl_p1 = 0u64;
    let mut sum_tri_cl_hiz = 0u64;
    let mut sum_tri_cl_rec = 0u64;
    let mut sum_soft_tri_cl = 0u64;
    let mut sum_bvh_hiz_culled = 0u64;
    let mut sum_instances = 0u64;
    let mut blocks = [0u64; 11];
    let mut wind = [0u64; 4];
    let mut light_sum = [0u64; 3];
    let mut peak_lights = [0u32; 3];
    let mut peak_traditional = 0;
    let mut sum_dirty_patches = 0u64;
    let mut sum_voxel_bricks = 0u64;
    let mut sum_soft_bricks = 0u64;
    let mut sum_voxel_clusters = 0u64;
    let mut sum_root_early_term = 0u64;
    let mut sum_sw_early_z_rej = 0u64;
    let mut sum_sw_traced_px = 0u64;
    let mut sum_eff_tris_main = 0u64;
    let mut sum_eff_tris_shadow = 0u64;
    let mut sum_sh_near_cl = 0u64;
    let mut sum_sh_far_cl = 0u64;
    let mut sum_shadow_bricks = 0u64;
    let mut traversal = traversal_counters(Default::default()).map(|(name, _)| (name, 0u64));
    let mut dag_peaks = [[0u32; 2]; 6];
    let mut dag_overflow_frames = 0u32;
    let mut dag_worst_overflow = 0u32;
    let mut shadow_peaks = [0u32; 4];
    let mut shadow_drops = [0u64; 4];
    let mut overflow_frames = 0u32;
    let mut shadow_requests = 0u64;
    let mut prefetched = 0u64;
    let mut shadow_installs = 0u64;
    let mut probe_failures = 0u64;
    let mut vt_probe_failures = 0u64;
    let mut peak_bias = 0.0_f32;
    let mut page_peaks = [0u32; 8];
    let mut page_sums = [0u64; 8];
    let mut sum_mat_pixels = 0u64;
    let mut raster_work = [0u64; 14];
    let mut fixed_opaque_frames = 0u32;
    let (mut peak_tiles, mut peak_ready) = (0u32, 0u64);
    let mut sum_bin_pixels = [0u64; engine_render_core::layout::MATERIAL_BIN_COUNT];
    // Feed the same render result to all consumers. With one outstanding
    // frame this excludes the final warm-up and includes the reply at flush.
    let mut record_render = |metrics: &engine_runtime::RenderThreadMetrics,
                             index: u32|
     -> Result<()> {
        let expected = first_frame + u64::from(index);
        anyhow::ensure!(
            metrics.frame_id == expected && metrics.gpu_memory.frame_id == expected,
            "expected render frame {expected}, got {} with memory frame {}",
            metrics.frame_id,
            metrics.gpu_memory.frame_id
        );
        if let Some(report) = &mut memory {
            report.record(metrics)?;
        }
        sum_rt += metrics.rt_ms as f64;
        sum_rhi += metrics.rhi.last_submit_ms as f64;
        sum_gpu_wait += metrics.gpu_wait_ms as f64;
        let gs = metrics.gpu_stream;
        clustered_candidates += gs.candidate_triangles.clustered;
        indexed_candidates += gs.candidate_triangles.indexed;
        indexed_main += u64::from(gs.effective_indexed_tris_main);
        sum_frustum_vis += gs.frustum_visible as u64;
        sum_hiz_culled += gs.hiz_culled_pass1 as u64;
        sum_hiz_recovered += gs.hiz_recovered_pass2 as u64;
        for (sum, count) in light_work.iter_mut().zip(gs.light_work) {
            *sum += u64::from(count);
        }
        for (sum, count) in world_cache.iter_mut().zip(gs.world_cache) {
            *sum += u64::from(count);
        }
        for (peak, count) in peak_radiance_pages.iter_mut().zip(&gs.radiance_pages[2..]) {
            *peak = (*peak).max(*count);
        }
        for (sum, count) in irradiance.iter_mut().zip(gs.irradiance_field) {
            *sum += u64::from(count);
        }
        for (sum, count) in radiance_pages.iter_mut().zip(gs.radiance_pages) {
            *sum += u64::from(count);
        }
        for (sum, count) in hit_lighting.iter_mut().zip(gs.hit_lighting) {
            *sum += u64::from(count);
        }
        for (sum, count) in gi_traversal.iter_mut().zip(gs.gi_traversal) {
            *sum += u64::from(count);
        }
        for (sum, count) in probe_directions.iter_mut().zip(gs.probe_directions) {
            *sum += u64::from(count);
        }
        for (sum, count) in probe_recovery.iter_mut().zip(gs.probe_recovery) {
            *sum += u64::from(count);
        }
        for (sum, count) in adaptive_allocation.iter_mut().zip(gs.adaptive_allocation) {
            *sum += u64::from(count);
        }
        for (sum, count) in probe_coverage.iter_mut().zip(gs.probe_coverage) {
            *sum += u64::from(count);
        }
        for (sum, count) in directional.iter_mut().zip(gs.directional) {
            *sum += u64::from(count);
        }
        for (totals, counters) in [
            (&mut mega_work, gs.mega_work),
            (&mut mega_traversal, gs.mega_traversal),
            (&mut mega_guidance, gs.mega_guidance),
            (&mut direct_history, gs.direct_history),
            (&mut gather_history, gs.gather_history),
            (&mut specular_reuse, gs.reflection_resampling),
        ] {
            for (sum, count) in totals.iter_mut().zip(counters) {
                *sum += u64::from(count);
            }
        }
        merged += u64::from(gs.radiance_merged);
        disoccluded += u64::from(gs.gi_disoccluded);
        for (sum, count) in radiance.iter_mut().zip(gs.radiance) {
            *sum += u64::from(count);
        }
        sum_vsm_req += gs.vsm_pages_requested as u64;
        sum_vsm_hits += gs.vsm_cache_hits as u64;
        sum_vsm_dirty += gs.vsm_dirty_updates as u64;
        for ((_, total), (_, value)) in traversal.iter_mut().zip(traversal_counters(gs.traversal)) {
            *total += u64::from(value);
        }
        sum_bvh_nodes += gs.bvh_nodes_visited as u64;
        sum_dag_groups += gs.dag_groups_selected as u64;
        sum_tri_cl_p1 += gs.tri_clusters_pass1 as u64;
        sum_tri_cl_hiz += gs.tri_clusters_hiz_culled as u64;
        sum_tri_cl_rec += gs.tri_clusters_recovered as u64;
        sum_soft_tri_cl += gs.soft_tri_clusters_rendered as u64;
        sum_bvh_hiz_culled += gs.bvh_nodes_hiz_culled as u64;
        sum_instances += u64::from(gs.gpu_scene_instances);
        for (i, v) in gs.lights.into_iter().enumerate() {
            light_sum[i] += u64::from(v);
            peak_lights[i] = peak_lights[i].max(v);
        }
        for (sum, v) in wind.iter_mut().zip(gs.ray_wind) {
            *sum += u64::from(v);
        }
        let b = gs.static_blocks;
        for (total, v) in blocks.iter_mut().zip([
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
        ]) {
            *total += u64::from(v);
        }
        peak_traditional = peak_traditional.max(gs.gpu_scene_instances - gs.dag_instances_active);
        sum_dirty_patches += gs.gpu_scene_dirty_patches as u64;
        sum_voxel_bricks += gs.voxel_bricks_rendered as u64;
        sum_soft_bricks += gs.soft_bricks_rendered as u64;
        sum_voxel_clusters += gs.voxel_clusters_visible as u64;
        sum_root_early_term += gs.root_early_term_clusters as u64;
        sum_sw_early_z_rej += gs.sw_bricks_early_z_rejected as u64;
        sum_sw_traced_px += gs.sw_bricks_traced_pixels as u64;
        sum_eff_tris_main += gs.effective_cluster_tris_main as u64;
        sum_eff_tris_shadow += gs.effective_cluster_tris_shadow as u64;
        sum_sh_near_cl += gs.shadow_near_clusters as u64;
        sum_sh_far_cl += gs.shadow_far_clusters as u64;
        sum_shadow_bricks += gs.shadow_bricks as u64;
        for (peak, load) in dag_peaks.iter_mut().zip(gs.traversal.queue_demand) {
            for (high, current) in peak.iter_mut().zip(load) {
                *high = (*high).max(current);
            }
        }
        dag_overflow_frames += u32::from(gs.traversal.overflow != 0);
        dag_worst_overflow = dag_worst_overflow.max(gs.traversal.overflow);
        for i in 0..4 {
            shadow_peaks[i] = shadow_peaks[i].max(gs.shadow_jobs[i]);
            shadow_drops[i] += u64::from(gs.shadow_jobs_dropped[i]);
        }
        shadow_requests += u64::from(gs.geom_shadow_requests);
        prefetched += u64::from(gs.geom_prefetched_pages);
        shadow_installs += u64::from(gs.geom_shadow_installs);
        probe_failures += u64::from(gs.geom_feedback_probe_failures);
        peak_tiles = peak_tiles.max(gs.svt_io.pending);
        peak_ready = peak_ready.max(gs.svt_io.ready_bytes);
        vt_probe_failures += u64::from(gs.svt_feedback_probe_failures);
        peak_bias = peak_bias.max(gs.svt_residency_mip_bias);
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
        for ((sum, peak), count) in page_sums.iter_mut().zip(&mut page_peaks).zip(demand) {
            *sum += u64::from(count);
            *peak = (*peak).max(count);
        }
        overflow_frames += u32::from(gs.shadow_retried);
        sum_mat_pixels += gs.material_pixels_binned as u64;
        if geometry.raster_audit {
            fixed_opaque_frames += u32::from(gs.fixed_opaque_surfaces);
            for (sum, count) in raster_work.iter_mut().zip(gs.raster_work) {
                *sum += u64::from(count);
            }
        }
        for (sum, count) in sum_bin_pixels.iter_mut().zip(gs.material_bin_pixels) {
            *sum += u64::from(count);
        }
        Ok(())
    };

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
    let mut animation_events = 0usize;
    let (mut tasks, mut samples, mut cache_hits, mut max_depth) = (0u64, 0u64, 0u64, 0usize);
    for f in 0..frames {
        let progress = f as f32 / frames.max(1) as f32;
        let cel = clock.publish_daylight(
            &mut engine.world,
            engine.hour_override,
            engine.day_cycle_enabled,
            input,
        );
        let (eye, target) = crate::packages::scene_view(&scene, &engine, progress);
        let offset = jitter(f, width, height);
        let cam = make_camera(
            scene.camera(),
            (eye, target),
            [width, height],
            [width, height],
            &cel,
            offset,
        );

        let lens = streaming.as_ref().map(|_| cam.clone());
        let out = engine.step_frame(cam, input, false, None, cel.phase)?;
        if let (Some(report), Some(cam)) = (&mut streaming, lens) {
            let view = crate::stream_report::View::rendered(&cam, out.rendered_view);
            report.record(out.time.frame_id, &engine.world, view, None)?;
        }
        if f > 0 {
            record_render(&out.metrics, f - 1)?;
        }
        let events = engine
            .world
            .resource::<engine_runtime::AnimationEvents>()
            .unwrap();
        debug_assert_eq!(events.frame_id, out.time.frame_id);
        animation_events += events.entries.len();
        if let Some(report) = &mut report {
            report.collect()?;
        }
        for actor in engine.npcs() {
            let row = if let Some(&row) = actor_rows.get(&actor.entity) {
                row
            } else {
                let row = visited.len();
                actor_rows.insert(actor.entity, row);
                visited.push((0, 0, 0));
                row
            };
            let (mask, revision, update) = &mut visited[row];
            if *update != actor.uaf.last_update.revision {
                *update = actor.uaf.last_update.revision;
                let age = actor.uaf.display_age_s();
                display_age.0 += f64::from(age);
                display_age.1 += 1;
                display_age.2 = display_age.2.max(age);
            }
            let stats = &actor.uaf.last_evaluation;
            if stats.revision != *revision {
                *revision = stats.revision;
                tasks += stats.task_count as u64;
                samples += stats.samples as u64;
                cache_hits += stats.cache_hits as u64;
                max_depth = max_depth.max(stats.blend_depth);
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
        for (samples, value) in stages.iter_mut().zip([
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
        sum_gt += out.gt_ms as f64;
        sum_contacts += out.contacts_this_frame as u64;
        poses += engine.evaluated_poses as u64;
        pose_counts.push(engine.evaluated_poses);
        let published = engine.pose_publication();
        joints[0] += published.solved_joints as u64;
        joints[1] += published.total_joints as u64;
        for (total, value) in
            publication
                .iter_mut()
                .zip([published.written, published.restored, published.reused])
        {
            *total += value as u64;
        }
        reused += engine.extraction_cache.reused_items as u64;
        let a = engine.agent_counts();
        for (sum, v) in agents.iter_mut().zip([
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
            pages
                .iter_mut()
                .zip([stats.created, stats.updated, stats.retired, stats.shared])
        {
            *sum += value;
        }
        let stream = engine.world.last_streaming_stats;
        horizon = (
            horizon.0.min(stream.proxy_horizon_m),
            horizon.1.max(stream.proxy_horizon_m),
        );
        proxies = (
            proxies.0.min(stream.proxy_chunks),
            proxies.1.max(stream.proxy_chunks),
        );
        peak_blocks = peak_blocks.max(engine.world.arena().used_blocks_count());
        peak_rows = peak_rows.max(stream.committed_entities);
        staged += u64::from(stream.staged_entities);
        peak_reads = peak_reads.max(stream.pending_reads);
        building_frames += stream.pending_builds;
        prepared += stream.prepared_chunks as u64;
        max_deferred = max_deferred.max(engine.world.last_streaming_stats.deferred_transitions);
        sum_migrations += engine.world.last_streaming_stats.migrations_this_frame as u64;
        sum_chunks_loaded += engine.world.last_streaming_stats.chunks_loaded_this_frame as u64;
        sum_chunks_unloaded += engine.world.last_streaming_stats.chunks_unloaded_this_frame as u64;
    }
    // Wait for all in-flight pipelined frames to complete on GPU before stopping the benchmark clock!
    engine.flush_gpu()?;

    let wall_s = t0.elapsed().as_secs_f64();
    let resolve = &engine.reconstruction;
    if let Some(name) = resolve.name() {
        let evaluations = resolve.evaluations() - resolved_before;
        println!(
            "Reconstruction  {name} {:?} {}x{} -> {}x{} | evaluations={evaluations}/{frames} | failed={}",
            resolve.request.quality,
            resolve.input[0],
            resolve.input[1],
            resolve.output[0],
            resolve.output[1],
            resolve.failed()
        );
        anyhow::ensure!(
            !resolve.failed() && evaluations == u64::from(frames),
            "incomplete reconstruction during benchmark"
        );
    }
    let last = engine.render_thread.latest_metrics();
    record_render(last, frames - 1)?;
    let last_stream = &last.gpu_stream;
    let vt = last_stream.svt_io;
    println!(
        "VTEX IO         startup={} source={} full={} requested={} pending={} ready={} peak_pending={peak_tiles} peak_ready_bytes={peak_ready} failed={} expired={}",
        vt.startup_bytes,
        vt.source_bytes,
        vt.full_tile_bytes,
        vt.submitted_tiles,
        vt.pending,
        vt.ready,
        vt.failed_tiles,
        vt.expired_tiles
    );
    let last_rdg = &last.rdg;
    let last_skel_foliage = last.skeletal_foliage_entities;
    if let Some(report) = streaming {
        report.finish()?;
    }
    if let Some(report) = memory {
        report.finish(first_frame + u64::from(frames))?;
        // The full walk happens once, after timing and GPU retirement.
        let inventory = engine.render_thread.allocation_report()?;
        println!(
            "GPU after flush requirements={} B padding={} B occupied={} B unused={} B blocks={} B",
            inventory.stats.live.bytes,
            inventory.padding_bytes,
            inventory.occupied_bytes,
            inventory.unused_block_bytes,
            inventory.stats.block_capacity_bytes
        );
    }
    crate::memory_report::summary(&last.gpu_memory);
    for (lane, stats) in engine.io.stats() {
        println!(
            "IO {lane} | submitted={} ready={} failed={} cancelled={} backpressure={} outstanding={} bytes={} reserved={}",
            stats.submitted,
            stats.completed,
            stats.failed,
            stats.cancelled,
            stats.rejected,
            stats.outstanding,
            stats.bytes_read,
            stats.reserved_bytes
        );
    }
    let n = frames.max(1) as f64;
    if geometry.raster_audit {
        let [
            tris,
            boxes,
            sw,
            sw_lost,
            mask,
            cut,
            hw,
            hw_lost,
            base,
            pixels,
            ops,
            maps,
            waves,
            programs,
        ] = raster_work.map(|v| v as f64 / n);
        println!(
            "Raster audit per frame (instrumented)   SW triangles={tris:.0} box_samples={boxes:.0} covered={sw:.0} lost={sw_lost:.0} | HW masked={mask:.0} clipped={cut:.0} covered={hw:.0} lost={hw_lost:.0}"
        );
        println!(
            "Material audit per frame   uniform_tint={base:.0} interpreted={pixels:.0} graph_ops={ops:.0} graph_maps={maps:.0} active_waves={waves:.0} distinct_programs/wave={:.2} fixed_opaque_tlas_frames={fixed_opaque_frames}",
            if waves > 0. { programs / waves } else { 0. }
        );
    }
    println!(
        "Geometry feedback shadow_only={shadow_requests} shadow_installs={shadow_installs} prefetched={prefetched} failed_probes={probe_failures} vt_failed_probes={vt_probe_failures}"
    );
    println!(
        "Shadow jobs [VSM/far bricks, VSM/far tris] peaks={shadow_peaks:?} dropped={shadow_drops:?} overflow_frames={overflow_frames}"
    );
    println!(
        "UAF             : {:.1} graph evaluations/frame | {animation_events} notifies",
        poses as f64 / n
    );
    println!(
        "UAF publication : written/restored/reused per frame {:.1?}",
        publication.map(|count| count as f64 / n)
    );
    println!(
        "UAF joints      : solved/available per frame {:.1?}",
        joints.map(|count| count as f64 / n)
    );
    if !pose_counts.is_empty() && display_age.1 > 0 {
        pose_counts.sort_unstable();
        println!(
            "UAF cadence     : evaluations min/p95/max {}/{}/{} | display age mean/max {:.2}/{:.2} ms",
            pose_counts[0],
            pose_counts[(pose_counts.len() * 95).div_ceil(100) - 1],
            pose_counts[pose_counts.len() - 1],
            1000. * display_age.0 / display_age.1 as f64,
            1000. * display_age.2
        );
    }
    print!("NDAG queue peaks [main,retest]");
    for (label, pair) in [
        "nodes", "ranges", "hw_tri", "sw_tri", "hw_brick", "sw_brick",
    ]
    .into_iter()
    .zip(dag_peaks)
    {
        print!(" {label}={pair:?}");
    }
    println!(" overflow_frames={dag_overflow_frames} worst={dag_worst_overflow}");
    print!("NDAG totals    ");
    for (name, counter) in traversal {
        print!(" {name}={counter}");
    }
    println!();
    if poses != 0 {
        println!(
            "UAF VM          : {:.2} tasks/pose | {:.2} samples/pose | {cache_hits} cache hits | peak blend depth {max_depth}",
            tasks as f64 / poses as f64,
            samples as f64 / poses as f64
        );
    }
    if !visited.is_empty() {
        let counts = engine_uaf::AnimState::ALL.map(|state| {
            let n = visited
                .iter()
                .filter(|&&(v, ..)| v & (1 << state.id()) != 0)
                .count();
            format!("{state:?} {n}")
        });
        let hits = visited
            .iter()
            .filter(|&&(v, ..)| v & (1 << 15) != 0)
            .count();
        println!(
            "Animation actors: {} | Hit {hits} / {}",
            counts.join(" | "),
            visited.len()
        );
    }
    println!(
        "Agent sets      : full/reduced/background/dormant, checked/cold/background ticks, physics/animation/mover/AI per frame {:.1?}",
        agents.map(|v| v as f64 / frames as f64)
    );
    println!(
        "World proxies   : horizon {:.1}..{:.1} m | resident {}..{} cells | peak blocks {}/{}",
        horizon.0,
        horizon.1,
        proxies.0,
        proxies.1,
        peak_blocks,
        engine.world.arena().total_blocks()
    );
    println!(
        "World streaming : workers {} | peak reads {peak_reads} | peak rows {peak_rows}/{} | staged {staged} | unfinished build frames {building_frames}",
        sc.io_workers, sc.max_spawns_per_frame
    );
    println!(
        "World cache     : Static items reused {}/f | async chunks {prepared} | peak deferred {max_deferred} | pending {}",
        reused / frames as u64,
        engine.world.last_streaming_stats.deferred_transitions
    );
    println!(
        "RenderWorld     : Pages created {} | updated {} | retired {} | shared {:.1}/f | live {}",
        pages[0],
        pages[1],
        pages[2],
        pages[3] as f64 / frames as f64,
        engine.extraction_cache.render_world.page_count()
    );
    for (label, mut samples) in [
        "Physics receive",
        "Physics solve (async)",
        "Query sync (GT)",
        "Streaming + ECS + bodies",
        "Named scene systems",
        "Agent controllers",
        "Animation + skinning",
        "Migration",
        "Snapshot extraction",
    ]
    .into_iter()
    .zip(stages)
    {
        samples.sort_unstable_by(f32::total_cmp);
        let mean = samples.iter().sum::<f32>() / n as f32;
        let p95 = samples
            .get((samples.len() * 95).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or_default();
        println!("CPU {label:<24} mean={mean:.3} ms p95={p95:.3} ms");
    }
    let wall_fps = n / wall_s;
    let avg_gt = sum_gt / n;
    let avg_rt = sum_rt / n;
    let avg_rhi = sum_rhi / n;
    let avg_gpu_wait = sum_gpu_wait / n;
    let net_hiz_culled = sum_hiz_culled.saturating_sub(sum_hiz_recovered);
    let hiz_cull_pct = if sum_frustum_vis > 0 {
        (net_hiz_culled as f64 * 100.0) / sum_frustum_vis as f64
    } else {
        0.0
    };
    let vsm_hit_pct = if sum_vsm_req > 0 {
        (sum_vsm_hits as f64 * 100.0) / sum_vsm_req as f64
    } else {
        0.0
    };
    println!(
        "=== Benchmark Results ({frames} frames, pipelined GT||RT||RHI||GPU, zero readback) ==="
    );
    println!(
        "Wall Throughput : {:.1} FPS ({:.2} ms/frame over {:.2}s)",
        wall_fps,
        wall_s * 1000.0 / n,
        wall_s
    );
    println!(
        "Stage Timings   : GT {:.2} ms | RT {:.2} ms | RHI submit {:.2} ms | GPU slot-wait {:.2} ms",
        avg_gt, avg_rt, avg_rhi, avg_gpu_wait
    );
    println!(
        "GPU System Graph: Nodes {}/{} (culled {}) | Barriers {} (Img {} + Buf {} + Alias {}, R->R Saved {}, Sync2Fold {}->{}) | SplitEvents {} | MergedRP {} | AsyncCompute {} passes ({} batches, {} fork/join) | TransientVRAM Saved {:.2} MiB",
        last_rdg.executed_passes,
        last_rdg.total_declared_passes,
        last_rdg.culled_dead_passes,
        last_rdg.generated_barriers,
        last_rdg.generated_image_barriers,
        last_rdg.generated_buffer_barriers,
        last_rdg.generated_aliasing_barriers,
        last_rdg.merged_read_barriers_saved,
        last.rhi.barriers_input,
        last.rhi.barriers_submitted,
        last_rdg.split_barrier_events,
        last_rdg.merged_render_passes,
        last_rdg.async_compute_passes,
        last_rdg.submit_batches,
        last_rdg.cross_queue_forks,
        last_rdg.transient_heap_saved_bytes as f64 / (1024.0 * 1024.0),
    );
    println!(
        "GPU candidates  : {:.3}M tris/f after HLOD (NDAG {:.3}M + indexed {:.3}M)",
        (clustered_candidates + indexed_candidates) as f64 / n / 1e6,
        clustered_candidates as f64 / n / 1e6,
        indexed_candidates as f64 / n / 1e6
    );
    println!(
        "Main submitted  : {:.3}M tris/f (NDAG {:.3}M + indexed {:.3}M), voxel bricks counted separately",
        (sum_eff_tris_main + indexed_main) as f64 / n / 1e6,
        sum_eff_tris_main as f64 / n / 1e6,
        indexed_main as f64 / n / 1e6
    );
    println!(
        "Two-Pass Hi-Z   : FrustumVis {:.0}/f | Pass1 Culled {:.0}/f | Pass2 Recovered {:.0}/f | Net Occluded {:.1}%",
        sum_frustum_vis as f64 / n,
        sum_hiz_culled as f64 / n,
        sum_hiz_recovered as f64 / n,
        hiz_cull_pct
    );
    let cl_net_hiz = sum_tri_cl_hiz.saturating_sub(sum_tri_cl_rec);
    let cl_total_cand = sum_tri_cl_p1 + sum_tri_cl_hiz;
    let cl_hiz_pct = if cl_total_cand > 0 {
        (cl_net_hiz as f64 * 100.0) / cl_total_cand as f64
    } else {
        0.0
    };
    println!(
        "Nanite DAG+BVH8 : VK_EXT_mesh_shader={} | DAG Assets {} (NDAG Cache: {} hits / {} misses, warmup {:.2}s) | {} insts | BVH8 Nodes {:.0}/f (Hi-Z Culled {:.0}/f) | DAG Groups {:.0}/f",
        if last_stream.mesh_shader_active {
            "ACTIVE"
        } else {
            "FALLBACK"
        },
        last_stream.dag_assets_baked,
        last_stream.dag_cache_hits,
        last_stream.dag_cache_misses,
        warmup_s,
        last_stream.dag_instances_active,
        sum_bvh_nodes as f64 / n,
        sum_bvh_hiz_culled as f64 / n,
        sum_dag_groups as f64 / n,
    );
    let sw_total_px = sum_sw_early_z_rej + sum_sw_traced_px;
    let sw_early_z_pct = if sw_total_px > 0 {
        (sum_sw_early_z_rej as f64 * 100.0) / sw_total_px as f64
    } else {
        0.0
    };
    println!(
        "Meshlet+Bricks  : TriMeshlets {:.0}/f (SW MicroTri {:.0}/f, Hi-Z Culled {:.0}/f, Rec {:.0}/f, Net {:.1}%) | VoxelClusters {:.0}/f (O(1) RootEarlyTerm {:.0}/f) -> 4x4x4 Bricks HW {:.0} + SW {:.0}/f (Depth-Bucket Early-Z {:.1}%)",
        (sum_tri_cl_p1 + sum_tri_cl_rec) as f64 / n,
        sum_soft_tri_cl as f64 / n,
        sum_tri_cl_hiz as f64 / n,
        sum_tri_cl_rec as f64 / n,
        cl_hiz_pct,
        sum_voxel_clusters as f64 / n,
        sum_root_early_term as f64 / n,
        sum_voxel_bricks as f64 / n,
        sum_soft_bricks as f64 / n,
        sw_early_z_pct,
    );
    let [resident, selected, rejected] = light_sum.map(|v| v as f64 / n);
    println!(
        "Light selection   resident {resident:.1}/f, submitted {selected:.1}/f, over budget {rejected:.1}/f | peaks {peak_lights:?}"
    );
    let [
        pages,
        rows,
        indexed,
        aggregates,
        saved,
        warm,
        reused,
        patches,
        _,
        transition,
        _,
    ] = blocks.map(|v| v as f64 / n);
    let [poses, triangles, plants, _] = wind.map(|v| v as f64 / n);
    println!(
        "Ray wind        : {poses:.2} poses/f | {triangles:.0} triangles/f | {plants:.1} placements/f | {} cold builds",
        wind[3]
    );
    println!(
        "Static blocks   : {pages:.1} pages/f | {rows:.0} rows/f (indexed {indexed:.0}) | HLOD {aggregates:.1}/f saved {saved:.0} rows/f | warm {warm:.1}/f | reused {reused:.0}/f patched {patches:.1}/f | {} switches | crossfade {transition:.1} extra rows/f, {} skipped frames",
        blocks[8], blocks[10]
    );
    println!(
        "GPUScene+SVT    : DirtyPatches {:.0}/f of {:.0} live instances/f | peak traditional {peak_traditional} | SVT MipBias {:.2}",
        sum_dirty_patches as f64 / n,
        sum_instances as f64 / n,
        last_stream.svt_residency_mip_bias,
    );
    println!(
        "DAG Tris Drawn  : Main {:.2}M tris/f | Shadow {:.2}M tris/f (VSM {:.0} + Far {:.0} meshlets + {:.0} Voxel Bricks/f)",
        (sum_eff_tris_main as f64 / n) / 1e6,
        (sum_eff_tris_shadow as f64 / n) / 1e6,
        sum_sh_near_cl as f64 / n,
        sum_sh_far_cl as f64 / n,
        sum_shadow_bricks as f64 / n,
    );
    let total_scr_px = (width as f64) * (height as f64);
    let shaded_pct = (sum_mat_pixels as f64 / n) * 100.0 / total_scr_px.max(1.0);
    println!(
        "Vis64+PixelBins : Per-Pixel Shading Bins={} | Shaded {:.0} px/f ({:.1}% screen, 100% SIMD) [PBR {:.0}k | Toon {:.0}k | Fol {:.0}k | Wat {:.0}k | Em {:.0}k | Ter {:.0}k | PBR extended {:.0}k] | Meshes {} | Materials {} | VT {}",
        if last_stream.vis64_deferred_material_active {
            "ACTIVE"
        } else {
            "OFF"
        },
        sum_mat_pixels as f64 / n,
        shaded_pct,
        (sum_bin_pixels[0] as f64 / n) / 1e3,
        (sum_bin_pixels[1] as f64 / n) / 1e3,
        (sum_bin_pixels[2] as f64 / n) / 1e3,
        (sum_bin_pixels[3] as f64 / n) / 1e3,
        (sum_bin_pixels[4] as f64 / n) / 1e3,
        (sum_bin_pixels[5] as f64 / n) / 1e3,
        (sum_bin_pixels[engine_render_core::layout::MATERIAL_PBR_EXTENDED] as f64 / n) / 1e3,
        last_stream.pooled_meshes,
        last_stream.pooled_materials,
        last_stream.virtual_textures_registered,
    );
    let [centers, candidates, filtered, stochastic] = light_work.map(|v| v as f64);
    if centers > 0. {
        println!(
            "Local light tiles  sampled={:.1}/f candidates={:.2}/center filtered={:.2}% stochastic={:.2}%",
            centers / n,
            candidates / centers,
            100. * filtered / centers,
            100. * stochastic / centers
        );
    }
    if specular_reuse[0] > 0 {
        let [fresh, temporal, spatial, reused] = specular_reuse.map(|v| v as f64 / n);
        println!(
            "ReSTIR reflection fresh={fresh:.1}/f temporal={temporal:.1} spatial={spatial:.1} reused={reused:.1}"
        );
    }
    if mega_work[0] != 0 {
        let [cells, queries, holes, accepted] = mega_work.map(|v| v as f64 / n);
        let [blocked, clear, hw, contact] = mega_traversal.map(|v| v as f64 / n);
        println!(
            "MegaLights rays   screen_occluded={blocked:.1} screen_clear={clear:.1} hardware={hw:.1} contact={contact:.1}"
        );
        let [guided, visible, hidden, merged] = mega_guidance.map(|v| v as f64 / n);
        println!(
            "MegaLights work  {cells:.0} cells, {queries:.0} shadow queries, {holes:.0} holes, {accepted:.0} supported ({:.2}%) per frame",
            100. * accepted / (accepted + holes).max(1.)
        );
        println!(
            "MegaLights guide receivers={guided:.1}/f visible={visible:.1} suppressed={hidden:.1} merged={merged:.1}"
        );
    }
    if direct_history[0] > 0 {
        let [fresh, reused, bicubic, recovered] = direct_history.map(|v| v as f64 / n);
        println!(
            "Direct history    fresh={fresh:.1}/f reused={reused:.1} bicubic={bicubic:.1} recovered={recovered:.1}"
        );
    }
    if gather_history[0] > 0 {
        let [fresh, reused, fast, limited] = gather_history.map(|v| v as f64 / n);
        println!(
            "Gather history    fresh={fresh:.1}/f reused={reused:.1} fast={fast:.1} limited={limited:.1}"
        );
    }
    if gi_traversal.iter().any(|&v| v > 0) {
        let [
            screen,
            first,
            resume,
            reproject,
            bounce,
            hw_bounce,
            world_screen,
            world_hw,
        ] = gi_traversal.map(|v| v as f64 / n);
        println!(
            "GI traversal      screen_hit={screen:.1} hardware={first:.1} resume={resume:.1} reproject={reproject:.1} bounce={bounce:.1} hardware_bounce={hw_bounce:.1} world_screen={world_screen:.1} world_hardware={world_hw:.1}"
        );
    }
    if hit_lighting[0] != 0 {
        let [receivers, candidates, overflow, eligible, selected] =
            hit_lighting.map(|x| x as f64 / n);
        println!(
            "GI hit lighting   receivers={receivers:.1}/f candidates={candidates:.1} sampled_tail={overflow:.1} shadowed={eligible:.1} selected={selected:.1}"
        );
    }
    if world_cache[15] != 0 || world_cache[0] != 0 {
        let [
            lookups,
            hits,
            parents,
            rejected,
            steps,
            contended,
            full,
            no_data,
            new,
            expired,
            live,
            screen,
            surface,
            shaded,
            sky,
            rays,
        ] = world_cache.map(|x| x as f64 / n);
        println!(
            "World cache hash  lookups={lookups:.1}/f hits={hits:.1} ({:.2}%) parent={parents:.1} rejected={rejected:.1} reads={:.3}/lookup",
            100. * hits / lookups.max(1.),
            steps / lookups.max(1.)
        );
        println!(
            "World cache pool  live={live:.1}/f new={new:.1} retired={expired:.1} other_key={contended:.1} bucket_full={full:.1} data_full={no_data:.1}"
        );
        println!(
            "Gather per frame  rays={rays:.1} screen={screen:.1} surface={surface:.1} shaded={shaded:.1} radiance={:.1} environment={sky:.1}",
            directional[7] as f64 / n
        );
    }
    if directional[0] != 0 {
        let [
            marked,
            ready,
            traced,
            new,
            screen,
            world,
            sky,
            gather,
            reflections,
        ] = directional.map(|x| x as f64 / n);
        println!(
            "Radiance cache    marked={marked:.1}/f ready_before={ready:.1} updated={traced:.1} cold={new:.1} screen={screen:.1} world={world:.1} sky={sky:.1} gather={gather:.1} reflected={reflections:.1}"
        );
    }
    if probe_coverage[1] != 0 {
        let [marked, pixels, gaps] = probe_coverage.map(|x| x as f64 / n);
        let [surface, history] = probe_recovery.map(|x| x as f64 / n);
        let [duplicates, limited, pairs] = adaptive_allocation.map(|x| x as f64 / n);
        println!(
            "Adaptive probes   duplicate={duplicates:.1} budget_culled={limited:.1} dual_tiles={pairs:.1}"
        );
        println!(
            "Probe fallback    surface={surface:.1} history={history:.1} unresolved={:.1} supported={:.3}%",
            gaps - surface - history,
            100. * (1. - (gaps - surface - history) / pixels.max(1.))
        );
        println!(
            "Probe coverage    marked={marked:.1} receivers={pixels:.1} missing={gaps:.1} coverage={:.3}%",
            100. * (1. - gaps / pixels.max(1.))
        );
    }
    if irradiance[0] > 0 {
        let [
            marked,
            ready,
            updated,
            cold,
            screen,
            world,
            sky,
            base,
            detail,
            stalls,
            pages,
            moved,
            invalid,
            pixels,
            missing,
        ] = irradiance.map(|v| v as f64 / n);
        println!(
            "Irradiance field  marked={marked:.1} ready_before={ready:.1} updated={updated:.1} cold={cold:.1} screen={screen:.1} world={world:.1} sky={sky:.1}"
        );
        println!(
            "Irradiance pages  base_rays={base:.1} fine_rays={detail:.1} stalls={stalls:.1} live={pages:.1} relocated={moved:.1} invalid={invalid:.1} pixels={pixels:.1} missing={missing:.1}"
        );
    }
    if radiance[0] > 0 {
        let [coarse, refined, stalls, pages] = radiance_pages.map(|v| v as f64 / n);
        println!(
            "Radiance pages    base_rays={coarse:.1} fine_rays={refined:.1} stalls={stalls:.1} live={pages:.1} total_misses={} peak_misses={} peak_live={}",
            radiance_pages[2], peak_radiance_pages[0], peak_radiance_pages[1]
        );
        let [split, history, far, quarters, moving, active, mixed] =
            probe_directions.map(|v| v as f64 / n);
        println!(
            "Probe directions  split={split:.1} history={history:.1} far={far:.1} solid_angle_cells={:.1} moving={moving:.1} bins={active:.1} mixed={mixed:.1}",
            quarters * 0.25
        );
        let [primary, adaptive, reused, offers, stored, reflected] =
            radiance.map(|count| count as f64 / n);
        println!(
            "Radiance per frame  main={primary:.1} edge={adaptive:.1} reused={reused:.1} offers={offers:.1} stored={stored:.1} merged={:.1} discarded={:.1} reflected={reflected:.1} disoccluded={:.1}",
            merged as f64 / n,
            offers - stored - merged as f64 / n,
            disoccluded as f64 / n
        );
    }
    println!(
        "VSM Clipmaps    : Req {:.1}/f | Cache Hit {:.1}% | Dirty Updates {:.1}/f | Physical Pool {}/256",
        sum_vsm_req as f64 / n,
        vsm_hit_pct,
        sum_vsm_dirty as f64 / n,
        last_stream.vsm_pool_used
    );
    println!(
        "Nanite Skinning : 12-Bone Hierarchical Dual-Frame Foliage {} instances | GPU Zero-Flatten Assemblies {} insts ({} shared part slots)",
        last_skel_foliage, last_stream.assembly_instances_active, last_stream.assembly_parts_shared,
    );
    println!(
        "Page activity   [NDAG requests, uploads, pending, VT requests, uploads, resident, misses, evictions] mean={:.2?} peak={page_peaks:?} peakMipBias={peak_bias:.3}",
        page_sums.map(|sum| sum as f64 / n)
    );
    let pool_bytes = u64::from(last_stream.geom_root_pages_capacity)
        * engine_assets::ROOT_PAGE_BYTES as u64
        + u64::from(last_stream.geom_stream_pages_capacity)
            * engine_assets::STREAMING_PAGE_BYTES as u64;
    println!(
        "GPU Streaming   : BC7/BC5 SVT Tiles {}/{} (hits {}, mipBias {:.2}) | NDAG v12 GeomPages Root {}/{} + Stream {}/{} (active {}, streamed {}, retired {}, evicted {}, ioPend {}, VRAM slots {:.1}/{:.1} MiB, stream payload {:.1} MiB)",
        last_stream.svt_tiles_resident,
        last_stream.svt_tiles_capacity,
        last_stream.svt_cache_hits,
        last_stream.svt_residency_mip_bias,
        last_stream.geom_root_pages_resident,
        last_stream.geom_root_pages_capacity,
        last_stream.geom_stream_pages_resident,
        last_stream.geom_stream_pages_capacity,
        last_stream.geom_active_used_pages,
        last_stream.geom_total_pages_streamed,
        last_stream.geom_total_pages_retired,
        last_stream.geom_total_pages_evicted,
        last_stream.geom_io_pending,
        last_stream.geom_resident_vram_bytes as f64 / (1024.0 * 1024.0),
        pool_bytes as f64 / (1024.0 * 1024.0),
        last_stream.geom_total_streamable_bytes as f64 / (1024.0 * 1024.0),
    );
    println!(
        "Streaming/Sim   : Migrations {} | Chunks Loaded {} / Unloaded {} | Physics Contacts {}",
        sum_migrations, sum_chunks_loaded, sum_chunks_unloaded, sum_contacts
    );
    if let Some(report) = report {
        report.finish(frames)?;
    }
    Ok(())
}
