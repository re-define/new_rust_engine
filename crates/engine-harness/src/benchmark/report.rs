use super::stats::{CpuSimAccum, RenderAccum};
use crate::{mib, p95_index};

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

pub(super) fn print_summary(
    engine: &engine_runtime::EngineRuntime,
    last: &engine_runtime::RenderThreadMetrics,
    r: &RenderAccum,
    cpu: &mut CpuSimAccum,
    params: SummaryParams,
) {
    let n = f64::from(params.frames);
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
    print_workload(r, cpu, n, params.raster_audit);
    print_world(engine, cpu, params.frames);
    print_timings(last, r, cpu, &params, n);
    print_geometry(&last.gpu_stream, r, &params, n);
    print_lighting_summary(r, n);
    print_residency(engine, last, r, cpu, n);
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
        ] = r.raster_work.map(|v| v as f64 / n);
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
        cpu.publication.map(|count| count as f64 / n)
    );
    println!(
        "UAF joints      : solved/available per frame {:.1?}",
        cpu.joints.map(|count| count as f64 / n)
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
        cpu.agents.map(|v| v as f64 / frames as f64)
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
        cpu.pages[3] as f64 / frames as f64,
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

fn print_geometry(
    last_stream: &engine_runtime::GpuStreamStats,
    r: &RenderAccum,
    params: &SummaryParams,
    n: f64,
) {
    let [width, height] = params.size;
    let warmup_s = params.warmup_s;
    let net_hiz_culled = r.sum_hiz_culled.saturating_sub(r.sum_hiz_recovered);
    let hiz_cull_pct = if r.sum_frustum_vis > 0 {
        (net_hiz_culled as f64 * 100.0) / r.sum_frustum_vis as f64
    } else {
        0.0
    };
    println!(
        "GPU candidates  : {:.3}M tris/f after HLOD (NDAG {:.3}M + indexed {:.3}M)",
        (r.clustered_candidates + r.indexed_candidates) as f64 / n / 1e6,
        r.clustered_candidates as f64 / n / 1e6,
        r.indexed_candidates as f64 / n / 1e6
    );
    println!(
        "Main submitted  : {:.3}M tris/f (NDAG {:.3}M + indexed {:.3}M), voxel bricks counted separately",
        (r.sum_eff_tris_main + r.indexed_main) as f64 / n / 1e6,
        r.sum_eff_tris_main as f64 / n / 1e6,
        r.indexed_main as f64 / n / 1e6
    );
    println!(
        "Two-Pass Hi-Z   : FrustumVis {:.0}/f | Pass1 Culled {:.0}/f | Pass2 Recovered {:.0}/f | Net Occluded {:.1}%",
        r.sum_frustum_vis as f64 / n,
        r.sum_hiz_culled as f64 / n,
        r.sum_hiz_recovered as f64 / n,
        hiz_cull_pct
    );
    let cl_net_hiz = r.sum_tri_cl_hiz.saturating_sub(r.sum_tri_cl_rec);
    let cl_total_cand = r.sum_tri_cl_p1 + r.sum_tri_cl_hiz;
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
        r.sum_bvh_nodes as f64 / n,
        r.sum_bvh_hiz_culled as f64 / n,
        r.sum_dag_groups as f64 / n,
    );
    let sw_total_px = r.sum_sw_early_z_rej + r.sum_sw_traced_px;
    let sw_early_z_pct = if sw_total_px > 0 {
        (r.sum_sw_early_z_rej as f64 * 100.0) / sw_total_px as f64
    } else {
        0.0
    };
    println!(
        "Meshlet+Bricks  : TriMeshlets {:.0}/f (SW MicroTri {:.0}/f, Hi-Z Culled {:.0}/f, Rec {:.0}/f, Net {:.1}%) | VoxelClusters {:.0}/f (O(1) RootEarlyTerm {:.0}/f) -> 4x4x4 Bricks HW {:.0} + SW {:.0}/f (Depth-Bucket Early-Z {:.1}%)",
        (r.sum_tri_cl_p1 + r.sum_tri_cl_rec) as f64 / n,
        r.sum_soft_tri_cl as f64 / n,
        r.sum_tri_cl_hiz as f64 / n,
        r.sum_tri_cl_rec as f64 / n,
        cl_hiz_pct,
        r.sum_voxel_clusters as f64 / n,
        r.sum_root_early_term as f64 / n,
        r.sum_voxel_bricks as f64 / n,
        r.sum_soft_bricks as f64 / n,
        sw_early_z_pct,
    );
    let [resident, selected, rejected] = r.light_sum.map(|v| v as f64 / n);
    println!(
        "Light selection   resident {resident:.1}/f, submitted {selected:.1}/f, over budget {rejected:.1}/f | peaks {:?}",
        r.peak_lights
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
    ] = r.blocks.map(|v| v as f64 / n);
    let [poses, triangles, plants] = r.wind.map(|v| v as f64 / n);
    println!(
        "Ray wind        : {poses:.2} poses/f | {triangles:.0} triangles/f | {plants:.1} placements/f"
    );
    println!(
        "Ray TLAS dyn    : {:.0}/f (peak {} / cap {}) | dropped {}",
        r.ray_dyn_sum as f64 / n,
        r.ray_dyn_peak,
        r.ray_dyn_cap,
        r.ray_dyn_dropped,
    );
    println!(
        "Static blocks   : {pages:.1} pages/f | {rows:.0} rows/f (indexed {indexed:.0}) | HLOD {aggregates:.1}/f saved {saved:.0} rows/f | warm {warm:.1}/f | reused {reused:.0}/f patched {patches:.1}/f | {} switches | crossfade {transition:.1} extra rows/f, {} skipped frames",
        r.blocks[8], r.blocks[10]
    );
    println!(
        "GPUScene+SVT    : DirtyPatches {:.0}/f of {:.0} live instances/f | peak traditional {} | SVT MipBias {:.2}",
        r.sum_dirty_patches as f64 / n,
        r.sum_instances as f64 / n,
        r.peak_traditional,
        last_stream.svt_residency_mip_bias,
    );
    println!(
        "DAG Tris Drawn  : Main {:.2}M tris/f | Shadow {:.2}M tris/f (VSM {:.0} + Far {:.0} meshlets + {:.0} Voxel Bricks/f)",
        (r.sum_eff_tris_main as f64 / n) / 1e6,
        (r.sum_eff_tris_shadow as f64 / n) / 1e6,
        r.sum_sh_near_cl as f64 / n,
        r.sum_sh_far_cl as f64 / n,
        r.sum_shadow_bricks as f64 / n,
    );
    let total_scr_px = (width as f64) * (height as f64);
    let shaded_pct = (r.sum_mat_pixels as f64 / n) * 100.0 / total_scr_px.max(1.0);
    println!(
        "Vis64+PixelBins : Per-Pixel Shading Bins={} | Shaded {:.0} px/f ({:.1}% screen, 100% SIMD) [PBR {:.0}k | Toon {:.0}k | Fol {:.0}k | Wat {:.0}k | Em {:.0}k | Ter {:.0}k | PBR extended {:.0}k] | Meshes {} | Materials {} | VT {}",
        if last_stream.vis64_deferred_material_active {
            "ACTIVE"
        } else {
            "OFF"
        },
        r.sum_mat_pixels as f64 / n,
        shaded_pct,
        (r.sum_bin_pixels[0] as f64 / n) / 1e3,
        (r.sum_bin_pixels[1] as f64 / n) / 1e3,
        (r.sum_bin_pixels[2] as f64 / n) / 1e3,
        (r.sum_bin_pixels[3] as f64 / n) / 1e3,
        (r.sum_bin_pixels[4] as f64 / n) / 1e3,
        (r.sum_bin_pixels[5] as f64 / n) / 1e3,
        (r.sum_bin_pixels[engine_render_api::layout::MATERIAL_PBR_EXTENDED] as f64 / n) / 1e3,
        last_stream.pooled_meshes,
        last_stream.pooled_materials,
        last_stream.virtual_textures_registered,
    );
}

fn print_residency(
    engine: &engine_runtime::EngineRuntime,
    last: &engine_runtime::RenderThreadMetrics,
    r: &RenderAccum,
    cpu: &CpuSimAccum,
    n: f64,
) {
    let last_stream = &last.gpu_stream;
    let last_skel_foliage = last.skeletal_foliage_entities;
    let vsm_hit_pct = if r.sum_vsm_req > 0 {
        (r.sum_vsm_hits as f64 * 100.0) / r.sum_vsm_req as f64
    } else {
        0.0
    };
    println!(
        "VSM Clipmaps    : Req {:.1}/f | Cache Hit {:.1}% | Dirty Updates {:.1}/f | Physical Pool {}/256",
        r.sum_vsm_req as f64 / n,
        vsm_hit_pct,
        r.sum_vsm_dirty as f64 / n,
        last_stream.vsm_pool_used
    );
    println!(
        "Nanite Skinning : 12-Bone Hierarchical Dual-Frame Foliage {} instances | GPU Zero-Flatten Assemblies {} insts ({} shared part slots)",
        last_skel_foliage, last_stream.assembly_instances_active, last_stream.assembly_parts_shared,
    );
    println!(
        "Page activity   [NDAG requests, uploads, pending, VT requests, uploads, resident, misses, evictions] mean={:.2?} peak={:?} peakMipBias={:.3}",
        r.page_sums.map(|sum| sum as f64 / n),
        r.page_peaks,
        r.peak_bias,
    );
    let pool_bytes = last_stream.geom_pool_bytes();
    println!(
        "GPU Streaming   : BC7/BC5 SVT Tiles {}/{} (hits {}, mipBias {:.2}) | NDAG v13 GeomPages Root {}/{} + Stream {}/{} (active {}, streamed {}, retired {}, evicted {}, ioPend {}, VRAM slots {:.1}/{:.1} MiB, stream payload {:.1} MiB)",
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
        mib(last_stream.geom_resident_vram_bytes),
        mib(pool_bytes),
        mib(last_stream.geom_total_streamable_bytes),
    );
    println!(
        "RVT Physical    : Volumes {} | Writers {} | Resident {}/{} tiles | Baked {}/f | Dirty {} | Evicted {} | Invalidations {}",
        last_stream.rvt_volumes,
        last_stream.rvt_writers,
        last_stream.rvt_stats.pages_resident,
        last_stream.rvt_stats.physical_capacity,
        last_stream.rvt_stats.pages_baked_this_frame,
        last_stream.rvt_stats.pages_dirty_pending,
        last_stream.rvt_stats.pages_evicted_this_frame,
        last_stream.rvt_stats.dirty_invalidations_total,
    );
    println!(
        "Nanite Tess     : Clusters {} | Imm Tris {} | Split Patches {} | Vis Patches {} | Patch Tris {} | HZB Occluded {}",
        last_stream.tess_clusters,
        last_stream.tess_immediate_tris,
        last_stream.tess_split_patches,
        last_stream.tess_visible_patches,
        last_stream.tess_patch_tris,
        last_stream.tess_occluded_patches,
    );
    println!(
        "Streaming/Sim   : Migrations {} | Chunks Loaded {} / Unloaded {} | Physics Contacts {}",
        cpu.stream.sum_migrations,
        cpu.stream.sum_chunks_loaded,
        cpu.stream.sum_chunks_unloaded,
        cpu.sum_contacts
    );
    let hg = engine.higen_stats();
    println!(
        "HiGen / FastGeo : enabled={} resident_cells={} generated={} cleaned={} placements={} | FastGeo pages={} instances={} colliders={} | Material VM pooled_programs={}",
        hg.enabled,
        hg.resident_cells,
        hg.total_generated_cells,
        hg.total_cleaned_cells,
        hg.total_placements_generated,
        engine.world.fast_geo_page_count(),
        engine.world.fast_geo_instance_count(),
        engine.world.fast_geo_collider_count(),
        last_stream.pooled_programs,
    );
}

fn print_lighting_summary(r: &RenderAccum, n: f64) {
    let [centers, candidates, filtered, stochastic] = r.light_work.map(|v| v as f64);
    if centers > 0. {
        println!(
            "Local light tiles  sampled={:.1}/f candidates={:.2}/center filtered={:.2}% stochastic={:.2}%",
            centers / n,
            candidates / centers,
            100. * filtered / centers,
            100. * stochastic / centers
        );
    }
    if r.specular_reuse[0] > 0 {
        let [fresh, temporal, spatial, reused] = r.specular_reuse.map(|v| v as f64 / n);
        println!(
            "ReSTIR reflection fresh={fresh:.1}/f temporal={temporal:.1} spatial={spatial:.1} reused={reused:.1}"
        );
    }
    if r.mega_work[0] != 0 {
        let [cells, queries, holes, accepted] = r.mega_work.map(|v| v as f64 / n);
        let [blocked, clear, hw, contact] = r.mega_traversal.map(|v| v as f64 / n);
        println!(
            "MegaLights rays   screen_occluded={blocked:.1} screen_clear={clear:.1} hardware={hw:.1} contact={contact:.1}"
        );
        let [guided, visible, hidden, merged] = r.mega_guidance.map(|v| v as f64 / n);
        println!(
            "MegaLights work  {cells:.0} cells, {queries:.0} shadow queries, {holes:.0} holes, {accepted:.0} supported ({:.2}%) per frame",
            100. * accepted / (accepted + holes).max(1.)
        );
        println!(
            "MegaLights guide receivers={guided:.1}/f visible={visible:.1} suppressed={hidden:.1} merged={merged:.1}"
        );
    }
    if r.direct_history[0] > 0 {
        let [fresh, reused, bicubic, recovered] = r.direct_history.map(|v| v as f64 / n);
        println!(
            "Direct history    fresh={fresh:.1}/f reused={reused:.1} bicubic={bicubic:.1} recovered={recovered:.1}"
        );
    }
    if r.gather_history[0] > 0 {
        let [fresh, reused, fast, limited] = r.gather_history.map(|v| v as f64 / n);
        println!(
            "Gather history    fresh={fresh:.1}/f reused={reused:.1} fast={fast:.1} limited={limited:.1}"
        );
    }
    if r.gi_traversal.iter().any(|&v| v > 0) {
        let [
            screen,
            first,
            resume,
            reproject,
            bounce,
            hw_bounce,
            world_screen,
            world_hw,
        ] = r.gi_traversal.map(|v| v as f64 / n);
        println!(
            "GI traversal      screen_hit={screen:.1} hardware={first:.1} resume={resume:.1} reproject={reproject:.1} bounce={bounce:.1} hardware_bounce={hw_bounce:.1} world_screen={world_screen:.1} world_hardware={world_hw:.1}"
        );
    }
    if r.hit_lighting[0] != 0 {
        let [receivers, candidates, overflow, eligible, selected] =
            r.hit_lighting.map(|x| x as f64 / n);
        println!(
            "GI hit lighting   receivers={receivers:.1}/f candidates={candidates:.1} sampled_tail={overflow:.1} shadowed={eligible:.1} selected={selected:.1}"
        );
    }
    print_world_cache(r, n);
}

fn print_world_cache(r: &RenderAccum, n: f64) {
    if r.world_cache[15] != 0 || r.world_cache[0] != 0 {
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
        ] = r.world_cache.map(|x| x as f64 / n);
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
            r.directional[7] as f64 / n
        );
    }
    if r.directional[0] != 0 {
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
        ] = r.directional.map(|x| x as f64 / n);
        println!(
            "Radiance cache    marked={marked:.1}/f ready_before={ready:.1} updated={traced:.1} cold={new:.1} screen={screen:.1} world={world:.1} sky={sky:.1} gather={gather:.1} reflected={reflections:.1}"
        );
    }
    if r.probe_coverage[1] != 0 {
        let [marked, pixels, gaps] = r.probe_coverage.map(|x| x as f64 / n);
        let [surface, history] = r.probe_recovery.map(|x| x as f64 / n);
        let [duplicates, limited, pairs] = r.adaptive_allocation.map(|x| x as f64 / n);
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
    if r.irradiance[0] > 0 {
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
        ] = r.irradiance.map(|v| v as f64 / n);
        println!(
            "Irradiance field  marked={marked:.1} ready_before={ready:.1} updated={updated:.1} cold={cold:.1} screen={screen:.1} world={world:.1} sky={sky:.1}"
        );
        println!(
            "Irradiance pages  base_rays={base:.1} fine_rays={detail:.1} stalls={stalls:.1} live={pages:.1} relocated={moved:.1} invalid={invalid:.1} pixels={pixels:.1} missing={missing:.1}"
        );
    }
    if r.radiance[0] > 0 {
        let [coarse, refined, stalls, pages] = r.radiance_pages.map(|v| v as f64 / n);
        println!(
            "Radiance pages    base_rays={coarse:.1} fine_rays={refined:.1} stalls={stalls:.1} live={pages:.1} total_misses={} peak_misses={} peak_live={}",
            r.radiance_pages[2], r.peak_radiance_pages[0], r.peak_radiance_pages[1]
        );
        let [split, history, far, quarters, moving, active, mixed] =
            r.probe_directions.map(|v| v as f64 / n);
        println!(
            "Probe directions  split={split:.1} history={history:.1} far={far:.1} solid_angle_cells={:.1} moving={moving:.1} bins={active:.1} mixed={mixed:.1}",
            quarters * 0.25
        );
        let [primary, adaptive, reused, offers, stored, reflected] =
            r.radiance.map(|count| count as f64 / n);
        println!(
            "Radiance per frame  main={primary:.1} edge={adaptive:.1} reused={reused:.1} offers={offers:.1} stored={stored:.1} merged={:.1} discarded={:.1} reflected={reflected:.1} disoccluded={:.1}",
            r.merged as f64 / n,
            offers - stored - r.merged as f64 / n,
            r.disoccluded as f64 / n
        );
    }
}
