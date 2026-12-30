//! GPU memory telemetry, readback accounting, and submodule entry for VSM and surface swaps.
use super::*;
use engine_render_core::CameraSnapshot;
use engine_runtime::{EngineRuntime, scene::CelestialFrame};

mod shadows;
mod surfaces;

fn load_afterlight_view(
    run: &packages::StudioRun,
    camera_t: f32,
) -> Result<(EngineRuntime, StudioScene, CelestialFrame, CameraSnapshot)> {
    let scene = packages::afterlight()?;
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let cam = make_camera(
        scene.camera(),
        scene.sample_camera(camera_t),
        run.size,
        run.size,
        &cel,
        [0.; 2],
    );
    Ok((engine, scene, cel, cam))
}

// Root and streaming banks are appended on demand. Every committed byte must
// correspond to the capacity reported by the same frame, including unused slots.
fn assert_geometry_pool(metrics: &engine_runtime::RenderThreadMetrics) {
    let pool = metrics
        .gpu_memory
        .allocations
        .usage(engine_runtime::MemoryClass::GeometryPool);
    let stream = &metrics.gpu_stream;
    assert_eq!(pool.bytes, stream.geom_pool_bytes());
    assert_eq!(pool.peak_bytes, pool.bytes);
    assert!(stream.geom_resident_vram_bytes <= pool.bytes);
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn memory_telemetry_and_vsm_retry_recovery() -> Result<()> {
    use engine_render_core::{RenderOptions, ShadowMode};
    use engine_runtime::{MemoryClass, MemoryPressure};
    let run = packages::StudioRun {
        size: [641, 359],
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, scene, cel, cam) = load_afterlight_view(&run, 0.)?;
    let first = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
    let base = first.metrics.gpu_memory;
    assert_eq!(base.frame_id, first.time.frame_id);
    assert_eq!(first.metrics.frame_id, base.frame_id);
    assert_eq!(first.metrics.rhi.frame_index, base.frame_id);
    assert_eq!(first.metrics.gpu_stream.feedback_frame_id, None);
    assert_eq!(base.heaps_frame_id, base.frame_id);
    assert!(base.heaps.heap_bytes > 0);
    // Streaming may allocate a second template arena (two cursor readbacks) on
    // the second frame. Compare visibility with a resident, uncaptured frame.
    let steady = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
    assert_eq!(steady.metrics.gpu_stream.feedback_frame_id, None);
    let baseline = steady.metrics.gpu_memory.allocations;
    let readback = baseline.usage(MemoryClass::Readback);
    assert_geometry_pool(&first.metrics);
    assert_geometry_pool(&steady.metrics);
    let pool = baseline.usage(MemoryClass::GeometryPool);
    assert!(pool.bytes > 0 && readback.bytes > 0);
    assert!(base.allocations.usage(MemoryClass::Transient).bytes > 0);
    assert!(first.metrics.rdg.transient_heap_saved_bytes > 0);

    // A deliberately tiny target must only change the diagnostic state.
    engine.render_config.gpu_memory_budget_bytes = 1;
    engine.render_config.capture_visibility = true;
    let capture = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, cel.phase)?;
    let tagged = capture.metrics.gpu_memory;
    let extra = tagged.allocations.usage(MemoryClass::Readback);
    assert_eq!(tagged.pressure, MemoryPressure::Critical);
    assert_eq!(
        capture.metrics.gpu_stream.feedback_frame_id,
        Some(base.frame_id)
    );
    assert_eq!(tagged.heaps_frame_id, base.heaps_frame_id);
    assert_geometry_pool(&capture.metrics);
    assert_eq!(tagged.allocations.usage(MemoryClass::GeometryPool), pool);
    assert_eq!(extra.allocations, readback.allocations + 1);
    assert!(extra.bytes >= readback.bytes + 641 * 359 * 8);
    assert_eq!(
        capture.metrics.visibility.as_ref().unwrap().len(),
        641 * 359
    );
    engine.render_config.capture_visibility = false;
    inspect_streaming_under_pressure(
        &mut engine,
        &cam,
        cel.phase,
        base.frame_id,
        capture.metrics.gpu_stream.geom_total_pages_streamed,
    )?;
    engine.flush_gpu()?;
    let metrics = engine.render_thread.latest_metrics();
    assert_geometry_pool(metrics);
    assert!(metrics.rdg.gantt.is_empty());
    let latest = metrics.gpu_memory;
    assert_eq!(latest.frame_id, engine.frame_time().frame_id);
    assert_eq!(
        metrics.gpu_stream.feedback_frame_id,
        Some(latest.frame_id - 2)
    );
    assert_eq!(latest.heaps_frame_id, base.frame_id + 30);
    assert_eq!(latest.local_budget_bytes, 0);
    assert!(latest.staging_used_bytes <= latest.staging_capacity_bytes);
    let current = latest.allocations.usage(MemoryClass::Readback);
    assert_eq!(current.allocations, readback.allocations);
    assert_eq!(current.bytes, readback.bytes);
    assert!(current.peak_bytes >= extra.bytes);
    let inventory = engine.render_thread.allocation_report()?;
    assert_eq!(inventory.stats.allocation_failures, 0);
    assert_eq!(inventory.stats.release_failures, 0);
    assert_eq!(
        inventory.stats.usage(MemoryClass::GeometryPool),
        latest.allocations.usage(MemoryClass::GeometryPool)
    );
    assert_eq!(
        inventory.stats.usage(MemoryClass::Readback).bytes,
        readback.bytes
    );

    // Phase 2: VSM retries only the overloaded view and recovers cleanly on the same [641, 359] scene.
    shadows::check_vsm_retries_on(&mut engine, &scene, &cel, run.size)
}

fn inspect_streaming_under_pressure(
    engine: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    first_frame: u64,
    streamed_at_capture: u64,
) -> Result<()> {
    use engine_runtime::{MemoryPressure, UiCommand};
    let (mut ui, mut bridge) = engine_runtime::telemetry::create_ui_bridge();
    let mut previous = None;
    let mut shared = false;
    let coord = [-2, 5];
    let subscribe = |panel| UiCommand::new(engine_runtime::telemetry::commands::SetPanel(panel));
    ui.cmd_tx.send(subscribe(Some("chunks")))?;
    for i in 0..29 {
        match i {
            0 => ui.cmd_tx.send(UiCommand::inspect_persistent_layer())?,
            1 => ui.cmd_tx.send(UiCommand::inspect_chunk(Some(coord)))?,
            2 => ui.cmd_tx.send(UiCommand::inspect_chunk(None))?,
            26 => ui.cmd_tx.send(subscribe(Some("timeline")))?,
            28 => {
                // Keep diagnostic pressure high throughout streaming. This last
                // submission delivers the previous frame before dropping the budget.
                engine.render_config.gpu_memory_budget_bytes = 0;
                ui.cmd_tx.send(subscribe(None))?;
            }
            _ => {}
        }
        assert!(engine.drain_ui_commands(&mut bridge));
        let held_frame = ui.telemetry_rx.current().time.frame_id;
        let out = engine.step_frame(
            cam.clone(),
            FrameInput::WARMUP,
            false,
            Some(&mut bridge),
            phase,
        )?;
        assert_eq!(out.metrics.gpu_memory.frame_id + 1, out.time.frame_id);
        assert_eq!(out.metrics.gpu_memory.pressure, MemoryPressure::Critical);
        assert_geometry_pool(&out.metrics);
        if i == 28 {
            let stream = &out.metrics.gpu_stream;
            assert!(stream.geom_total_pages_streamed > streamed_at_capture);
            assert!(stream.geom_stream_pages_resident > 0);
            assert_eq!(out.metrics.gpu_memory.heaps_frame_id, first_frame + 30);
        } else {
            assert_eq!(out.metrics.gpu_memory.heaps_frame_id, first_frame);
        }
        assert_eq!(ui.telemetry_rx.current().time.frame_id, held_frame);
        let view = ui.telemetry_rx.latest();
        assert_eq!(view.time.frame_id, out.time.frame_id);
        assert_eq!(view.gpu_memory.frame_id, out.metrics.gpu_memory.frame_id);
        match (i, &view.inspected_chunk) {
            (0, Some(item)) => assert!(item.is_persistent),
            (1, Some(item)) => assert!(!item.is_persistent && item.coord == coord),
            (2.., None) => {}
            _ => panic!("inspector disagrees with the requested layer at step {i}"),
        }
        let timeline = view
            .sections
            .get::<engine_runtime::telemetry::FrameTimelineHistory>();
        assert_eq!(timeline.is_some(), (26..=27).contains(&i));
        // The async renderer delivers the preceding submission's allocation bars.
        assert_eq!(out.metrics.rdg.gantt.is_empty(), i < 27);
        if let Some(history) = timeline {
            assert_eq!(history.samples.len(), i + 1);
            assert_eq!(history.rdg.gantt.len(), out.metrics.rdg.gantt.len());
            assert_eq!(
                history.rdg.executed_passes,
                out.metrics.rdg.executed_passes as u32
            );
        }
        if i >= 26 {
            assert!(view.chunks.is_empty());
            assert!(view.selected_details.is_empty());
            continue;
        }
        assert!(!view.chunks.is_empty());
        assert!(
            view.chunks
                .is_sorted_by_key(|chunk| (chunk.coord[1], chunk.coord[0]))
        );
        if let Some(old) = previous.replace(view.chunks.clone()) {
            shared |= std::sync::Arc::ptr_eq(&old, &view.chunks);
        }
    }
    assert!(shared, "a stationary inspector should reuse its chunk grid");
    Ok(())
}
