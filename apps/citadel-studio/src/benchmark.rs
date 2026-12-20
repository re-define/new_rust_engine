mod report;
mod stats;

use crate::gpu_report;
use crate::packages::StudioScene;
use crate::{
    camera::{jitter, make_camera},
    packages,
};
use anyhow::Result;
use engine_runtime::FrameInput;
use report::SummaryParams;
use stats::{CpuSimAccum, RenderAccum};
use std::path::Path;
use std::time::Instant;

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
    report::print_header(&engine, run.size, t_boot.elapsed().as_secs_f32());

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
    let mut gpu_profile = options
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
    let mut render = RenderAccum::default();
    let mut cpu = CpuSimAccum::new(&engine, frames);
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
            render.record(
                &out.metrics,
                first_frame,
                f - 1,
                geometry.raster_audit,
                &mut memory,
            )?;
        }
        if let Some(report) = &mut gpu_profile {
            report.collect()?;
        }
        cpu.record_frame(&engine, &out);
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
    render.record(
        last,
        first_frame,
        frames - 1,
        geometry.raster_audit,
        &mut memory,
    )?;
    let vt = last.gpu_stream.svt_io;
    println!(
        "VTEX IO         startup={} source={} full={} requested={} pending={} ready={} peak_pending={} peak_ready_bytes={} failed={} expired={}",
        vt.startup_bytes,
        vt.source_bytes,
        vt.full_tile_bytes,
        vt.submitted_tiles,
        vt.pending,
        vt.ready,
        render.peak_tiles,
        render.peak_ready,
        vt.failed_tiles,
        vt.expired_tiles
    );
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
    report::print_summary(
        &engine,
        last,
        &render,
        &mut cpu,
        SummaryParams {
            size: run.size,
            frames,
            warmup_s,
            wall_s,
            raster_audit: geometry.raster_audit,
        },
    );
    if let Some(report) = gpu_profile {
        report.finish(frames)?;
    }
    Ok(())
}
