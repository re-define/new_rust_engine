//! NewRustEngine Studio Entry Point (`citadel-studio`):
//! - Default (no flag)          : Launches interactive `gpui` Studio window with live Vulkan 1.3
//!                                Swapchain rendering inside an owned Win32 viewport surface.
//! - `--scene kovir|skybridge|citadel`: Selects the 3.2 km Kovir Alpine Fjord (default), 1.2 km Skybridge, or Citadel.
//! - `--benchmark <frames>`     : Measures pure live GPU/CPU throughput (no host readback / video encode).
//! - `--record-video <out.mp4>` : Drives GT/RT/RHI + Physics + IO across the cinematic tour and encodes
//!                                a crisp high-bitrate native H.264 `.mp4` video.

mod citadel;
mod day_night;
mod kovir;
mod kovir_assets;
mod skybridge;
mod skybridge_assets;
mod tour;
mod video;

use anyhow::Result;
use citadel::{CitadelLightRig, build_citadel_scene, sync_npc_scene_graph_children};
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
    fn build(self, engine: &mut EngineRuntime, assets_root: &Path, npcs: usize) -> Result<CitadelLightRig> {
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
    let mut benchmark_frames: Option<u32> = None;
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
            "--benchmark" => {
                i += 1;
                benchmark_frames = Some(args[i].parse()?);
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

    if let Some(frames) = benchmark_frames {
        run_benchmark(scene, &assets_root, width, height, frames, npc_count)?;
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

    let dt = 1.0 / 60.0;
    // Warmup 10 frames so pipelines, meshes, mipmaps & streaming settle, then flush cleanly before timing
    for w in 0..10 {
        let cel = light_rig.update_day_night(&mut engine, dt);
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(eye, target, width, height, w as f32 * dt, &cel, [0.0, 0.0]);
        let _ = engine.step_frame(cam, dt, false, None, cel.phase)?;
    }
    engine.flush_gpu()?;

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
    let mut last_stream = engine_render_core::GpuStreamStats::default();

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
        last_stream = gs;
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
    println!("Geometry Load   : {:.2}M tris/frame (main pass) | {:.2}M tris/frame (main + shadow)", avg_tris / 1e6, avg_tris * 2.0 / 1e6);
    println!(
        "Two-Pass Hi-Z   : FrustumVis {:.0}/f | Pass1 Culled {:.0}/f | Pass2 Recovered {:.0}/f | Net Occluded {:.1}%",
        sum_frustum_vis as f64 / n,
        sum_hiz_culled as f64 / n,
        sum_hiz_recovered as f64 / n,
        hiz_cull_pct
    );
    println!(
        "VSM Clipmaps    : Req {:.1}/f | Cache Hit {:.1}% | Dirty Updates {:.1}/f | Physical Pool {}/128",
        sum_vsm_req as f64 / n,
        vsm_hit_pct,
        sum_vsm_dirty as f64 / n,
        last_stream.vsm_pool_used
    );
    println!(
        "GPU Streaming   : Geom Pages {}/{} (uploaded {}) | SVT Tiles {}/256 (hits {}, reqs {}/f)",
        last_stream.pages_resident,
        last_stream.pool_pages_total,
        last_stream.total_pages_uploaded,
        last_stream.svt_tiles_resident,
        last_stream.svt_cache_hits,
        last_stream.svt_feedback_requests
    );
    println!(
        "Streaming/Sim   : Migrations {} | Chunks Loaded {} / Unloaded {} | Physics Contacts {}",
        sum_migrations, sum_chunks_loaded, sum_chunks_unloaded, sum_contacts
    );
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
            ..Default::default()
        },
        None,
    )?;
    let mut light_rig = scene.build(&mut engine, assets_root, npcs)?;
    let _ = engine.world.update_streaming(scene.sample_camera(0.0).0)?;
    // Keep Kovir in crisp Afternoon -> Golden Alpine Hour across the showcase tour; full day->night arc on Skybridge/Citadel!
    light_rig.cycle_seconds = if scene == SceneKind::Kovir {
        (seconds * 9.5).max(120.0)
    } else {
        (seconds * 3.6).max(30.0)
    };
    println!(
        "Built {} in {:.2}s | GPU: {} | Entities: {} | 64KiB Blocks: {}/{} | Virtual Packages: {}",
        scene.label(),
        t_boot.elapsed().as_secs_f32(),
        engine.render_thread.device_name,
        engine.world.last_streaming_stats.total_entities,
        engine.world.arena.used_blocks_count(),
        engine.world.arena.total_blocks(),
        engine.registered_virtual_units.len(),
    );

    if let Some(dir) = keyframes_dir {
        std::fs::create_dir_all(dir)?;
    }

    let total_frames = ((seconds * fps as f32).round() as u32).max(1);
    let dt = 1.0 / (fps as f32);
    let mut recorder = video::Mp4VideoRecorder::new(width, height, fps, 22_000_000)?;

    // Warmup 4 frames so TAA history, mipmaps, Physics, and 64 KiB GPU virtual page streamer settle
    for w in 0..4 {
        let cel = light_rig.update_day_night(&mut engine, 0.0);
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(eye, target, width, height, w as f32 * dt, &cel, [0.0, 0.0]);
        let _ = engine.step_frame(cam, dt, false, None, cel.phase)?;
        sync_npc_scene_graph_children(&mut engine);
    }

    let mut total_gt = 0.0f32;
    let mut total_rt = 0.0f32;
    let mut total_rhi = 0.0f32;
    let mut total_tris = 0u64;
    let mut total_migrations = 0u64;
    let mut total_chunks_loaded = 0u64;
    let mut total_chunks_unloaded = 0u64;
    let mut total_contacts = 0u64;
    let t_rec = Instant::now();

    for f in 0..total_frames {
        let progress = f as f32 / (total_frames.saturating_sub(1).max(1) as f32);
        let cel = light_rig.update_day_night(&mut engine, dt);
        let (eye, target) = scene.sample_camera(progress);
        let jx = (halton((f % 8) + 1, 2) - 0.5) / (width as f32) * 2.0;
        let jy = (halton((f % 8) + 1, 3) - 0.5) / (height as f32) * 2.0;

        let cam = make_camera(eye, target, width, height, engine.elapsed_s, &cel, [jx, jy]);
        let outcome = engine.step_frame(cam, dt, true, None, cel.phase)?;
        sync_npc_scene_graph_children(&mut engine);

        total_gt += outcome.gt_ms;
        total_rt += outcome.metrics.rt_ms;
        total_rhi += outcome.metrics.rhi.last_submit_ms;
        total_tris += outcome.metrics.triangles_drawn;
        total_contacts += outcome.contacts_this_frame as u64;
        total_migrations += engine.world.last_streaming_stats.migrations_this_frame as u64;
        total_chunks_loaded += engine.world.last_streaming_stats.chunks_loaded_this_frame as u64;
        total_chunks_unloaded += engine.world.last_streaming_stats.chunks_unloaded_this_frame as u64;

        let rgba = outcome.rgba8.expect("readback RGBA8 frame");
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
                "Frame {:4}/{:4} ({:5.1}%) | {:05.2}h ({:<12}) | GT {:4.1} RT {:4.1} RHI {:4.1}ms | {:.2}M tris | Chunks A:{} D:{} P:{} U:{} | Ent {}",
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
                sync_npc_scene_graph_children(&mut engine);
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
