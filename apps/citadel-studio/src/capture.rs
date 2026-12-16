use crate::packages::StudioScene;
use crate::video;
use crate::{
    camera::{jitter, make_camera},
    packages,
};
use anyhow::Result;
use engine_runtime::FrameInput;
use std::path::Path;
use std::time::Instant;

const QUIET: u32 = 8;
const MAX_WARMUP: u32 = 304;

fn settled(stream: &engine_render_core::GpuStreamStats) -> bool {
    stream.geom_pages_uploaded_this_frame == 0
        && stream.geom_io_pending == 0
        && stream.svt_tiles_uploaded_this_frame == 0
        && stream.static_blocks.transition_rows == 0
}

/// Complete the jitter cycle and let the last page promotion finish without
/// advancing gameplay. A continuously oversubscribed pool must still produce
/// an image. Read back only candidate frames, and recheck their own uploads.
fn settle_view(
    engine: &mut engine_runtime::EngineRuntime,
    sky: &mut engine_runtime::scene::SceneClock,
    scene: &StudioScene,
    view: (glam::DVec3, glam::DVec3),
    size: [u32; 2],
    readback: bool,
) -> Result<(u32, bool, engine_runtime::FrameOutcome)> {
    const MIN: u32 = 40;
    let period = engine.reconstruction.jitter_phases().max(1);
    crate::camera::prime_view(&mut engine.world, scene.camera(), view, size)?;
    let mut quiet = 0;
    for frame in 1..=MAX_WARMUP {
        let input = if frame == 1 {
            FrameInput::WARMUP.with_camera_cut()
        } else {
            FrameInput::WARMUP
        };
        let cel = sky.publish_daylight(&mut engine.world, engine.hour_override, false, input);
        let camera = make_camera(
            scene.camera(),
            view,
            size,
            size,
            &cel,
            jitter(frame - 1, size[0], size[1]),
        );
        let candidate = frame == MAX_WARMUP
            || (frame >= MIN && frame.is_multiple_of(period) && quiet + 1 >= QUIET);
        let out = engine.step_frame(camera, input, readback && candidate, None, cel.phase)?;
        let idle = settled(&out.metrics.gpu_stream);
        quiet = if idle { quiet + 1 } else { 0 };
        if frame == MAX_WARMUP || (candidate && quiet >= QUIET) {
            return Ok((frame, quiet >= QUIET, out));
        }
    }
    unreachable!("bounded capture always selects its last frame")
}

/// Independent viewpoints, fixed simulation, the production temporal and post passes.
pub(super) fn shots(
    scene: StudioScene,
    assets: &Path,
    dir: &Path,
    run: packages::StudioRun,
    mut positions: Vec<f32>,
) -> Result<()> {
    let [w, h] = run.size;
    std::fs::create_dir_all(dir)?;
    let (mut engine, mut clock) = packages::load_offscreen(&scene, assets, &run)?;
    engine.synchronous_streaming = true;
    engine.use_scene_camera = true;
    if positions.is_empty() {
        positions.extend(clock.audit_shots.iter().map(|s| s.1));
    }
    for (i, t) in positions.into_iter().enumerate() {
        let view = scene.sample_camera(t);
        let (frames, settled, out) =
            settle_view(&mut engine, &mut clock, &scene, view, run.size, true)?;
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
            if settled { "converged" } else { "capped" }
        );
    }
    engine.flush_gpu()
}

/// Largest pair of consecutive opposite luminance changes and the last value.
/// A single transition or monotone fade is not oscillation.
fn oscillation(frames: &[Vec<u8>], p: usize) -> (f32, f32) {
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
    (osc_peak, prev_l)
}

pub(super) fn run_flicker_audit(
    scene: StudioScene,
    assets_root: &Path,
    out_dir: &Path,
    run: packages::StudioRun,
) -> Result<()> {
    let [width, height] = run.size;
    std::fs::create_dir_all(out_dir)?;
    let (mut engine, mut clock) = packages::load_offscreen(&scene, assets_root, &run)?;
    engine.synchronous_streaming = true;
    clock.cycle_seconds = 323.0;

    // Keep the original no-jitter and cold-jitter controls comparable with
    // earlier captures. Also measure a history that was *already* jittered.
    enum Sampling {
        Fixed,
        Cold,
        Steady,
    }
    let controls = clock
        .audit_shots
        .first()
        .into_iter()
        .flat_map(|&(_, progress, _)| {
            [
                ("held_no_jitter", progress, false, true, Sampling::Fixed),
                ("held_jitter", progress, false, true, Sampling::Cold),
                ("steady_jitter", progress, false, true, Sampling::Steady),
                ("steady_motion", progress, false, false, Sampling::Steady),
            ]
        });
    for (label, progress, moving_sun, held, sampling) in clock
        .audit_shots
        .iter()
        .map(|&(name, t, moving)| (name, t, moving, false, Sampling::Cold))
        .chain(controls)
    {
        let input = if held {
            FrameInput::WARMUP
        } else {
            FrameInput::offline(30)?
        };
        engine.day_cycle_enabled = moving_sun;
        let (eye, target) = scene.sample_camera(progress);
        crate::camera::prime_view(&mut engine.world, scene.camera(), (eye, target), run.size)?;
        let warmup = if held || matches!(sampling, Sampling::Steady) {
            32
        } else {
            8
        };
        for warm in 0..warmup {
            let input = if warm == 0 {
                input.with_camera_cut()
            } else {
                input
            };
            let cel = clock.publish_daylight(
                &mut engine.world,
                engine.hour_override,
                engine.day_cycle_enabled,
                input,
            );
            let cam = make_camera(
                scene.camera(),
                (eye, target),
                [width, height],
                [width, height],
                &cel,
                if matches!(sampling, Sampling::Steady) {
                    jitter(warm, width, height)
                } else {
                    [0.; 2]
                },
            );
            let _ = engine.step_frame(cam, input, false, None, cel.phase)?;
        }

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for f in 0..16u32 {
            let cel = clock.publish_daylight(
                &mut engine.world,
                engine.hour_override,
                engine.day_cycle_enabled,
                input,
            );
            let offset = if !matches!(sampling, Sampling::Fixed) {
                jitter(f, width, height)
            } else {
                [0.; 2]
            };
            let cam = make_camera(
                scene.camera(),
                (eye, target),
                [width, height],
                [width, height],
                &cel,
                offset,
            );
            let out = engine.step_frame(cam, input, true, None, cel.phase)?;
            let gs = out.metrics.gpu_stream;
            if f == 5 || f == 10 || f == 15 {
                let cands_est =
                    gs.tri_clusters_pass1 + gs.tri_clusters_hiz_culled + gs.voxel_clusters_visible;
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
                    gs.shadow_bricks,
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
            let (osc_peak, prev_l) = oscillation(&frames, p);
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

pub(super) fn run_video_capture(
    scene: StudioScene,
    assets_root: &Path,
    out_mp4: &Path,
    keyframes_dir: Option<&Path>,
    stream_report: Option<&Path>,
    run: packages::StudioRun,
    timing: crate::cli::Timing,
) -> Result<()> {
    let [width, height] = run.size;
    let npcs = run.npcs;
    let crate::cli::Timing { fps, seconds } = timing;
    let t_boot = Instant::now();
    println!("=== NewRustEngine Video Recorder ({}) ===", scene.label());
    println!("Assets:  {}", assets_root.display());
    println!(
        "Output:  {} ({width}x{height} @ {fps} fps, {seconds:.1}s, {npcs} UAF NPCs)",
        out_mp4.display()
    );

    let (mut engine, mut clock) = packages::load_offscreen(&scene, assets_root, &run)?;
    let start = packages::scene_view(&scene, &engine, 0.);
    engine.synchronous_streaming = true;
    engine.use_scene_camera = true;
    clock.apply_video_duration(seconds);
    println!(
        "Built {} in {:.2}s | GPU: {} | Entities: {} | 64KiB Blocks: {}/{}",
        scene.label(),
        t_boot.elapsed().as_secs_f32(),
        engine.render_thread.device_name,
        engine.world.last_streaming_stats.total_entities,
        engine.world.arena().used_blocks_count(),
        engine.world.arena().total_blocks(),
    );

    if let Some(dir) = keyframes_dir {
        std::fs::create_dir_all(dir)?;
    }

    let total_frames = ((seconds * fps as f32).round() as u32).max(1);
    let input = FrameInput::offline(fps)?;
    let mut recorder = video::Mp4VideoRecorder::new(width, height, fps, 22_000_000)?;

    let t_warm = Instant::now();
    let (warm_frames, settled, _) =
        settle_view(&mut engine, &mut clock, &scene, start, run.size, false)?;
    println!(
        "Streaming warm-up: {} frames in {:.2}s ({})",
        warm_frames,
        t_warm.elapsed().as_secs_f32(),
        if settled {
            "converged"
        } else {
            "pool-bound, capped"
        },
    );

    let mut streaming = stream_report
        .map(|path| crate::stream_report::Report::start(path, &engine.world))
        .transpose()?;
    let mut total_gt = 0.0f32;
    let mut total_rt = 0.0f32;
    let mut total_rhi = 0.0f32;
    let mut total_tris = 0u64;
    let mut total_migrations = 0u64;
    let mut total_chunks_loaded = 0u64;
    let mut total_chunks_unloaded = 0u64;
    let mut total_contacts = 0u64;
    let mut prev_luma: Option<f64> = None;
    let mut prev_dark_pct: Option<f64> = None;
    let mut max_luma_jump = 0.0f64;
    let mut max_luma_jump_frame = 0u32;
    let mut max_dark_jump = 0.0f64;
    let mut max_dark_jump_frame = 0u32;
    let mut luma_spikes = 0u32;
    let mut sum_luma_delta = 0.0f64;
    let t_rec = Instant::now();

    for f in 0..total_frames {
        let progress = f as f32 / (total_frames.saturating_sub(1).max(1) as f32);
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
        let outcome = engine.step_frame(cam, input, true, None, cel.phase)?;

        total_gt += outcome.gt_ms;
        total_rt += outcome.metrics.rt_ms;
        total_rhi += outcome.metrics.rhi.last_submit_ms;
        total_tris += outcome.metrics.gpu_stream.candidate_triangles.total();
        total_contacts += outcome.contacts_this_frame as u64;
        total_migrations += engine.world.last_streaming_stats.migrations_this_frame as u64;
        total_chunks_loaded += engine.world.last_streaming_stats.chunks_loaded_this_frame as u64;
        total_chunks_unloaded +=
            engine.world.last_streaming_stats.chunks_unloaded_this_frame as u64;

        let rgba = outcome.rgba8.expect("readback RGBA8 frame");

        // Screen brightness and dark pixel share include changes in framing.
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
        if let (Some(pl), Some(pd)) = (prev_luma, prev_dark_pct) {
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
                    "  [TEMPORAL WARN] Frame {:4}: dLuma={:.2} ({:.1}->{:.1}), dDarkFrac={:.2}% ({:.1}%->{:.1}%)",
                    f, dl, pl, mean_luma, dd, pd, dark_frac
                );
            }
        }
        if let (Some(report), Some(cam)) = (&mut streaming, lens) {
            let view = crate::stream_report::View::rendered(&cam, outcome.rendered_view);
            anyhow::ensure!(
                outcome.metrics.frame_id == outcome.time.frame_id,
                "readback frame mismatch"
            );
            let blocks = outcome.metrics.gpu_stream.static_blocks;
            report.record(
                outcome.time.frame_id,
                &engine.world,
                view,
                Some(crate::stream_report::VideoSample {
                    index: f,
                    pts_s: f64::from(f) / f64::from(fps),
                    luma: mean_luma,
                    dark_pct: dark_frac,
                    overlap_rows: blocks.transition_rows,
                    clipped: blocks.skipped_transitions,
                }),
            )?;
        }
        prev_luma = Some(mean_luma);
        prev_dark_pct = Some(dark_frac);

        recorder.push_rgba8_frame(&rgba)?;

        // Save 7 representative keyframe PNGs across the tour for visual QA
        if let Some(dir) = keyframes_dir {
            let shot_step = (total_frames / 6).max(1);
            if f % shot_step == 0 || f + 1 == total_frames {
                let img =
                    image::RgbaImage::from_raw(width, height, rgba).expect("valid RGBA image");
                img.save(dir.join(format!("shot_{:04}.png", f)))?;
            }
        }

        if f % 45 == 0 || f + 1 == total_frames {
            let st = engine.world.last_streaming_stats;
            println!(
                "Frame {:4}/{:4} ({:5.1}%) | {:05.2}h ({:<12}) | GT {:4.1} RT {:4.1} RHI {:4.1}ms | {:.2}M candidate tris | Chunks A:{} D:{} P:{} U:{} | Ent {} (Wind:{})",
                f + 1,
                total_frames,
                progress * 100.0,
                cel.hour,
                cel.phase,
                outcome.gt_ms,
                outcome.metrics.rt_ms,
                outcome.metrics.rhi.last_submit_ms,
                outcome.metrics.gpu_stream.candidate_triangles.total() as f64 / 1e6,
                st.active_chunks,
                st.dormant_chunks,
                st.proxy_chunks,
                st.unloaded_blueprints,
                st.total_entities,
                outcome.metrics.skeletal_foliage_entities,
            );
        }
    }

    if let Some(report) = streaming {
        report.finish()?;
    }
    let (encoded_frames, mp4_bytes) = recorder.finish(out_mp4)?;
    let wall_s = t_rec.elapsed().as_secs_f32();
    let n = total_frames as f32;
    println!("=== Capture Complete ===");
    let time = engine.frame_time();
    println!(
        "Simulation clock: {:.6} s, {} fixed steps, {} warmup frames",
        time.game_end_s, time.steps.last_step, warm_frames
    );
    println!(
        "Saved {} ({:.2} MiB, {} frames @ {} fps) in {:.2}s",
        out_mp4.display(),
        mp4_bytes as f64 / (1024.0 * 1024.0),
        encoded_frames,
        fps,
        wall_s
    );
    println!(
        "Avg Timings: GT {:.2} ms | RT {:.2} ms | RHI {:.2} ms | Avg {:.2}M candidate tris/frame",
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
        "Temporal Stability : Avg dLuma {:.3}/255 | Max dLuma {:.2}/255 (f={}) | Max dDarkFrac {:.2}% (f={}) | Spikes: {}",
        sum_luma_delta / (total_frames.saturating_sub(1).max(1) as f64),
        max_luma_jump,
        max_luma_jump_frame,
        max_dark_jump,
        max_dark_jump_frame,
        luma_spikes
    );
    Ok(())
}

#[cfg(test)]
mod tests;
