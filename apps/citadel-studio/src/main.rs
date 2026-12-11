//! NewRustEngine Studio Entry Point (`citadel-studio`):
//! - Default (no flag)          : Launches interactive `gpui` Studio window with live Vulkan 1.3
//!                                Swapchain rendering inside an owned Win32 viewport surface.
//! - `--scene kovir|skybridge|citadel`: Selects the 3.2 km Kovir Alpine Fjord (default), 1.2 km Skybridge, or Citadel.
//! - `--benchmark <frames>`     : Measures pure live GPU/CPU throughput (no host readback / video encode).
//! - `--bake-dags`              : Offline-bakes all Unified Tri+SGGX Voxel DAGs (`.ndag`) for every scene
//!                                into `assets/baked_dag/` for instant zero-bake startup.
//! - `--record-video <out.mp4>` : Drives GT/RT/RHI + Physics + IO across the cinematic tour and encodes
//!                                a crisp high-bitrate native H.264 `.mp4` video.

mod citadel;
mod day_night;
mod kovir;
mod kovir_assets;
mod scene_common;
mod skybridge;
mod skybridge_assets;
mod tour;
mod video;

use anyhow::Result;
use citadel::build_citadel_scene;
use scene_common::SceneLightRig;
use engine_assets::{
    MaterialAsset, MeshAsset, TextureAsset, TextureUsage, bake_and_write_paged_dag,
    compute_paged_dag_hash, is_dag_eligible_mesh, is_voxel_dag_mesh, load_or_compress_texture,
};
use engine_render_core::CameraSnapshot;
use engine_runtime::{
    EngineConfig, EngineRuntime, InputEvent,
    telemetry::{create_ui_bridge, input_keys},
};
use glam::{DVec3, Vec3};
use kovir::{KOVIR_TOUR_SECONDS, build_kovir_scene, sample_kovir_tour};
use skybridge::{SKYBRIDGE_TOUR_SECONDS, build_skybridge_scene, sample_skybridge_tour};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Resolve the repository's `assets/` directory cleanly from CWD, executable ancestors, or workspace root.
fn resolve_default_assets_root() -> PathBuf {
    let cwd_assets = PathBuf::from("assets");
    if cwd_assets.join("citadel").is_dir() {
        return cwd_assets;
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1) {
            let cand = anc.join("assets");
            if cand.join("citadel").is_dir() {
                return cand;
            }
        }
    }
    let manifest_assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    if manifest_assets.join("citadel").is_dir() {
        return manifest_assets;
    }
    cwd_assets
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SceneKind {
    Kovir,
    Skybridge,
    Citadel,
}

impl SceneKind {
    fn label(self) -> &'static str {
        match self {
            Self::Kovir => "Kovir Alpine Fjord & Valdrest Port",
            Self::Skybridge => "Skybridge Grand Concourse",
            Self::Citadel => "Astral Botanical Citadel",
        }
    }
    fn default_tour_seconds(self) -> f32 {
        match self {
            Self::Kovir => KOVIR_TOUR_SECONDS,
            Self::Skybridge => SKYBRIDGE_TOUR_SECONDS,
            Self::Citadel => tour::DEFAULT_TOUR_SECONDS,
        }
    }
    fn build(self, engine: &mut EngineRuntime, assets_root: &Path, npcs: usize) -> Result<SceneLightRig> {
        match self {
            Self::Kovir => build_kovir_scene(engine, assets_root, npcs),
            Self::Skybridge => build_skybridge_scene(engine, assets_root, npcs),
            Self::Citadel => build_citadel_scene(engine, assets_root, npcs),
        }
    }
    fn sample_camera(self, progress: f32) -> (DVec3, DVec3) {
        match self {
            Self::Kovir => sample_kovir_tour(progress),
            Self::Skybridge => sample_skybridge_tour(progress),
            Self::Citadel => tour::sample_tour(progress),
        }
    }
}

fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    while index > 0 {
        f /= base as f32;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut scene = SceneKind::Kovir;
    let mut record_path: Option<PathBuf> = None;
    let mut keyframes_dir: Option<PathBuf> = None;
    let mut flicker_audit_dir: Option<PathBuf> = None;
    let mut benchmark_frames: Option<u32> = None;
    let mut bake_dags = false;
    let mut assets_root = resolve_default_assets_root();
    let mut width = 1280u32;
    let mut height = 720u32;
    let mut fps = 30u32;
    let mut seconds = 30.0f32;
    let mut npcs: Option<usize> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--scene" => {
                i += 1;
                scene = match args[i].to_ascii_lowercase().as_str() {
                    "citadel" => SceneKind::Citadel,
                    "skybridge" => SceneKind::Skybridge,
                    _ => SceneKind::Kovir,
                };
            }
            "--record-video" => {
                i += 1;
                record_path = Some(PathBuf::from(&args[i]));
            }
            "--keyframes-dir" => {
                i += 1;
                keyframes_dir = Some(PathBuf::from(&args[i]));
            }
            "--flicker-audit" => {
                i += 1;
                flicker_audit_dir = Some(PathBuf::from(&args[i]));
            }
            "--benchmark" => {
                i += 1;
                benchmark_frames = Some(args[i].parse()?);
            }
            "--bake-dags" => {
                bake_dags = true;
            }
            "--assets" => {
                i += 1;
                assets_root = PathBuf::from(&args[i]);
            }
            "--width" => {
                i += 1;
                width = args[i].parse()?;
            }
            "--height" => {
                i += 1;
                height = args[i].parse()?;
            }
            "--fps" => {
                i += 1;
                fps = args[i].parse()?;
            }
            "--seconds" => {
                i += 1;
                seconds = args[i].parse()?;
            }
            "--npcs" => {
                i += 1;
                npcs = Some(args[i].parse()?);
            }
            _ => {}
        }
        i += 1;
    }

    let npc_count = npcs.unwrap_or(match scene {
        SceneKind::Kovir => 100,
        SceneKind::Skybridge => 180,
        SceneKind::Citadel => 160,
    });

    if bake_dags {
        run_bake_dags(&assets_root)?;
    } else if let Some(frames) = benchmark_frames {
        run_benchmark(scene, &assets_root, width, height, frames, npc_count)?;
    } else if let Some(audit_dir) = flicker_audit_dir {
        run_flicker_audit(scene, &assets_root, &audit_dir, width, height, npc_count)?;
    } else if let Some(out_mp4) = record_path {
        run_video_capture(
            scene,
            &assets_root,
            &out_mp4,
            keyframes_dir.as_deref(),
            width,
            height,
            fps,
            seconds,
            npc_count,
        )?;
    } else {
        run_interactive_studio(scene, assets_root, width, height, npc_count)?;
    }
    Ok(())
}

/// Offline Unified Tri+SGGX Voxel Cluster DAG Baker (`--bake-dags`):
/// Builds every scene (`kovir`, `skybridge`, `citadel`), deduplicates all DAG-eligible `MeshAsset`s
/// by content hash, and bakes canonical CRC32-verified `.ndag` caches in parallel into `assets/baked_dag/`.
fn run_bake_dags(assets_root: &Path) -> Result<()> {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU32, Ordering};

    let t_all = Instant::now();
    let baked_dir = assets_root.join("baked_dag");
    let vtex_dir = assets_root.join("baked_vtex");
    std::fs::create_dir_all(&baked_dir)?;
    std::fs::create_dir_all(&vtex_dir)?;
    println!("=== NewRustEngine Offline Unified SGGX DAG + Compressed SVT (.vtex v2) Baker ===");
    println!("DAG Dir : {}", baked_dir.display());
    println!("VTEX Dir: {}", vtex_dir.display());

    let mut seen_hashes: HashSet<u64> = HashSet::new();
    let mut total_baked = 0u32;
    let mut total_hits = 0u32;
    let mut total_foliage_dags = 0u32;
    let mut total_root_pages = 0u64;
    let mut total_stream_pages = 0u64;
    let mut total_vtex_baked = 0u32;
    let mut total_vtex_hits = 0u32;

    for scene in [SceneKind::Kovir, SceneKind::Skybridge, SceneKind::Citadel] {
        let t_scene = Instant::now();
        let mut engine = EngineRuntime::new(
            EngineConfig {
                width: 128,
                height: 128,
                dag_cache_dir: Some(baked_dir.clone()),
                ..Default::default()
            },
            None,
        )?;
        let _ = scene.build(&mut engine, assets_root, 8)?;

        let mut work: Vec<(std::sync::Arc<MeshAsset>, bool)> = Vec::new();
        for (_h, mesh) in engine.assets.iter::<MeshAsset>() {
            if !is_dag_eligible_mesh(&mesh) {
                continue;
            }
            let allow_vox = is_voxel_dag_mesh(&mesh);
            let hash = compute_paged_dag_hash(&mesh, allow_vox);
            if seen_hashes.insert(hash) {
                work.push((mesh, allow_vox));
            }
        }

        let scene_baked = AtomicU32::new(0);
        let scene_hits = AtomicU32::new(0);
        let scene_fol = AtomicU32::new(0);
        let scene_root_pages = std::sync::atomic::AtomicU64::new(0);
        let scene_stream_pages = std::sync::atomic::AtomicU64::new(0);

        engine.workers.parallel_for(work.len(), 1, |idx, _| {
            let (ref mesh, allow_vox) = work[idx];
            if let Some((hit, _fbytes, nr, ns, _depth)) =
                bake_and_write_paged_dag(mesh, allow_vox, &baked_dir)
            {
                if hit {
                    scene_hits.fetch_add(1, Ordering::Relaxed);
                } else {
                    scene_baked.fetch_add(1, Ordering::Relaxed);
                }
                if allow_vox {
                    scene_fol.fetch_add(1, Ordering::Relaxed);
                }
                scene_root_pages.fetch_add(nr as u64, Ordering::Relaxed);
                scene_stream_pages.fetch_add(ns as u64, Ordering::Relaxed);
            }
        });

        // Pre-bake `.vtex` v2 compressed tiled SVT / direct BC7/BC5 caches for all referenced textures!
        let mut tex_jobs: Vec<(std::sync::Arc<TextureAsset>, TextureUsage)> = Vec::new();
        let mut seen_tex_usage: HashSet<(u64, TextureUsage)> = HashSet::new();
        for (_, mat) in engine.assets.iter::<MaterialAsset>() {
            let slots: [(Option<_>, TextureUsage); 7] = [
                (mat.albedo_tex, TextureUsage::Color),
                (mat.uv_lut_tex, TextureUsage::LutPalette),
                (mat.normal_tex, TextureUsage::NormalMap),
                (mat.orm_tex, TextureUsage::LinearData),
                (mat.detail_tex_a, TextureUsage::Color),
                (mat.detail_tex_b, TextureUsage::Color),
                (mat.detail_tex_c, TextureUsage::Color),
            ];
            for (opt_h, usage) in slots {
                if let Some(th) = opt_h
                    && seen_tex_usage.insert((th.id.0, usage))
                    && let Some(tex) = engine.assets.get(th)
                {
                    tex_jobs.push((tex, usage));
                }
            }
        }
        let mut sv_baked = 0u32;
        let mut sv_hits = 0u32;
        for (tex, usage) in &tex_jobs {
            let (_, hit) = load_or_compress_texture(tex, *usage, true, Some(&vtex_dir));
            if hit {
                sv_hits += 1;
            } else {
                sv_baked += 1;
            }
        }
        total_vtex_baked += sv_baked;
        total_vtex_hits += sv_hits;

        let sb = scene_baked.load(Ordering::Relaxed);
        let sh = scene_hits.load(Ordering::Relaxed);
        let sf = scene_fol.load(Ordering::Relaxed);
        let srp = scene_root_pages.load(Ordering::Relaxed);
        let ssp = scene_stream_pages.load(Ordering::Relaxed);
        total_baked += sb;
        total_hits += sh;
        total_foliage_dags += sf;
        total_root_pages += srp;
        total_stream_pages += ssp;
        println!(
            "  [{:<34}] {:3} unique NDAG v10 ({:3} baked, {:3} hits) | {:2} SGGX | {:3} root + {:4} stream pgs | {:2} VTEX ({} baked, {} hits) in {:.2}s",
            scene.label(),
            work.len(),
            sb,
            sh,
            sf,
            srp,
            ssp,
            tex_jobs.len(),
            sv_baked,
            sv_hits,
            t_scene.elapsed().as_secs_f32(),
        );
    }

    let mut ndag_files = 0usize;
    let mut ndag_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&baked_dir) {
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && entry.path().extension().and_then(|e| e.to_str()) == Some("ndag")
            {
                ndag_files += 1;
                ndag_bytes += meta.len();
            }
        }
    }
    let mut vtex_files = 0usize;
    let mut vtex_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&vtex_dir) {
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && entry.path().extension().and_then(|e| e.to_str()) == Some("vtex")
            {
                vtex_files += 1;
                vtex_bytes += meta.len();
            }
        }
    }
    println!(
        "=== Offline Bake Complete in {:.2}s | NDAG v10 Fresh: {} Hits: {} | VTEX Fresh: {} Hits: {} | SGGX: {} | Pages: {} root + {} stream ===",
        t_all.elapsed().as_secs_f32(),
        total_baked,
        total_hits,
        total_vtex_baked,
        total_vtex_hits,
        total_foliage_dags,
        total_root_pages,
        total_stream_pages,
    );
    println!(
        "Disk Footprint  : {} .ndag v10 files ({:.2} MiB) + {} .vtex v2 files ({:.2} MiB)",
        ndag_files,
        ndag_bytes as f64 / (1024.0 * 1024.0),
        vtex_files,
        vtex_bytes as f64 / (1024.0 * 1024.0),
    );
    Ok(())
}

/// Measure pure live Vulkan GPU/CPU rendering throughput (no RGBA8 GPU->CPU readback or video encode).
fn run_benchmark(
    scene: SceneKind,
    assets_root: &Path,
    width: u32,
    height: u32,
    frames: u32,
    npcs: usize,
) -> Result<()> {
    let t_boot = Instant::now();
    println!("=== NewRustEngine Live Benchmark ({}) ===", scene.label());
    let mut engine = EngineRuntime::new(
        EngineConfig {
            width,
            height,
            dag_cache_dir: Some(assets_root.join("baked_dag")),
            ..Default::default()
        },
        None,
    )?;
    let mut light_rig = scene.build(&mut engine, assets_root, npcs)?;
    let _ = engine.world.update_streaming(scene.sample_camera(0.0).0)?;
    let sc = engine.world.config;
    println!(
        "Scene built in {:.2}s | GPU: {} | {}x{} | Entities: {} | NPCs: {} | Blocks: {}/{}",
        t_boot.elapsed().as_secs_f32(),
        engine.render_thread.device_name,
        width,
        height,
        engine.world.last_streaming_stats.total_entities,
        engine.npcs.len(),
        engine.world.arena.used_blocks_count(),
        engine.world.arena.total_blocks(),
    );
    println!(
        "Streaming Config: Chunk {:.0}m | ActiveSim (Phys+UAF) {:.0}m | FullDetail {:.0}m | ProxyHorizon {:.0}m | Chunks A:{} D:{} P:{} U:{}",
        sc.chunk_size_m,
        sc.active_radius_m,
        sc.prefetch_radius_m,
        sc.proxy_radius_m,
        engine.world.last_streaming_stats.active_chunks,
        engine.world.last_streaming_stats.dormant_chunks,
        engine.world.last_streaming_stats.proxy_chunks,
        engine.world.last_streaming_stats.unloaded_blueprints,
    );

    let t_warm = Instant::now();
    let dt = 1.0 / 60.0;
    // Warmup 10 frames so pipelines, meshes, mipmaps & streaming settle, then flush cleanly before timing
    for w in 0..10 {
        let cel = light_rig.update_day_night(&mut engine, dt);
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(eye, target, width, height, w as f32 * dt, &cel, [0.0, 0.0]);
        let _ = engine.step_frame(cam, dt, false, None, cel.phase)?;
    }
    engine.flush_gpu()?;
    let warmup_s = t_warm.elapsed().as_secs_f32();

    let t0 = Instant::now();
    let mut sum_gt = 0.0f64;
    let mut sum_rt = 0.0f64;
    let mut sum_rhi = 0.0f64;
    let mut sum_gpu_wait = 0.0f64;
    let mut sum_tris = 0u64;
    let mut sum_contacts = 0u64;
    let mut sum_migrations = 0u64;
    let mut sum_chunks_loaded = 0u64;
    let mut sum_chunks_unloaded = 0u64;
    let mut sum_frustum_vis = 0u64;
    let mut sum_hiz_culled = 0u64;
    let mut sum_hiz_recovered = 0u64;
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
    let mut sum_sh_far_bricks = 0u64;
    let mut sum_mat_pixels = 0u64;
    let mut sum_bin_pixels = [0u64; 6];
    let mut last_stream = engine_render_core::GpuStreamStats::default();
    let mut last_rdg = engine_render_core::RdgCompileReport::default();
    let mut last_skel_foliage = 0u32;
    let mut last_voxel_foliage = 0u32;

    for f in 0..frames {
        let progress = f as f32 / frames.max(1) as f32;
        let cel = light_rig.update_day_night(&mut engine, dt);
        let (eye, target) = scene.sample_camera(progress);
        let jx = (halton((f % 8) + 1, 2) - 0.5) / (width as f32) * 2.0;
        let jy = (halton((f % 8) + 1, 3) - 0.5) / (height as f32) * 2.0;
        let cam = make_camera(eye, target, width, height, engine.elapsed_s, &cel, [jx, jy]);

        let out = engine.step_frame(cam, dt, false, None, cel.phase)?;
        sum_gt += out.gt_ms as f64;
        sum_rt += out.metrics.rt_ms as f64;
        sum_rhi += out.metrics.rhi.last_submit_ms as f64;
        sum_gpu_wait += out.metrics.gpu_wait_ms as f64;
        sum_tris += out.metrics.triangles_drawn;
        sum_contacts += out.contacts_this_frame as u64;
        sum_migrations += engine.world.last_streaming_stats.migrations_this_frame as u64;
        sum_chunks_loaded += engine.world.last_streaming_stats.chunks_loaded_this_frame as u64;
        sum_chunks_unloaded += engine.world.last_streaming_stats.chunks_unloaded_this_frame as u64;
        let gs = out.metrics.gpu_stream;
        sum_frustum_vis += gs.frustum_visible as u64;
        sum_hiz_culled += gs.hiz_culled_pass1 as u64;
        sum_hiz_recovered += gs.hiz_recovered_pass2 as u64;
        sum_vsm_req += gs.vsm_pages_requested as u64;
        sum_vsm_hits += gs.vsm_cache_hits as u64;
        sum_vsm_dirty += gs.vsm_dirty_updates as u64;
        sum_bvh_nodes += gs.bvh_nodes_visited as u64;
        sum_dag_groups += gs.dag_groups_selected as u64;
        sum_tri_cl_p1 += gs.tri_clusters_pass1 as u64;
        sum_tri_cl_hiz += gs.tri_clusters_hiz_culled as u64;
        sum_tri_cl_rec += gs.tri_clusters_recovered as u64;
        sum_soft_tri_cl += gs.soft_tri_clusters_rendered as u64;
        sum_bvh_hiz_culled += gs.bvh_nodes_hiz_culled as u64;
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
        sum_sh_far_bricks += gs.shadow_far_bricks as u64;
        sum_mat_pixels += gs.material_pixels_binned as u64;
        for b in 0..6 {
            sum_bin_pixels[b] += gs.material_bin_pixels[b] as u64;
        }
        last_stream = gs;
        last_rdg = out.metrics.rdg.clone();
        last_skel_foliage = out.metrics.skeletal_foliage_entities;
        last_voxel_foliage = out.metrics.voxel_foliage_entities;
    }
    // Wait for all in-flight pipelined frames to complete on GPU before stopping the benchmark clock!
    engine.flush_gpu()?;

    let wall_s = t0.elapsed().as_secs_f64();
    let n = frames.max(1) as f64;
    let wall_fps = n / wall_s;
    let avg_gt = sum_gt / n;
    let avg_rt = sum_rt / n;
    let avg_rhi = sum_rhi / n;
    let avg_gpu_wait = sum_gpu_wait / n;
    let avg_tris = sum_tris as f64 / n;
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
    println!("=== Benchmark Results ({frames} frames, pipelined GT||RT||RHI||GPU, zero readback) ===");
    println!("Wall Throughput : {:.1} FPS ({:.2} ms/frame over {:.2}s)", wall_fps, wall_s * 1000.0 / n, wall_s);
    println!(
        "Stage Timings   : GT {:.2} ms | RT {:.2} ms | RHI submit {:.2} ms | GPU slot-wait {:.2} ms",
        avg_gt, avg_rt, avg_rhi, avg_gpu_wait
    );
    println!(
        "RDG Compiler    : Passes {}/{} (culled {}) | Barriers {} (Img {} + Buf {} + Alias {}, R->R Saved {}) | SplitEvents {} | MergedRP {} | AsyncCompute {} passes ({} batches) | TransientVRAM Saved {:.2} MiB",
        last_rdg.executed_passes,
        last_rdg.total_declared_passes,
        last_rdg.culled_dead_passes,
        last_rdg.generated_barriers,
        last_rdg.generated_image_barriers,
        last_rdg.generated_buffer_barriers,
        last_rdg.generated_aliasing_barriers,
        last_rdg.merged_read_barriers_saved,
        last_rdg.split_barrier_events,
        last_rdg.merged_render_passes,
        last_rdg.async_compute_passes,
        last_rdg.submit_batches,
        last_rdg.transient_heap_saved_bytes as f64 / (1024.0 * 1024.0),
    );
    println!("Geometry Load   : {:.2}M tris/frame (main pass) | {:.2}M tris/frame (main + shadow)", avg_tris / 1e6, avg_tris * 2.0 / 1e6);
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
        if last_stream.mesh_shader_active { "ACTIVE" } else { "FALLBACK" },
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
    println!(
        "GPUScene+SVT    : DirtyPatches {:.0}/f (avg of {} insts) | SVT MipBias {:.2}",
        sum_dirty_patches as f64 / n,
        last_stream.dag_instances_active,
        last_stream.svt_residency_mip_bias,
    );
    println!(
        "DAG Tris Drawn  : Main {:.2}M tris/f | Shadow {:.2}M tris/f (Near {:.0} + Far {:.0} meshlets + {:.0} Far Voxel Bricks/f)",
        (sum_eff_tris_main as f64 / n) / 1e6,
        (sum_eff_tris_shadow as f64 / n) / 1e6,
        sum_sh_near_cl as f64 / n,
        sum_sh_far_cl as f64 / n,
        sum_sh_far_bricks as f64 / n,
    );
    let total_scr_px = (width as f64) * (height as f64);
    let shaded_pct = (sum_mat_pixels as f64 / n) * 100.0 / total_scr_px.max(1.0);
    println!(
        "Vis64+PixelBins : Per-Pixel Shading Bins={} | Shaded {:.0} px/f ({:.1}% screen, 100% SIMD) [PBR {:.0}k | Toon {:.0}k | Fol {:.0}k | Wat {:.0}k | Em {:.0}k | Ter {:.0}k] | VT {}",
        if last_stream.vis64_deferred_material_active { "ACTIVE" } else { "OFF" },
        sum_mat_pixels as f64 / n,
        shaded_pct,
        (sum_bin_pixels[0] as f64 / n) / 1e3,
        (sum_bin_pixels[1] as f64 / n) / 1e3,
        (sum_bin_pixels[2] as f64 / n) / 1e3,
        (sum_bin_pixels[3] as f64 / n) / 1e3,
        (sum_bin_pixels[4] as f64 / n) / 1e3,
        (sum_bin_pixels[5] as f64 / n) / 1e3,
        last_stream.virtual_textures_registered,
    );
    println!(
        "VSM Clipmaps    : Req {:.1}/f | Cache Hit {:.1}% | Dirty Updates {:.1}/f | Physical Pool {}/256",
        sum_vsm_req as f64 / n,
        vsm_hit_pct,
        sum_vsm_dirty as f64 / n,
        last_stream.vsm_pool_used
    );
    println!(
        "Nanite Skinning : 12-Bone Hierarchical Dual-Frame Foliage {} entities | Distant Voxel Entities {} (ZERO WPO) | GPU Zero-Flatten Assemblies {} insts ({} shared part slots)",
        last_skel_foliage,
        last_voxel_foliage,
        last_stream.assembly_instances_active,
        last_stream.assembly_parts_shared,
    );
    println!(
        "GPU Streaming   : BC7/BC5 SVT Tiles {}/{} (up {}/f, hits {}, reqs {}/f, mipBias {:.2}) | NDAG v10 GeomPages Root {}/{} + Stream {}/{} (active {}, streamed {}, evicted {}, reqs {}/f, ioPend {}, VRAM {:.1}/{:.1} MiB)",
        last_stream.svt_tiles_resident,
        last_stream.svt_tiles_capacity,
        last_stream.svt_tiles_uploaded_this_frame,
        last_stream.svt_cache_hits,
        last_stream.svt_feedback_requests,
        last_stream.svt_residency_mip_bias,
        last_stream.geom_root_pages_resident,
        last_stream.geom_root_pages_capacity,
        last_stream.geom_stream_pages_resident,
        last_stream.geom_stream_pages_capacity,
        last_stream.geom_active_used_pages,
        last_stream.geom_total_pages_streamed,
        last_stream.geom_total_pages_evicted,
        last_stream.geom_feedback_requests,
        last_stream.geom_io_pending,
        last_stream.geom_resident_vram_bytes as f64 / (1024.0 * 1024.0),
        (last_stream.geom_total_streamable_bytes as f64
            + (last_stream.geom_root_pages_resident as f64) * 65536.0)
            / (1024.0 * 1024.0),
    );
    println!(
        "Streaming/Sim   : Migrations {} | Chunks Loaded {} / Unloaded {} | Physics Contacts {}",
        sum_migrations, sum_chunks_loaded, sum_chunks_unloaded, sum_contacts
    );
    Ok(())
}

/// Scientific per-pixel temporal flicker auditor:
/// Holds the camera strictly stationary (plus a slow moving-camera segment) and measures exact
/// frame-to-frame luminance oscillation `|f[t+1]-f[t]|` + `sign(f[t+1]-f[t]) != sign(f[t]-f[t-1])`,
/// saving an amplified `flicker_heatmap_*.png` highlighting every flickering pixel!
fn run_flicker_audit(
    scene: SceneKind,
    assets_root: &Path,
    out_dir: &Path,
    width: u32,
    height: u32,
    npcs: usize,
) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    let mut engine = EngineRuntime::new(
        EngineConfig {
            width,
            height,
            dag_cache_dir: Some(assets_root.join("baked_dag")),
            ..Default::default()
        },
        None,
    )?;
    let mut light_rig = scene.build(&mut engine, assets_root, npcs)?;
    light_rig.cycle_seconds = 323.0;
    let dt = 1.0 / 30.0;

    for &(label, progress, moving_sun) in &[
        ("valdrest_moving_sun", 0.32f32, true),
        ("valdrest_steady_sun", 0.32f32, false),
        ("citadel_moving_sun", 0.82f32, true),
    ] {
        engine.day_cycle_enabled = moving_sun;
        let (eye, target) = scene.sample_camera(progress);
        let _ = engine.world.update_streaming(eye)?;
        for w in 0..8 {
            let cel = light_rig.update_day_night(&mut engine, if moving_sun { dt } else { 0.0 });
            let cam = make_camera(eye, target, width, height, w as f32 * dt, &cel, [0.0, 0.0]);
            let _ = engine.step_frame(cam, dt, false, None, cel.phase)?;
        }

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..16u32 {
            let cel = light_rig.update_day_night(&mut engine, if moving_sun { dt } else { 0.0 });
            let jx = (halton((f % 8) + 1, 2) - 0.5) / (width as f32) * 2.0;
            let jy = (halton((f % 8) + 1, 3) - 0.5) / (height as f32) * 2.0;
            let cam = make_camera(eye, target, width, height, engine.elapsed_s, &cel, [jx, jy]);
            let out = engine.step_frame(cam, dt, true, None, cel.phase)?;
            let gs = out.metrics.gpu_stream;
            if f == 5 || f == 10 || f == 15 {
                let cands_est = gs.tri_clusters_pass1 + gs.tri_clusters_hiz_culled + gs.voxel_clusters_visible;
                println!(
                    "[{label}] f={f:2} | hour={:.4} | VSM req={} hit={} dirty={} pool={} | BVH={} Grp={} Cand~={} SWBr={} HWBr={} ShBr={}",
                    cel.hour,
                    gs.vsm_pages_requested,
                    gs.vsm_cache_hits,
                    gs.vsm_dirty_updates,
                    gs.vsm_pool_used,
                    gs.bvh_nodes_visited,
                    gs.dag_groups_selected,
                    cands_est,
                    gs.soft_bricks_rendered,
                    gs.voxel_bricks_rendered,
                    gs.shadow_far_bricks,
                );
            }
            frames.push(out.rgba8.unwrap());
        }

        let npix = (width * height) as usize;
        let mut heat = vec![0u8; npix * 4];
        let mut max_osc_pix = 0usize;
        let mut severe_osc_pix = 0usize;
        let mut max_jump = 0.0f32;
        for p in 0..npix {
            let mut osc_peak = 0.0f32;
            let mut prev_l = 0.0f32;
            let mut prev_dl = 0.0f32;
            for (fi, fr) in frames.iter().enumerate() {
                let i4 = p * 4;
                let l = 0.2126 * fr[i4] as f32 + 0.7152 * fr[i4 + 1] as f32 + 0.0722 * fr[i4 + 2] as f32;
                if fi >= 1 {
                    let dl = l - prev_l;
                    if fi >= 2 && dl * prev_dl < 0.0 {
                        let amp = dl.abs().min(prev_dl.abs());
                        osc_peak = osc_peak.max(amp);
                    }
                    prev_dl = dl;
                }
                prev_l = l;
            }
            if osc_peak > 8.0 {
                max_osc_pix += 1;
            }
            if osc_peak > 22.0 {
                severe_osc_pix += 1;
            }
            max_jump = max_jump.max(osc_peak);
            let i4 = p * 4;
            // Background dim grayscale of reference frame + bright RED/YELLOW overlay for oscillating pixels!
            let base = (prev_l * 0.25) as u8;
            if osc_peak > 6.0 {
                let amp = (osc_peak * 6.0).min(255.0) as u8;
                heat[i4] = 255;
                heat[i4 + 1] = amp.saturating_sub(80);
                heat[i4 + 2] = 0;
                heat[i4 + 3] = 255;
            } else {
                heat[i4] = base;
                heat[i4 + 1] = base;
                heat[i4 + 2] = base;
                heat[i4 + 3] = 255;
            }
        }
        println!(
            "==> [{label}] Oscillating >8/255: {:.2}% ({max_osc_pix} px) | Severe >22/255: {:.2}% ({severe_osc_pix} px) | Peak osc: {max_jump:.1}/255",
            max_osc_pix as f64 * 100.0 / npix as f64,
            severe_osc_pix as f64 * 100.0 / npix as f64,
        );
        image::RgbaImage::from_raw(width, height, heat)
            .unwrap()
            .save(out_dir.join(format!("heatmap_{label}.png")))?;
        image::RgbaImage::from_raw(width, height, frames[8].clone())
            .unwrap()
            .save(out_dir.join(format!("frame8_{label}.png")))?;
        image::RgbaImage::from_raw(width, height, frames[9].clone())
            .unwrap()
            .save(out_dir.join(format!("frame9_{label}.png")))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_video_capture(
    scene: SceneKind,
    assets_root: &Path,
    out_mp4: &Path,
    keyframes_dir: Option<&Path>,
    width: u32,
    height: u32,
    fps: u32,
    seconds: f32,
    npcs: usize,
) -> Result<()> {
    let t_boot = Instant::now();
    println!("=== NewRustEngine Video Recorder ({}) ===", scene.label());
    println!("Assets:  {}", assets_root.display());
    println!(
        "Output:  {} ({width}x{height} @ {fps} fps, {seconds:.1}s, {npcs} UAF NPCs)",
        out_mp4.display()
    );

    let mut engine = EngineRuntime::new(
        EngineConfig {
            width,
            height,
            dag_cache_dir: Some(assets_root.join("baked_dag")),
            ..Default::default()
        },
        None,
    )?;
    let mut light_rig = scene.build(&mut engine, assets_root, npcs)?;
    let _ = engine.world.update_streaming(scene.sample_camera(0.0).0)?;
    light_rig.apply_video_duration(seconds);
    println!(
        "Built {} in {:.2}s | GPU: {} | Entities: {} | 64KiB Blocks: {}/{}",
        scene.label(),
        t_boot.elapsed().as_secs_f32(),
        engine.render_thread.device_name,
        engine.world.last_streaming_stats.total_entities,
        engine.world.arena.used_blocks_count(),
        engine.world.arena.total_blocks(),
    );

    if let Some(dir) = keyframes_dir {
        std::fs::create_dir_all(dir)?;
    }

    let total_frames = ((seconds * fps as f32).round() as u32).max(1);
    let dt = 1.0 / (fps as f32);
    let mut recorder = video::Mp4VideoRecorder::new(width, height, fps, 22_000_000)?;

    // Streaming-convergence warm-up (UE Movie Render Queue "warm-up frames + flush streaming"):
    // hold the first shot until TAA history settles AND both on-demand pipelines (NDAG v10 geometry
    // pages + BC7/BC5 SVT tiles) stop making progress, so recorded frame 0 never shows cold-cache
    // coarse root clusters. Bounded by `MAX_WARMUP_FRAMES` for working sets larger than the pools.
    const MIN_WARMUP_FRAMES: u32 = 4;
    const MAX_WARMUP_FRAMES: u32 = 300;
    const QUIESCENT_FRAMES: u32 = 3;
    let t_warm = Instant::now();
    let mut quiescent = 0u32;
    let mut warm_frames = 0u32;
    while warm_frames < MAX_WARMUP_FRAMES {
        let cel = light_rig.update_day_night(&mut engine, 0.0);
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(eye, target, width, height, warm_frames as f32 * dt, &cel, [0.0, 0.0]);
        let outcome = engine.step_frame(cam, dt, false, None, cel.phase)?;
        warm_frames += 1;
        let gs = outcome.metrics.gpu_stream;
        let streaming_idle = gs.geom_pages_uploaded_this_frame == 0
            && gs.geom_io_pending == 0
            && gs.svt_tiles_uploaded_this_frame == 0;
        quiescent = if streaming_idle { quiescent + 1 } else { 0 };
        if warm_frames >= MIN_WARMUP_FRAMES && quiescent >= QUIESCENT_FRAMES {
            break;
        }
    }
    println!(
        "Streaming warm-up: {} frames in {:.2}s ({})",
        warm_frames,
        t_warm.elapsed().as_secs_f32(),
        if quiescent >= QUIESCENT_FRAMES { "converged" } else { "pool-bound, capped" },
    );

    let mut total_gt = 0.0f32;
    let mut total_rt = 0.0f32;
    let mut total_rhi = 0.0f32;
    let mut total_tris = 0u64;
    let mut total_migrations = 0u64;
    let mut total_chunks_loaded = 0u64;
    let mut total_chunks_unloaded = 0u64;
    let mut total_contacts = 0u64;
    let mut prev_luma: Option<f64> = None;
    let mut prev_shadow_band: Option<f64> = None;
    let mut max_luma_jump = 0.0f64;
    let mut max_luma_jump_frame = 0u32;
    let mut max_dark_jump = 0.0f64;
    let mut max_dark_jump_frame = 0u32;
    let mut luma_spikes = 0u32;
    let mut sum_luma_delta = 0.0f64;
    let t_rec = Instant::now();

    for f in 0..total_frames {
        let progress = f as f32 / (total_frames.saturating_sub(1).max(1) as f32);
        let cel = light_rig.update_day_night(&mut engine, dt);
        let (eye, target) = scene.sample_camera(progress);
        let jx = (halton((f % 8) + 1, 2) - 0.5) / (width as f32) * 2.0;
        let jy = (halton((f % 8) + 1, 3) - 0.5) / (height as f32) * 2.0;

        let cam = make_camera(eye, target, width, height, engine.elapsed_s, &cel, [jx, jy]);
        let outcome = engine.step_frame(cam, dt, true, None, cel.phase)?;

        total_gt += outcome.gt_ms;
        total_rt += outcome.metrics.rt_ms;
        total_rhi += outcome.metrics.rhi.last_submit_ms;
        total_tris += outcome.metrics.triangles_drawn;
        total_contacts += outcome.contacts_this_frame as u64;
        total_migrations += engine.world.last_streaming_stats.migrations_this_frame as u64;
        total_chunks_loaded += engine.world.last_streaming_stats.chunks_loaded_this_frame as u64;
        total_chunks_unloaded += engine.world.last_streaming_stats.chunks_unloaded_this_frame as u64;

        let rgba = outcome.rgba8.expect("readback RGBA8 frame");

        // Measure frame-to-frame temporal lighting & shadow stability directly on rendered RGBA8 pixels!
        let mut luma_sum = 0.0f64;
        let mut dark_count = 0u64;
        let mut samples = 0u64;
        for px in rgba.chunks_exact(4).step_by(17) {
            let y = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            luma_sum += y;
            if y < 64.0 {
                dark_count += 1;
            }
            samples += 1;
        }
        let mean_luma = luma_sum / samples.max(1) as f64;
        let dark_frac = (dark_count as f64 * 100.0) / samples.max(1) as f64;
        if let (Some(pl), Some(pd)) = (prev_luma, prev_shadow_band) {
            let dl = (mean_luma - pl).abs();
            let dd = (dark_frac - pd).abs();
            sum_luma_delta += dl;
            if dl > max_luma_jump {
                max_luma_jump = dl;
                max_luma_jump_frame = f;
            }
            if dd > max_dark_jump {
                max_dark_jump = dd;
                max_dark_jump_frame = f;
            }
            if dl > 2.5 || dd > 1.8 {
                luma_spikes += 1;
                println!(
                    "  [TEMPORAL WARN] Frame {:4}: dLuma={:.2} ({:.1}->{:.1}), dShadowFrac={:.2}% ({:.1}%->{:.1}%)",
                    f, dl, pl, mean_luma, dd, pd, dark_frac
                );
            }
        }
        prev_luma = Some(mean_luma);
        prev_shadow_band = Some(dark_frac);

        recorder.push_rgba8_frame(&rgba)?;

        // Save 7 representative keyframe PNGs across the tour for visual QA
        if let Some(dir) = keyframes_dir {
            let shot_step = (total_frames / 6).max(1);
            if f % shot_step == 0 || f + 1 == total_frames {
                let img = image::RgbaImage::from_raw(width, height, rgba)
                    .expect("valid RGBA image");
                img.save(dir.join(format!("shot_{:04}.png", f)))?;
            }
        }

        if f % 45 == 0 || f + 1 == total_frames {
            let st = engine.world.last_streaming_stats;
            println!(
                "Frame {:4}/{:4} ({:5.1}%) | {:05.2}h ({:<12}) | GT {:4.1} RT {:4.1} RHI {:4.1}ms | {:.2}M tris | Chunks A:{} D:{} P:{} U:{} | Ent {} (Skel:{} Vox:{})",
                f + 1,
                total_frames,
                progress * 100.0,
                cel.hour,
                cel.phase,
                outcome.gt_ms,
                outcome.metrics.rt_ms,
                outcome.metrics.rhi.last_submit_ms,
                outcome.metrics.triangles_drawn as f64 / 1e6,
                st.active_chunks,
                st.dormant_chunks,
                st.proxy_chunks,
                st.unloaded_blueprints,
                st.total_entities,
                outcome.metrics.skeletal_foliage_entities,
                outcome.metrics.voxel_foliage_entities,
            );
        }
    }

    let (encoded_frames, mp4_bytes) = recorder.finish(out_mp4)?;
    let wall_s = t_rec.elapsed().as_secs_f32();
    let n = total_frames as f32;
    println!("=== Capture Complete ===");
    println!(
        "Saved {} ({:.2} MiB, {} frames @ {} fps) in {:.2}s",
        out_mp4.display(),
        mp4_bytes as f64 / (1024.0 * 1024.0),
        encoded_frames,
        fps,
        wall_s
    );
    println!(
        "Avg Timings: GT {:.2} ms | RT {:.2} ms | RHI {:.2} ms | Avg {:.2}M tris/frame",
        total_gt / n,
        total_rt / n,
        total_rhi / n,
        (total_tris as f64 / n as f64) / 1e6
    );
    println!(
        "Live World Activity: {} Cross-Chunk Migrations | {} Chunk Upgrades / {} Downgrades | {} Physics Contacts",
        total_migrations, total_chunks_loaded, total_chunks_unloaded, total_contacts
    );
    println!(
        "Temporal Stability : Avg dLuma {:.3}/255 | Max dLuma {:.2}/255 (f={}) | Max dShadowFrac {:.2}% (f={}) | Spikes: {}",
        sum_luma_delta / (total_frames.saturating_sub(1).max(1) as f64),
        max_luma_jump,
        max_luma_jump_frame,
        max_dark_jump,
        max_dark_jump_frame,
        luma_spikes
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn make_camera_with_aspect(
    world_pos: DVec3,
    target: DVec3,
    width: u32,
    height: u32,
    aspect: f32,
    time_s: f32,
    cel: &day_night::CelestialFrame,
    jitter_ndc: [f32; 2],
) -> CameraSnapshot {
    CameraSnapshot {
        world_pos,
        target,
        fov_y_rad: 54.0_f32.to_radians(),
        near: 0.15,
        aspect: aspect.clamp(0.25, 4.0),
        width,
        height,
        time_s,
        hour_of_day: cel.hour,
        sun_toward_sky: cel.true_sun_dir,
        moon_toward_sky: cel.true_moon_dir,
        wind_strength: 1.10,
        exposure_ev: -0.18 + cel.ibl_exposure_offset,
        jitter_ndc,
    }
}

fn make_camera(
    world_pos: DVec3,
    target: DVec3,
    width: u32,
    height: u32,
    time_s: f32,
    cel: &day_night::CelestialFrame,
    jitter_ndc: [f32; 2],
) -> CameraSnapshot {
    make_camera_with_aspect(
        world_pos,
        target,
        width,
        height,
        width as f32 / height.max(1) as f32,
        time_s,
        cel,
        jitter_ndc,
    )
}

/// Interactive Free-Fly camera controller synced seamlessly with Auto-Tour.
struct FreeCamera {
    pos: DVec3,
    yaw: f32,
    pitch: f32,
    fly_speed: f32,
    held_mask: u32,
}

impl FreeCamera {
    fn from_look(eye: DVec3, target: DVec3) -> Self {
        let mut cam = Self {
            pos: eye,
            yaw: 0.0,
            pitch: 0.0,
            fly_speed: 24.0,
            held_mask: 0,
        };
        cam.sync_from_look(eye, target);
        cam
    }

    fn sync_from_look(&mut self, eye: DVec3, target: DVec3) {
        self.pos = eye;
        let dir = (target - eye).as_vec3().normalize_or_zero();
        if dir.length_squared() > 1e-5 {
            self.pitch = dir.y.clamp(-0.995, 0.995).asin();
            self.yaw = dir.x.atan2(dir.z);
        }
    }

    #[inline]
    fn key_down(&self, code: u32) -> bool {
        (self.held_mask & (1u32 << code)) != 0
    }

    fn forward(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(sy * cp, sp, cy * cp).normalize()
    }

    /// Consume all queued `InputEvent`s; returns `true` if user moved/dragged (auto-switches to Free-Fly).
    fn process_inputs(&mut self, rx: &crossbeam_channel::Receiver<InputEvent>) -> bool {
        let mut user_acted = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                InputEvent::KeyState { code, pressed } => {
                    if code < 32 {
                        if pressed {
                            self.held_mask |= 1u32 << code;
                            if matches!(
                                code,
                                input_keys::KEY_W
                                    | input_keys::KEY_S
                                    | input_keys::KEY_A
                                    | input_keys::KEY_D
                                    | input_keys::KEY_E
                                    | input_keys::KEY_Q
                                    | input_keys::KEY_SPACE
                            ) {
                                user_acted = true;
                            }
                        } else {
                            self.held_mask &= !(1u32 << code);
                        }
                    }
                }
                InputEvent::MouseDelta { dx, dy } => {
                    self.yaw -= dx * 0.0045;
                    self.pitch = (self.pitch - dy * 0.0045).clamp(-1.48, 1.48);
                    user_acted = true;
                }
                InputEvent::Scroll { delta } => {
                    self.fly_speed = (self.fly_speed * 1.15_f32.powf(delta)).clamp(2.5, 260.0);
                }
            }
        }
        user_acted
    }

    fn step(&mut self, dt: f32) -> (DVec3, DVec3) {
        let fwd = self.forward();
        let right = fwd.cross(Vec3::Y).normalize_or_zero();
        let mut move_dir = Vec3::ZERO;
        if self.key_down(input_keys::KEY_W) {
            move_dir += fwd;
        }
        if self.key_down(input_keys::KEY_S) {
            move_dir -= fwd;
        }
        if self.key_down(input_keys::KEY_D) {
            move_dir += right;
        }
        if self.key_down(input_keys::KEY_A) {
            move_dir -= right;
        }
        if self.key_down(input_keys::KEY_E) || self.key_down(input_keys::KEY_SPACE) {
            move_dir += Vec3::Y;
        }
        if self.key_down(input_keys::KEY_Q) || self.key_down(input_keys::KEY_CTRL) {
            move_dir -= Vec3::Y;
        }
        let speed_mult = if self.key_down(input_keys::KEY_SHIFT) {
            3.0
        } else {
            1.0
        };
        if move_dir.length_squared() > 1e-5 {
            self.pos += (move_dir.normalize() * (self.fly_speed * speed_mult * dt)).as_dvec3();
        }
        (self.pos, self.pos + (fwd * 20.0).as_dvec3())
    }
}

struct SendSurfaceHandles {
    window: raw_window_handle::RawWindowHandle,
    display: raw_window_handle::RawDisplayHandle,
}
// SAFETY: On Win32, RawWindowHandle/RawDisplayHandle hold plain HWND/HINSTANCE integer handles
// transferred once from the UI thread to the Game/RHI initialization path to create VkSurfaceKHR.
unsafe impl Send for SendSurfaceHandles {}

fn run_interactive_studio(
    scene: SceneKind,
    assets_root: PathBuf,
    width: u32,
    height: u32,
    npcs: usize,
) -> Result<()> {
    let (ui_bridge, mut engine_bridge) = create_ui_bridge();
    let (surf_tx, surf_rx) = crossbeam_channel::bounded::<SendSurfaceHandles>(1);

    // Spawn Game Thread waiting for gpui's native owned-popup Vulkan ViewportSurface HWND, then presenting live!
    std::thread::Builder::new()
        .name("engine-game-thread".into())
        .spawn(move || {
            let Ok(handles) = surf_rx.recv() else {
                return;
            };
            let mut engine = match EngineRuntime::new_with_surface(
                EngineConfig {
                    width,
                    height,
                    dag_cache_dir: Some(assets_root.join("baked_dag")),
                    ..Default::default()
                },
                handles.window,
                handles.display,
            ) {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("EngineRuntime surface init error: {e:#}");
                    return;
                }
            };
            let mut light_rig = match scene.build(&mut engine, &assets_root, npcs) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Scene build error: {e:#}");
                    return;
                }
            };
            let (init_eye, init_target) = scene.sample_camera(0.0);
            let _ = engine.world.update_streaming(init_eye);
            println!(
                "[Studio] Interactive Vulkan 1.3 Swapchain active | GPU: {} | Scene: {} | Entities: {} | NPCs: {} (WASD+Drag Free-Fly | F: Toggle Tour)",
                engine.render_thread.device_name,
                scene.label(),
                engine.world.last_streaming_stats.total_entities,
                engine.npcs.len(),
            );
            let tour_dur = scene.default_tour_seconds();
            let mut progress = 0.0f32;
            let mut free_cam = FreeCamera::from_look(init_eye, init_target);
            let mut frame_idx = 0u32;
            let dt = 1.0 / 60.0;
            while engine.drain_ui_commands(&mut engine_bridge) {
                if free_cam.process_inputs(&engine_bridge.input_rx) {
                    // Instant seamless handover from Auto-Tour into Free-Fly!
                    engine.tour_enabled = false;
                }
                engine.camera_fly_speed = free_cam.fly_speed;

                let (eye, target) = if engine.tour_enabled {
                    progress = (progress + dt / tour_dur) % 1.0;
                    let (e, t) = scene.sample_camera(progress);
                    free_cam.sync_from_look(e, t);
                    (e, t)
                } else {
                    free_cam.step(dt)
                };

                let cel = light_rig.update_day_night(&mut engine, dt);
                let jx = (halton((frame_idx % 8) + 1, 2) - 0.5) / (width as f32) * 2.0;
                let jy = (halton((frame_idx % 8) + 1, 3) - 0.5) / (height as f32) * 2.0;
                frame_idx = frame_idx.wrapping_add(1);
                let vp = engine.viewport_extent;
                let live_aspect = (vp[0].max(1) as f32) / (vp[1].max(1) as f32);
                let cam = make_camera_with_aspect(
                    eye,
                    target,
                    width,
                    height,
                    live_aspect,
                    engine.elapsed_s,
                    &cel,
                    [jx, jy],
                );
                if let Err(e) = engine.step_frame(cam, dt, false, Some(&mut engine_bridge), cel.phase) {
                    eprintln!("step_frame error: {e:#}");
                    break;
                }
            }
            let _ = engine.flush_gpu();
        })?;

    engine_ui::launch_gpui_studio(ui_bridge, move |vp| {
        if let (Some(window), Some(display)) = (vp.raw_window_handle(), vp.raw_display_handle()) {
            let _ = surf_tx.send(SendSurfaceHandles { window, display });
        }
    });
    Ok(())
}
