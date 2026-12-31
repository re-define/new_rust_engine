//! Headless still-shot, temporal flicker audit, and H.264 MP4 video capture runners.

mod audit;
mod flicker;
mod quality;
pub use audit::oscillation;
pub use flicker::run_flicker_audit;
pub use quality::{QualityProfile, run_quality_gate};

use crate::{mib, stream_report, video};
use anyhow::{Context, Result, ensure};
use engine_runtime::camera::{jitter, make_camera, prime_view, scene_view};
use engine_runtime::{
    EngineRuntime, FrameInput, FrameOutcome, RenderThreadMetrics,
    scene::{SceneClock, ScenePackage},
};
use std::path::Path;
use std::time::Instant;

pub const QUIET: u32 = 8;
pub const MAX_WARMUP: u32 = 304;

pub struct VideoTiming {
    pub fps: u32,
    pub seconds: f32,
}

/// Rec.709 relative luminance (`0..=255` scale) for an RGB/RGBA8 pixel slice.
pub fn luma(rgba: &[u8]) -> f64 {
    0.2126 * rgba[0] as f64 + 0.7152 * rgba[1] as f64 + 0.0722 * rgba[2] as f64
}

pub fn settled(stream: &engine_runtime::GpuStreamStats) -> bool {
    stream.geom_pages_uploaded_this_frame == 0
        && stream.geom_io_pending == 0
        && stream.svt_tiles_uploaded_this_frame == 0
        && stream.svt_io.pending == 0
        && stream.static_blocks.transition_rows == 0
}

/// A pipelined submission returns the previous RT reply. After a flush or a
/// synchronous readback that same reply can be observed again. Count it once.
struct QuietWindow {
    through: u64,
    consecutive: u32,
}

impl QuietWindow {
    fn observe(&mut self, metrics: &RenderThreadMetrics) -> Result<()> {
        if metrics.frame_id == self.through {
            return Ok(());
        }
        ensure!(
            metrics.fresh_delivery && self.through.checked_add(1) == Some(metrics.frame_id),
            "missing warmup reply after frame {}, received {} (fresh={})",
            self.through,
            metrics.frame_id,
            metrics.fresh_delivery
        );
        self.through = metrics.frame_id;
        self.consecutive = if settled(&metrics.gpu_stream) {
            self.consecutive + 1
        } else {
            0
        };
        Ok(())
    }
}

/// Complete the jitter cycle and let the last page promotion finish without
/// advancing gameplay. A continuously oversubscribed pool must still produce
/// an image. Read back only candidate frames, and recheck their own uploads.
pub fn settle_view(
    engine: &mut EngineRuntime,
    sky: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    view: (glam::DVec3, glam::DVec3),
    size: [u32; 2],
    readback: bool,
) -> Result<(u32, bool, FrameOutcome)> {
    const MIN: u32 = 40;
    let period = engine.reconstruction.jitter_phases().max(1);
    prime_view(&mut engine.world, scene.camera(), view, size)?;
    let mut quiet = QuietWindow {
        through: engine.frame_time().frame_id,
        consecutive: 0,
    };
    for frame in 1..=MAX_WARMUP {
        let input = if frame == 1 {
            FrameInput::WARMUP.with_camera_cut()
        } else {
            FrameInput::WARMUP
        };
        let cel = sky.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            false,
            input,
        );
        let camera = make_camera(
            scene.camera(),
            view,
            size,
            size,
            &cel,
            jitter(frame - 1, size[0], size[1]),
        );
        let candidate = frame == MAX_WARMUP
            || (frame >= MIN && frame.is_multiple_of(period) && quiet.consecutive + 1 >= QUIET);
        if candidate && readback && quiet.through < engine.frame_time().frame_id {
            // A synchronous submission would otherwise hide its predecessor.
            engine.flush_gpu()?;
            quiet.observe(engine.render_thread.latest_metrics())?;
        }
        let mut out = engine.step_frame(camera, input, readback && candidate, None, cel.phase)?;
        quiet.observe(&out.metrics)?;
        if !candidate {
            continue;
        }
        if !readback && quiet.through < out.time.frame_id {
            engine.flush_gpu()?;
            out.metrics = engine.render_thread.latest_metrics().clone();
            quiet.observe(&out.metrics)?;
        }
        ensure!(
            quiet.through == out.time.frame_id,
            "warmup ended on stale render frame {} for {}",
            quiet.through,
            out.time.frame_id
        );
        if frame == MAX_WARMUP || quiet.consecutive >= QUIET {
            return Ok((frame, quiet.consecutive >= QUIET, out));
        }
    }
    unreachable!("bounded capture always selects its last frame")
}

/// Independent viewpoints, fixed simulation, production temporal and post passes.
pub fn run_shots(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    dir: &Path,
    mut positions: Vec<f32>,
) -> Result<()> {
    let [w, h] = size;
    std::fs::create_dir_all(dir)?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = false;
    if positions.is_empty() {
        positions.extend(clock.audit_shots.iter().map(|s| s.1));
    }
    for (i, t) in positions.into_iter().enumerate() {
        let view = scene.sample_camera(t);
        let (frames, converged, out) = settle_view(engine, clock, scene, view, size, true)?;
        let path = dir.join(format!("shot_{i:02}.png"));
        let rgba = out
            .rgba8
            .ok_or_else(|| anyhow::anyhow!("missing still readback"))?;
        image::save_buffer(&path, &rgba, w, h, image::ColorType::Rgba8)?;
        let stream = out.metrics.gpu_stream;
        println!(
            "{}  t={t:.4}  {} instances, {} HLOD pages, {frames} warmup frames ({})",
            path.display(),
            stream.gpu_scene_instances,
            stream.static_blocks.aggregated_pages,
            if converged { "converged" } else { "capped" }
        );
    }
    engine.flush_gpu()
}

/// Per-invocation parameters for [`run_video_capture`].
pub struct VideoCaptureRun<'a> {
    pub size: [u32; 2],
    pub npcs: usize,
    pub boot_s: f32,
    pub assets_root: &'a Path,
    pub out_mp4: &'a Path,
    pub keyframes_dir: Option<&'a Path>,
    pub stream_report_path: Option<&'a Path>,
    pub timing: VideoTiming,
}

pub fn run_video_capture(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    run: VideoCaptureRun<'_>,
) -> Result<()> {
    let VideoCaptureRun {
        size,
        npcs,
        boot_s,
        assets_root,
        out_mp4,
        keyframes_dir,
        stream_report_path,
        timing,
    } = run;
    let [width, height] = size;
    let VideoTiming { fps, seconds } = timing;
    println!("=== NewRustEngine Video Recorder ({}) ===", scene.label());
    println!("Assets:  {}", assets_root.display());
    println!(
        "Output:  {} ({width}x{height} @ {fps} fps, {seconds:.1}s, {npcs} UAF NPCs)",
        out_mp4.display()
    );

    if let Some(dir) = keyframes_dir {
        std::fs::create_dir_all(dir)?;
    }

    let total_frames = ((seconds * fps as f32).round() as u32).max(1);
    let input = FrameInput::offline(fps)?;
    let mut recorder = video::Mp4VideoRecorder::new(out_mp4, width, height, fps, 22_000_000)?;
    let warm_frames = warm_up_video_capture(engine, clock, scene, size, boot_s, seconds)?;

    let mut streaming = stream_report_path
        .map(|path| stream_report::Report::start(path, &engine.world))
        .transpose()?;
    let mut stats = CaptureStats::default();
    let t_rec = Instant::now();

    for f in 0..total_frames {
        let progress = f as f32 / (total_frames.saturating_sub(1).max(1) as f32);
        let cel = clock.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            engine.studio.day_cycle_enabled,
            input,
        );
        let (eye, target) = scene_view(scene, engine, progress);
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
        let mut outcome = engine.step_frame(cam, input, true, None, cel.phase)?;
        ensure!(
            outcome.metrics.fresh_delivery && outcome.metrics.frame_id == outcome.time.frame_id,
            "video sample {f} received render frame {} for simulation frame {}",
            outcome.metrics.frame_id,
            outcome.time.frame_id
        );
        let rgba = outcome
            .rgba8
            .take()
            .with_context(|| format!("missing video readback at frame {f}"))?;
        let st = engine.world.last_streaming_stats;
        let (mean_luma, dark_frac) = stats.record_frame(f, &outcome, st, &rgba);

        if let (Some(report), Some(cam)) = (&mut streaming, lens) {
            record_video_stream_sample(
                report,
                &engine.world,
                &cam,
                &outcome,
                (f, fps),
                (mean_luma, dark_frac),
            )?;
        }

        recorder.push_rgba8_frame(&rgba)?;
        save_keyframe_if_due(keyframes_dir, f, total_frames, size, &rgba)?;

        if f.is_multiple_of(45) || f + 1 == total_frames {
            print_video_progress(f, total_frames, progress, &cel, &outcome, st);
        }
    }

    if let Some(report) = streaming {
        report.finish()?;
    }
    let (encoded_frames, mp4_bytes) = recorder.finish()?;
    let wall_s = t_rec.elapsed().as_secs_f32();
    println!("=== Capture Complete ===");
    let time = engine.frame_time();
    println!(
        "Simulation clock: {:.6} s, {} fixed steps, {} warmup frames",
        time.game_end_s, time.steps.last_step, warm_frames
    );
    println!(
        "Saved {} ({:.2} MiB, {} frames @ {} fps) in {:.2}s",
        out_mp4.display(),
        mib(mp4_bytes as u64),
        encoded_frames,
        fps,
        wall_s
    );
    stats.print_summary(total_frames);
    Ok(())
}

fn warm_up_video_capture(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    boot_s: f32,
    seconds: f32,
) -> Result<u32> {
    let start = scene_view(scene, engine, 0.);
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    clock.apply_video_duration(seconds);
    println!(
        "Built {} in {:.2}s | GPU: {} | Entities: {} | 64KiB Blocks: {}/{}",
        scene.label(),
        boot_s,
        engine.render_thread.device_name,
        engine.world.last_streaming_stats.total_entities,
        engine.world.arena().used_blocks_count(),
        engine.world.arena().total_blocks(),
    );
    let t_warm = Instant::now();
    let (warm_frames, converged, _) = settle_view(engine, clock, scene, start, size, false)?;
    println!(
        "Streaming warm-up: {} frames in {:.2}s ({})",
        warm_frames,
        t_warm.elapsed().as_secs_f32(),
        if converged {
            "converged"
        } else {
            "pool-bound, capped"
        },
    );
    Ok(warm_frames)
}

fn record_video_stream_sample(
    report: &mut stream_report::Report,
    world: &engine_world::World,
    cam: &engine_render_api::CameraSnapshot,
    outcome: &FrameOutcome,
    (frame, fps): (u32, u32),
    (mean_luma, dark_frac): (f64, f64),
) -> Result<()> {
    let view = stream_report::View::rendered(cam, outcome.rendered_view);
    let blocks = outcome.metrics.gpu_stream.static_blocks;
    report.record(
        outcome.time.frame_id,
        world,
        view,
        Some(stream_report::VideoSample {
            index: frame,
            pts_s: f64::from(frame) / f64::from(fps),
            luma: mean_luma,
            dark_pct: dark_frac,
            overlap_rows: blocks.transition_rows,
            clipped: blocks.skipped_transitions,
        }),
    )
}

/// Save 7 representative keyframe PNGs across the tour for visual QA.
fn save_keyframe_if_due(
    keyframes_dir: Option<&Path>,
    frame: u32,
    total_frames: u32,
    [width, height]: [u32; 2],
    rgba: &[u8],
) -> Result<()> {
    if let Some(dir) = keyframes_dir {
        let shot_step = (total_frames / 6).max(1);
        if frame.is_multiple_of(shot_step) || frame + 1 == total_frames {
            image::save_buffer(
                dir.join(format!("shot_{:04}.png", frame)),
                rgba,
                width,
                height,
                image::ColorType::Rgba8,
            )?;
        }
    }
    Ok(())
}

/// Screen brightness and dark pixel share (includes changes in framing).
fn sample_frame_luma(rgba: &[u8]) -> (f64, f64) {
    let mut luma_sum = 0.0f64;
    let mut dark_count = 0u64;
    let mut samples = 0u64;
    for px in rgba.as_chunks::<4>().0.iter().step_by(17) {
        let y = luma(px);
        luma_sum += y;
        if y < 64.0 {
            dark_count += 1;
        }
        samples += 1;
    }
    let denom = samples.max(1) as f64;
    (luma_sum / denom, (dark_count as f64 * 100.0) / denom)
}

#[derive(Default)]
struct CaptureStats {
    total_gt: f32,
    total_rt: f32,
    total_rhi: f32,
    total_tris: u64,
    total_migrations: u64,
    total_chunks_loaded: u64,
    total_chunks_unloaded: u64,
    total_contacts: u64,
    prev_luma: Option<f64>,
    prev_dark_pct: Option<f64>,
    max_luma_jump: f64,
    max_luma_jump_frame: u32,
    max_dark_jump: f64,
    max_dark_jump_frame: u32,
    luma_spikes: u32,
    sum_luma_delta: f64,
}

impl CaptureStats {
    fn record_frame(
        &mut self,
        frame: u32,
        outcome: &FrameOutcome,
        st: engine_world::StreamingStats,
        rgba: &[u8],
    ) -> (f64, f64) {
        self.total_gt += outcome.gt_ms;
        self.total_rt += outcome.metrics.rt_ms;
        self.total_rhi += outcome.metrics.rhi.last_submit_ms;
        self.total_tris += outcome.metrics.gpu_stream.candidate_triangles.total();
        self.total_contacts += outcome.contacts_this_frame as u64;
        self.total_migrations += st.migrations_this_frame as u64;
        self.total_chunks_loaded += st.chunks_loaded_this_frame as u64;
        self.total_chunks_unloaded += st.chunks_unloaded_this_frame as u64;

        let (mean_luma, dark_frac) = sample_frame_luma(rgba);
        if let (Some(pl), Some(pd)) = (self.prev_luma, self.prev_dark_pct) {
            let dl = (mean_luma - pl).abs();
            let dd = (dark_frac - pd).abs();
            self.sum_luma_delta += dl;
            if dl > self.max_luma_jump {
                self.max_luma_jump = dl;
                self.max_luma_jump_frame = frame;
            }
            if dd > self.max_dark_jump {
                self.max_dark_jump = dd;
                self.max_dark_jump_frame = frame;
            }
            if dl > 2.5 || dd > 1.8 {
                self.luma_spikes += 1;
                println!(
                    "  [TEMPORAL WARN] Frame {:4}: dLuma={:.2} ({:.1}->{:.1}), dDarkFrac={:.2}% ({:.1}%->{:.1}%)",
                    frame, dl, pl, mean_luma, dd, pd, dark_frac
                );
            }
        }
        self.prev_luma = Some(mean_luma);
        self.prev_dark_pct = Some(dark_frac);
        (mean_luma, dark_frac)
    }

    fn print_summary(&self, total_frames: u32) {
        let n = total_frames as f32;
        println!(
            "Avg Timings: GT {:.2} ms | RT {:.2} ms | RHI {:.2} ms | Avg {:.2}M candidate tris/frame",
            self.total_gt / n,
            self.total_rt / n,
            self.total_rhi / n,
            (self.total_tris as f64 / n as f64) / 1e6
        );
        println!(
            "Live World Activity: {} Cross-Chunk Migrations | {} Chunk Upgrades / {} Downgrades | {} Physics Contacts",
            self.total_migrations,
            self.total_chunks_loaded,
            self.total_chunks_unloaded,
            self.total_contacts
        );
        println!(
            "Temporal Stability : Avg dLuma {:.3}/255 | Max dLuma {:.2}/255 (f={}) | Max dDarkFrac {:.2}% (f={}) | Spikes: {}",
            self.sum_luma_delta / (total_frames.saturating_sub(1).max(1) as f64),
            self.max_luma_jump,
            self.max_luma_jump_frame,
            self.max_dark_jump,
            self.max_dark_jump_frame,
            self.luma_spikes
        );
    }
}

fn print_video_progress(
    frame: u32,
    total_frames: u32,
    progress: f32,
    cel: &engine_runtime::scene::CelestialFrame,
    outcome: &FrameOutcome,
    st: engine_world::StreamingStats,
) {
    println!(
        "Frame {:4}/{:4} ({:5.1}%) | {:05.2}h ({:<12}) | GT {:4.1} RT {:4.1} RHI {:4.1}ms | {:.2}M candidate tris | Cells A:{} L:{} U:{} | FastGeo {}p/{}c/{}i | Ent {} (Wind:{})",
        frame + 1,
        total_frames,
        progress * 100.0,
        cel.hour,
        cel.phase,
        outcome.gt_ms,
        outcome.metrics.rt_ms,
        outcome.metrics.rhi.last_submit_ms,
        outcome.metrics.gpu_stream.candidate_triangles.total() as f64 / 1e6,
        st.activated_chunks,
        st.loaded_chunks,
        st.unloaded_blueprints,
        st.fast_geo_pages,
        st.fast_geo_clusters,
        st.fast_geo_instances,
        st.total_entities,
        outcome.metrics.skeletal_foliage_entities,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_requires_a_contiguous_quiet_window_through_its_own_reply() -> Result<()> {
        let mut quiet = QuietWindow {
            through: 31,
            consecutive: 0,
        };
        let mut m = RenderThreadMetrics {
            fresh_delivery: true,
            ..Default::default()
        };
        for frame in 32..=38 {
            m.frame_id = frame;
            quiet.observe(&m)?;
        }
        // A duplicate after a flush must not satisfy the eight-frame gate.
        quiet.observe(&m)?;
        assert_eq!(quiet.consecutive, 7);
        m.frame_id = 40;
        assert!(quiet.observe(&m).is_err());
        m.frame_id = 39;
        m.gpu_stream.svt_tiles_uploaded_this_frame = 1;
        quiet.observe(&m)?;
        m.gpu_stream.svt_tiles_uploaded_this_frame = 0;
        for frame in 40..=47 {
            m.frame_id = frame;
            quiet.observe(&m)?;
            assert_eq!(quiet.consecutive >= QUIET, frame == 47);
        }
        m.frame_id = 48;
        m.gpu_stream.static_blocks.transition_rows = 1;
        quiet.observe(&m)?;
        assert_eq!(quiet.consecutive, 0);
        Ok(())
    }
}
