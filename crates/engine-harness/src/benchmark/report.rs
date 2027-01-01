mod geometry;
mod lighting;

use super::stats::{CpuSimAccum, RenderAccum};
use crate::{mib, p95_index};

fn ratio_pct(num: u64, denom: u64) -> f64 {
    if denom > 0 {
        (num as f64 * 100.0) / denom as f64
    } else {
        0.0
    }
}

fn per_frame<const N: usize>(totals: [u64; N], n: f64) -> [f64; N] {
    totals.map(|v| v as f64 / n)
}

pub(super) fn print_header(
    engine: &engine_runtime::EngineRuntime,
    [width, height]: [u32; 2],
    boot_s: f32,
) {
    if let Some(cache) = engine
        .world
        .resource::<engine_world::static_scene::ReductionCache>()
    {
        println!(
            "HLOD templates  hits={} misses={} rejected={} write_errors={}",
            cache.hits, cache.misses, cache.rejected, cache.write_errors
        );
    }
    let sc = engine.world.config();
    let st = engine.world.last_streaming_stats;
    println!(
        "Scene built in {:.2}s | GPU: {} | {}x{} | Entities: {} | NPCs: {} | Blocks: {}/{}",
        boot_s,
        engine.render_thread.device_name,
        width,
        height,
        st.total_entities,
        engine.agent_ids().len(),
        engine.world.arena().used_blocks_count(),
        engine.world.arena().total_blocks(),
    );
    let sim = engine.simulation();
    println!(
        "Module Activation (m)      physics body {}/{} query {}/{} | animation {}/{} | mover {}/{} | AI {}/{} | background {}",
        sim.physics.body.enter_m,
        sim.physics.body.exit_m,
        sim.physics.query.enter_m,
        sim.physics.query.exit_m,
        sim.animation.active.enter_m,
        sim.animation.active.exit_m,
        sim.mover.active.enter_m,
        sim.mover.active.exit_m,
        sim.ai.enter_m,
        sim.ai.exit_m,
        sim.background_ai_m,
    );
    println!(
        "Streaming Config: Cell {:.0}m | LoadRange {:.0}m (+{:.0}m preload) | HLOD Horizon {:.0}m | Cells A:{} L:{} U:{} | FastGeo {}p/{}c/{}i/{}col",
        sc.chunk_size_m,
        sc.loading_range_m,
        sc.preload_margin_m,
        st.hlod_horizon_m,
        st.activated_chunks,
        st.loaded_chunks,
        st.unloaded_blueprints,
        st.fast_geo_pages,
        st.fast_geo_clusters,
        st.fast_geo_instances,
        st.fast_geo_colliders,
    );
}

pub(super) struct SummaryParams {
    pub(super) size: [u32; 2],
    pub(super) frames: u32,
    pub(super) warmup_s: f32,
    pub(super) wall_s: f64,
    pub(super) raster_audit: bool,
}

/// Sample the live world and I/O queues before any post-measurement drain.
pub(super) fn print_simulation(
    engine: &engine_runtime::EngineRuntime,
    last: &engine_runtime::RenderThreadMetrics,
    cpu: &mut CpuSimAccum,
    frames: u32,
) {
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
    print_world(engine, cpu, frames);
    geometry::print_higen(engine, &last.gpu_stream);
}

pub(super) fn print_summary(
    last: &engine_runtime::RenderThreadMetrics,
    r: &RenderAccum,
    cpu: &mut CpuSimAccum,
    params: SummaryParams,
) {
    let n = f64::from(params.frames);
    print_workload(r, cpu, n, params.raster_audit);
    print_timings(last, r, cpu, &params, n);
    geometry::print_geometry(&last.gpu_stream, r, &params, n);
    lighting::print_lighting_summary(r, n);
    geometry::print_residency(last, r, cpu, n);
}

fn print_workload(r: &RenderAccum, cpu: &mut CpuSimAccum, n: f64, raster_audit: bool) {
    if raster_audit {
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
        ] = per_frame(r.raster_work, n);
        println!(
            "Raster audit per frame (instrumented)   SW triangles={tris:.0} box_samples={boxes:.0} covered={sw:.0} lost={sw_lost:.0} | HW masked={mask:.0} clipped={cut:.0} covered={hw:.0} lost={hw_lost:.0}"
        );
        println!(
            "Material audit per frame   uniform_tint={base:.0} interpreted={pixels:.0} graph_ops={ops:.0} graph_maps={maps:.0} active_waves={waves:.0} distinct_programs/wave={:.2} fixed_opaque_tlas_frames={}",
            if waves > 0. { programs / waves } else { 0. },
            r.fixed_opaque_frames,
        );
    }
    println!(
        "Geometry feedback shadow_only={} shadow_installs={} prefetched={} failed_probes={} vt_failed_probes={}",
        r.shadow_requests, r.shadow_installs, r.prefetched, r.probe_failures, r.vt_probe_failures
    );
    println!(
        "Shadow jobs [VSM/far bricks, VSM/far tris] peaks={:?} dropped={:?} overflow_frames={}",
        r.shadow_peaks, r.shadow_drops, r.overflow_frames
    );
    println!(
        "UAF             : {:.1} graph evaluations/frame | {} notifies",
        cpu.poses as f64 / n,
        cpu.animation_events
    );
    println!(
        "UAF publication : written/aliased/restored/reused per frame {:.1?}",
        per_frame(cpu.publication, n)
    );
    println!(
        "UAF joints      : solved/available per frame {:.1?}",
        per_frame(cpu.joints, n)
    );
    if !cpu.pose_counts.is_empty() && cpu.display_age.1 > 0 {
        cpu.pose_counts.sort_unstable();
        println!(
            "UAF cadence     : evaluations min/p95/max {}/{}/{} | display age mean/max {:.2}/{:.2} ms",
            cpu.pose_counts[0],
            cpu.pose_counts[p95_index(cpu.pose_counts.len())],
            cpu.pose_counts[cpu.pose_counts.len() - 1],
            1000. * cpu.display_age.0 / cpu.display_age.1 as f64,
            1000. * cpu.display_age.2
        );
    }
    print!("NDAG queue peaks [main,retest]");
    for (label, pair) in [
        "nodes", "ranges", "hw_tri", "sw_tri", "hw_brick", "sw_brick",
    ]
    .into_iter()
    .zip(r.dag_peaks)
    {
        print!(" {label}={pair:?}");
    }
    println!(
        " overflow_frames={} worst={}",
        r.dag_overflow_frames, r.dag_worst_overflow
    );
    print!("NDAG totals    ");
    for (name, counter) in r.traversal() {
        print!(" {name}={counter}");
    }
    println!();
    if cpu.poses != 0 {
        println!(
            "UAF VM          : {:.2} tasks/pose | {:.2} samples/pose | {} cache hits | peak blend depth {}",
            cpu.tasks as f64 / cpu.poses as f64,
            cpu.samples as f64 / cpu.poses as f64,
            cpu.cache_hits,
            cpu.max_depth
        );
    }
    if !cpu.visited.is_empty() {
        println!(
            "Animation actors: {}",
            engine_runtime::format_visited_anim_states(&cpu.visited)
        );
    }
}

fn print_world(engine: &engine_runtime::EngineRuntime, cpu: &mut CpuSimAccum, frames: u32) {
    let sc = engine.world.config();
    let n = f64::from(frames);
    println!(
        "Agent sets      : full/reduced/background/dormant, checked/cold/background ticks, physics/animation/mover/AI per frame {:.1?}",
        cpu.agents.map(|v| v as f64 / n)
    );
    println!(
        "World partition : HLOD horizon {:.1}..{:.1} m | activated {}..{} cells | skipped_scans {} | hlod_warmup_held {} | FastGeo {}p/{}c/{}i ({} compressed) | peak blocks {}/{}",
        cpu.stream.horizon.0,
        cpu.stream.horizon.1,
        cpu.stream.activated_cells.0,
        cpu.stream.activated_cells.1,
        cpu.stream.skipped_updates,
        cpu.stream.hlod_warmup_held,
        engine.world.fast_geo_page_count(),
        engine.world.fast_geo_cluster_count(),
        engine.world.fast_geo_instance_count(),
        engine.world.fast_geo_compressed_cluster_count(),
        cpu.stream.peak_blocks,
        engine.world.arena().total_blocks()
    );
    println!(
        "World streaming : workers {} | peak reads {} | peak rows {}/{} | staged {} | unfinished build frames {}",
        sc.io_workers,
        cpu.stream.peak_reads,
        cpu.stream.peak_rows,
        sc.max_spawns_per_frame,
        cpu.stream.staged,
        cpu.stream.building_frames
    );
    let [stage, publish, toggle, retire] = cpu.stream.peak_layer_ms;
    let [published, toggled, retired] = cpu.stream.peak_layer_rows;
    println!(
        "World layer peaks stage_ms={stage:.3} publish_ms={publish:.3} toggle_ms={toggle:.3} retire_ms={retire:.3} published_rows={published} toggled_rows={toggled} retired_rows={retired} blocking_flushes={}",
        cpu.stream.blocking_flushes
    );
    println!(
        "World cell IO   peak_pending_read_bytes={} peak_ready_bytes={}",
        cpu.stream.peak_pending_read_bytes, cpu.stream.peak_ready_bytes
    );
    println!(
        "World cache     : Static items reused {}/f | async chunks {} | peak deferred {} | pending {}",
        cpu.reused / frames as u64,
        cpu.stream.prepared,
        cpu.stream.max_deferred,
        engine.world.last_streaming_stats.deferred_transitions
    );
    println!(
        "RenderWorld     : Pages created {} | updated {} | retired {} | shared {:.1}/f | live {}",
        cpu.pages[0],
        cpu.pages[1],
        cpu.pages[2],
        cpu.pages[3] as f64 / n,
        engine.extraction_cache.render_world.page_count()
    );
    for (label, samples) in [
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
    .zip(&mut cpu.stages)
    {
        let mean = samples.iter().sum::<f32>() / n as f32;
        let rank = p95_index(samples.len());
        let p95 = *samples.select_nth_unstable_by(rank, f32::total_cmp).1;
        println!("CPU {label:<24} mean={mean:.3} ms p95={p95:.3} ms");
    }
}

fn print_timings(
    last: &engine_runtime::RenderThreadMetrics,
    r: &RenderAccum,
    cpu: &CpuSimAccum,
    params: &SummaryParams,
    n: f64,
) {
    let frames = params.frames;
    let wall_s = params.wall_s;
    let last_rdg = &last.rdg;
    let wall_fps = n / wall_s;
    let avg_gt = cpu.sum_gt / n;
    let avg_rt = r.sum_rt / n;
    let avg_rhi = r.sum_rhi / n;
    let avg_gpu_wait = r.sum_gpu_wait / n;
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
        "GPU System Graph: Nodes {}/{} (culled {}) | Barriers {} (Img {} + Buf {} + Alias {}, R->R Saved {}, Sync2Fold {}->{}) | SplitEvents {} | MergedRP {} (hoisted {}) | AsyncCompute {} + Transfer {} passes ({} batches, {} fork/join) | ParallelRec {} ({} sec) | BindDedup {} | TransientVRAM Saved {:.2} MiB (Img {:.2} + Buf {:.2}, Cache {}/{}){}",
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
        last_rdg.merged_render_passes_hoisted,
        last_rdg.async_compute_passes,
        last_rdg.transfer_passes,
        last_rdg.submit_batches,
        last_rdg.cross_queue_forks,
        last_rdg.parallel_recorded_passes,
        last_rdg.parallel_secondary_cmds,
        last.rhi.bind_calls_saved,
        mib(last_rdg.transient_heap_saved_bytes),
        mib(last_rdg.transient_image_saved_bytes),
        mib(last_rdg.transient_buffer_saved_bytes),
        last_rdg.placed_cache_hits,
        last_rdg.placed_cache_misses,
        if last_rdg.clobber_passes_injected > 0 {
            format!(" | Clobber {}", last_rdg.clobber_passes_injected)
        } else {
            String::new()
        },
    );
}
