//! Headless live GPU/CPU benchmark driver, telemetry accumulators, and summary printer.

mod queues;
mod report;
mod stats;

use crate::{gpu_report, memory_report, stream_report};
use anyhow::{Context, Result, ensure};
use engine_render_api::{CameraSnapshot, GeometryTuning};
use engine_runtime::camera::{jitter, make_camera, prime_view, scene_view};
use engine_runtime::{
    EngineRuntime, FrameInput, GpuProfileMode, Trace,
    scene::{SceneClock, ScenePackage},
};
pub use queues::QueueCheck;
use report::SummaryParams;
use stats::{CpuSimAccum, RenderAccum};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const WARMUP_FRAMES: u64 = 10;

pub struct BenchmarkOptions {
    pub profile: Option<PathBuf>,
    pub profile_mode: GpuProfileMode,
    pub shadow_limit: u32,
    pub check_queues: Option<QueueCheck>,
    pub geometry: GeometryTuning,
    pub memory_report: Option<PathBuf>,
    pub gpu_budget_bytes: u64,
}

impl Default for BenchmarkOptions {
    fn default() -> Self {
        Self {
            profile: None,
            profile_mode: GpuProfileMode::Isolated,
            shadow_limit: u32::MAX,
            check_queues: None,
            geometry: GeometryTuning::default(),
            memory_report: None,
            gpu_budget_bytes: 0,
        }
    }
}

/// Per-invocation parameters for [`run_benchmark`].
pub struct BenchmarkRun<'a> {
    pub size: [u32; 2],
    pub trace: &'a Trace,
    pub boot_s: f32,
    pub frames: u32,
    pub options: BenchmarkOptions,
    pub stream_report_path: Option<&'a Path>,
}

/// Measure pure live Vulkan GPU/CPU rendering throughput (no RGBA8 GPU->CPU readback or video encode).
pub fn run_benchmark(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    run: BenchmarkRun<'_>,
) -> Result<()> {
    let BenchmarkRun {
        size,
        trace,
        boot_s,
        frames,
        options,
        stream_report_path,
    } = run;
    ensure!(frames > 0, "benchmark requires at least one measured frame");
    let [width, height] = size;
    engine.render_config.page_budgets.shadow_job_limit = options.shadow_limit;
    engine.render_config.gpu_memory_budget_bytes = options.gpu_budget_bytes;
    let geometry = options.geometry;
    engine.render_config.geometry = geometry;
    println!("NDAG settings {geometry:?}");
    engine.studio.use_scene_camera = true;
    let start = scene_view(scene, engine, 0.);
    {
        let _scope = trace.startup().span("Startup", "PrimeView");
        prime_view(&mut engine.world, scene.camera(), start, size)?;
    }
    report::print_header(engine, size, boot_s);

    let input = FrameInput::BENCHMARK;
    let warmup_s = run_warmup(engine, clock, scene, size, input)?;
    // Keep the warm-up frames out of the GPU sample set.
    let first_frame = engine
        .frame_time()
        .frame_id
        .checked_add(1)
        .context("benchmark frame ID overflow")?;
    let end_frame = first_frame
        .checked_add(u64::from(frames))
        .context("benchmark frame range overflow")?;
    let mut render = if options.check_queues.is_some() {
        RenderAccum::checked(engine.render_thread.latest_metrics(), frames)?
    } else {
        RenderAccum::default()
    };
    let resolved_before = engine.reconstruction.evaluations();
    let mut reporters =
        BenchmarkReporters::start(engine, &options, stream_report_path, first_frame)?;

    let mut last_view = None;
    let mut cpu = CpuSimAccum::new(engine, frames);
    let t0 = Instant::now();
    for f in 0..frames {
        let progress = f as f32 / frames as f32;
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

        let lens = reporters.streaming.as_ref().map(|_| cam.clone());
        let out = engine.step_frame(cam, input, false, None, cel.phase)?;
        if options.check_queues.is_some() && f == frames - 1 {
            last_view = Some((
                make_camera(scene.camera(), out.rendered_view, size, size, &cel, offset),
                cel.phase,
            ));
        }
        reporters.record_stream(&engine.world, &out, lens)?;
        if f > 0 {
            render.record(
                &out.metrics,
                first_frame,
                f - 1,
                geometry.raster_audit,
                &mut reporters.memory,
            )?;
        }
        reporters.collect_gpu()?;
        cpu.record_frame(engine, &out);
    }
    // Wait for all in-flight pipelined frames to complete on GPU before stopping the benchmark clock!
    engine.flush_gpu()?;

    let wall_s = t0.elapsed().as_secs_f64();
    verify_reconstruction(engine, resolved_before, frames)?;
    let last = engine.render_thread.latest_metrics();
    render.record(
        last,
        first_frame,
        frames - 1,
        geometry.raster_audit,
        &mut reporters.memory,
    )?;
    print_vtex_io(last, &render);
    reporters.finish_stream_and_memory(engine, end_frame)?;
    report::print_simulation(engine, last, &mut cpu, frames);
    reporters.finish_gpu(frames)?;
    // Preserve the measured RT, RDG and memory result before the worker
    // publishes any drain replies. Only their retired counters are in scope.
    let saved;
    let last = if let Some((camera, phase)) = last_view {
        saved = last.clone();
        drain_feedback(
            engine,
            &mut render,
            camera,
            phase,
            geometry.raster_audit,
            trace,
        )?;
        &saved
    } else {
        last
    };
    report::print_summary(
        last,
        &render,
        &mut cpu,
        SummaryParams {
            size,
            frames,
            warmup_s,
            wall_s,
            raster_audit: geometry.raster_audit,
        },
    );
    if let Some(check) = options.check_queues {
        check.verify(&render)?;
    }
    Ok(())
}

/// A GPU flush waits for the work but feedback is mapped on slot reuse.
/// Freeze the final rendered view and game clock, keeping all extra work
/// outside throughput, timestamp, streaming and memory measurements.
fn drain_feedback(
    engine: &mut EngineRuntime,
    render: &mut RenderAccum,
    camera: CameraSnapshot,
    phase: &str,
    raster_audit: bool,
    trace: &Trace,
) -> Result<()> {
    let pending = render
        .feedback
        .as_ref()
        .context("missing feedback window")?
        .pending();
    ensure!(
        (1..=WARMUP_FRAMES).contains(&pending),
        "unexpected feedback backlog {pending}"
    );
    let saved_camera = engine.studio.use_scene_camera;
    engine.studio.use_scene_camera = false;
    let result = (|| {
        for step in 0..pending {
            let out = engine.step_frame(camera.clone(), FrameInput::WARMUP, false, None, phase)?;
            trace
                .frame(out.time.frame_id)
                .mark("Benchmark", "FeedbackDrain", &[]);
            ensure!(
                out.rendered_view == (camera.world_pos, camera.target),
                "camera changed during feedback drain"
            );
            if step > 0 {
                render.record_feedback(&out.metrics, raster_audit)?;
            }
        }
        engine.flush_gpu()?;
        render.record_feedback(engine.render_thread.latest_metrics(), raster_audit)?;
        println!(
            "GPU feedback    measured through frame {} ({pending} untimed drain submissions)",
            engine.frame_time().frame_id - pending
        );
        Ok(())
    })();
    engine.studio.use_scene_camera = saved_camera;
    result
}

struct BenchmarkReporters<'a> {
    gpu_profile: Option<gpu_report::Report<'a>>,
    memory: Option<memory_report::Report<std::io::BufWriter<std::fs::File>>>,
    streaming: Option<stream_report::Report>,
}

impl<'a> BenchmarkReporters<'a> {
    fn start(
        engine: &EngineRuntime,
        options: &'a BenchmarkOptions,
        stream_report_path: Option<&Path>,
        first_frame: u64,
    ) -> Result<Self> {
        let gpu_profile = options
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
        let memory = options
            .memory_report
            .as_deref()
            .map(|path| memory_report::Report::start(path, first_frame))
            .transpose()?;
        let streaming = stream_report_path
            .map(|path| stream_report::Report::start(path, &engine.world))
            .transpose()?;
        Ok(Self {
            gpu_profile,
            memory,
            streaming,
        })
    }

    fn record_stream(
        &mut self,
        world: &engine_world::World,
        out: &engine_runtime::FrameOutcome,
        lens: Option<CameraSnapshot>,
    ) -> Result<()> {
        if let (Some(report), Some(cam)) = (&mut self.streaming, lens) {
            let view = stream_report::View::rendered(&cam, out.rendered_view);
            report.record(out.time.frame_id, world, view, None)?;
        }
        Ok(())
    }

    fn collect_gpu(&mut self) -> Result<()> {
        if let Some(report) = &mut self.gpu_profile {
            report.collect()?;
        }
        Ok(())
    }

    fn finish_stream_and_memory(&mut self, engine: &EngineRuntime, end_frame: u64) -> Result<()> {
        if let Some(report) = self.streaming.take() {
            report.finish()?;
        }
        if let Some(report) = self.memory.take() {
            finish_memory_report(engine, report, end_frame)?;
        }
        Ok(())
    }

    fn finish_gpu(self, frames: u32) -> Result<()> {
        if let Some(report) = self.gpu_profile {
            report.finish(frames)?;
        }
        Ok(())
    }
}

/// Warm up `WARMUP_FRAMES` frames so pipelines, meshes, mipmaps, and streaming settle,
/// then flush cleanly before timing begins.
fn run_warmup(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    input: FrameInput,
) -> Result<f32> {
    let t_warm = Instant::now();
    for _ in 0..WARMUP_FRAMES {
        let cel = clock.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            engine.studio.day_cycle_enabled,
            input,
        );
        let (eye, target) = scene.sample_camera(0.0);
        let cam = make_camera(scene.camera(), (eye, target), size, size, &cel, [0.0, 0.0]);
        engine.step_frame(cam, input, false, None, cel.phase)?;
    }
    engine.flush_gpu()?;
    Ok(t_warm.elapsed().as_secs_f32())
}

fn verify_reconstruction(engine: &EngineRuntime, resolved_before: u64, frames: u32) -> Result<()> {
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
        ensure!(
            !resolve.failed() && evaluations == u64::from(frames),
            "incomplete reconstruction during benchmark"
        );
    }
    Ok(())
}

fn print_vtex_io(last: &engine_runtime::RenderThreadMetrics, render: &RenderAccum) {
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
}

fn finish_memory_report(
    engine: &EngineRuntime,
    report: memory_report::Report<std::io::BufWriter<std::fs::File>>,
    end_frame: u64,
) -> Result<()> {
    report.finish(end_frame)?;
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
    Ok(())
}
