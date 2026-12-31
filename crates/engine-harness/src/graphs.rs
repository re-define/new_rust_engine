//! Self-contained HTML generator and live frame capturer for the engine's
//! World + Render + GPU + RHI system graph viewer.

use anyhow::{Context, Result, ensure};
use engine_runtime::camera::{jitter, make_camera, prime_view};
use engine_runtime::{
    EngineRuntime, FrameInput, FrameOutcome, GpuBatch, GpuFrame, GpuProfileMode, GpuProfiler,
    scene::{SceneClock, ScenePackage},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Enumerate the same files written by [capture_system_graphs] without touching the filesystem.
pub fn output_paths(dir: &Path) -> [PathBuf; 3] {
    ["world.json", "render.json", "systems.html"].map(|name| dir.join(name))
}

/// Embed serialized frame graph JSON safely inside the standalone interactive HTML template.
pub fn render_html(data: &Value) -> String {
    // Names may be supplied by an untrusted scene package.
    include_str!("graphs.html").replace("/*FRAME_DATA*/", &data.to_string().replace('<', r"\u003c"))
}

/// Freeze one selected CPU + GPU frame, including actual RHI queue records, and write
/// `world.json`, `render.json`, and self-contained `systems.html` into `dir`.
pub fn capture_system_graphs(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    dir: &Path,
    selected: u32,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    let profiler = engine.render_thread.gpu_profiler.clone();
    let out = step_to_selected_frame(engine, clock, scene, size, selected, &profiler)?;
    let report = &out.metrics.rdg;
    let render = report
        .graph
        .as_ref()
        .context("missing render system capture")?;
    ensure!(
        render.frame_index == engine.frame_time().frame_id
            && render.frame_index == out.metrics.frame_id
            && render.frame_index == out.metrics.gpu_memory.frame_id,
        "world, render and memory captures differ"
    );
    let frame = profiler
        .drain()
        .into_iter()
        .find(|f| f.frame_index == engine.frame_time().frame_id)
        .context("missing GPU profile for system graph capture")?;
    profiler.set_interval(0);
    // Batch ids refer to GPU plan indices. The transfer submission is separate.
    for (i, b) in render.batches.iter().enumerate() {
        let actual = frame
            .batches
            .iter()
            .find(|a| a.index == Some(i))
            .context("GPU batch missing from RHI")?;
        ensure!(
            b.queue == format!("{:?}", actual.queue),
            "queue mismatch in batch {i}"
        );
        ensure!(
            b.waits.iter().map(|w| w.0).eq(actual.waits.iter().copied()),
            "wait mismatch in batch {i}"
        );
    }
    let world = engine.world_system_graph()?;
    let metadata = build_metadata(scene, engine, &out, &frame, size);
    let rhi = serialize_rhi_batches(&frame.batches);
    let world_json = json!({"metadata":metadata,"nodes":world.nodes,"edges":world.edges});
    let mut render_json = serde_json::to_value(render)?;
    render_json["metadata"] = metadata;
    render_json["rhi"] = Value::Array(rhi);
    render_json["memory"] =
        crate::memory_report::graph(&out.metrics, &engine.render_thread.allocation_report()?);
    let [world_path, render_path, page_path] = output_paths(dir);
    fs::write(world_path, serde_json::to_vec_pretty(&world_json)?)?;
    fs::write(render_path, serde_json::to_vec_pretty(&render_json)?)?;
    let page = render_html(&json!({"world":world_json,"render":render_json}));
    fs::write(&page_path, page)?;
    println!(
        "Frame {} | {} world systems | {} render systems | {} live GPU systems | {} batches | {}",
        engine.frame_time().frame_id,
        world.nodes.len(),
        render.systems.nodes.len(),
        report.executed_passes,
        render.batches.len(),
        page_path.display()
    );
    Ok(())
}

fn step_to_selected_frame(
    engine: &mut EngineRuntime,
    clock: &mut SceneClock,
    scene: &ScenePackage<SceneClock>,
    size: [u32; 2],
    selected: u32,
    profiler: &GpuProfiler,
) -> Result<FrameOutcome> {
    let camera = scene.sample_camera(0.);
    prime_view(&mut engine.world, scene.camera(), camera, size)?;
    let input = FrameInput::BENCHMARK;
    let mut selected_frame = None;
    for i in 1..=selected {
        if i == selected {
            engine.flush_gpu()?;
            engine.render_config.capture_graph = true;
            profiler.configure(1, GpuProfileMode::Overlap);
        }
        let sky = clock.publish_daylight(
            &mut engine.sim.world,
            engine.studio.hour_override,
            engine.studio.day_cycle_enabled,
            input,
        );
        let cam = make_camera(
            scene.camera(),
            camera,
            size,
            size,
            &sky,
            jitter(i - 1, size[0], size[1]),
        );
        let out = engine.step_frame(cam, input, false, None, sky.phase)?;
        if i == selected {
            selected_frame = Some(out);
        }
    }
    engine.flush_gpu()?;
    selected_frame.context("no frame selected")
}

fn build_metadata(
    scene: &ScenePackage<SceneClock>,
    engine: &EngineRuntime,
    out: &FrameOutcome,
    frame: &GpuFrame,
    size: [u32; 2],
) -> Value {
    let report = &out.metrics.rdg;
    let pages = engine.world.component_page_stats();
    json!({
        "scene":scene.label(),"frame_index":frame.frame_index,
        "device": engine.render_thread.device_name,"viewport":size,"npcs":engine.agent_ids().len(),
        "reconstruction": {
            "provider":engine.reconstruction.name().unwrap_or("Native"),
            "quality":format!("{:?}", engine.reconstruction.request.quality),
            "input":engine.reconstruction.input,"output":engine.reconstruction.output,
            "jitter_phases":engine.reconstruction.jitter_phases(),
            "failed":engine.reconstruction.failed(),"evaluations":engine.reconstruction.evaluations()
        },
        "entities":engine.world.last_streaming_stats.total_entities,
        "time":{"game_end_s":out.time.game_end_s, "steps":out.time.steps.count,
            "last_step":out.time.steps.last_step,"alpha":out.time.steps.alpha,
            "dropped_s":out.time.input.dropped_s(),
            "simulation_frame":out.simulation_stamp.map(|s|s.submission_frame),
            "simulation_step":out.simulation_stamp.map(|s|s.steps.last_step),
            "query_frame":out.query_stamp.map(|s|s.frame_id),
            "query_step":out.query_stamp.map(|s|s.steps.last_step)},
        "component_pages":{"runtime":pages.runtime_pages,"cells":pages.cell_pages,
            "cached":pages.cached_pages,"active_rows":pages.active,"rows":pages.rows},
        "gt_ms":out.gt_ms,"rt_ms":out.metrics.rt_ms,
        "gpu_profile":format!("{:?}",frame.mode),"barriers":report.generated_barriers,
        "merged":report.merged_render_passes,"async_systems":report.async_compute_passes
    })
}

fn serialize_rhi_batches(batches: &[GpuBatch]) -> Vec<Value> {
    batches
        .iter()
        .map(|batch| {
            let passes: Vec<_> = batch
                .passes
                .iter()
                .map(|p| {
                    json!({
                        "name":p.name,"kind":p.kind.to_string(),"start_ms":p.start_ms,"gpu_ms":p.gpu_ms
                    })
                })
                .collect();
            json!({
                "index":batch.index,"queue":format!("{:?}",batch.queue),"family":batch.family,
                "waits":batch.waits,"valid_bits":batch.valid_bits,"duration_ms":batch.duration_ms(),"passes":passes
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_scene_label_cannot_end_the_json_element() {
        let page = super::render_html(&serde_json::json!({"scene":"</script><i>label"}));
        assert!(!page.contains("</script><i>label"));
        assert!(page.contains(r"\u003c/script>"));
    }
}
