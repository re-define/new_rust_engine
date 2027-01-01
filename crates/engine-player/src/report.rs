//! Optional machine-readable evidence. GT, RT, RHI, timestamp and feedback
//! producers keep their own frame ids. They can refer to different frames.
use crate::{cli::Args, project::Profile};
use anyhow::{Context, Result, ensure};
use engine_runtime::{EngineRuntime, FrameOutcome, GpuProfiler, RenderThreadMetrics};
use engine_sim::game::{GameFlow, GameProject};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
};

pub struct Report {
    dir: PathBuf,
    frames: BufWriter<File>,
    gpu: BufWriter<File>,
}

impl Report {
    pub fn open(
        args: &Args,
        profile: Profile,
        engine: &EngineRuntime,
        extent: [u32; 2],
        writable_cache: bool,
    ) -> Result<Option<Self>> {
        let Some(dir) = args.report.clone() else {
            return Ok(None);
        };
        fs::create_dir_all(&dir).with_context(|| format!("create report {}", dir.display()))?;
        let config = engine.world.config();
        let header = json!({
            "version":1,"device":engine.render_thread.device_name, "extent":extent,
            "profile":profile, "ray_backend":format!("{:?}",args.backend),
            "fixed_hz":args.fixed_hz,"replay":args.replay.is_some(), "validation":args.validate,
            "packaged":args.project.is_none(), "writable_cache":writable_cache,
            "gpu_stride":args.gpu_stride, "captures":args.captures, "streaming":config
        });
        serde_json::to_writer_pretty(File::create_new(dir.join("run.json"))?, &header)?;
        let frames = BufWriter::new(File::create_new(dir.join("frames.jsonl"))?);
        let gpu = BufWriter::new(File::create_new(dir.join("gpu.jsonl"))?);
        Ok(Some(Self { dir, frames, gpu }))
    }

    pub fn gpu(&mut self, profiler: &GpuProfiler) -> Result<()> {
        for frame in profiler.drain() {
            let batches = frame
                .batches
                .iter()
                .map(|batch| {
                    let passes: Vec<_> = batch
                        .passes
                        .iter()
                        .map(|pass| (&pass.name, pass.gpu_ms))
                        .collect();
                    json!({"queue":format!("{:?}",batch.queue),"family":batch.family,
                    "ms":batch.duration_ms(),"passes":passes})
                })
                .collect::<Vec<_>>();
            let row = json!({"frame":frame.frame_index, "batches":batches});
            writeln!(self.gpu, "{row}")?;
        }
        self.gpu.flush()?;
        Ok(())
    }

    pub fn record<P: GameProject>(
        &mut self,
        engine: &EngineRuntime,
        frame: &FrameOutcome,
        sample: Sample,
    ) -> Result<()> {
        let stream = &engine.world.last_streaming_stats;
        let (eye, target) = frame.rendered_view;
        let elapsed = &frame.timings;
        let rt = &frame.metrics;
        let flow = engine.world.resource::<GameFlow>().unwrap();
        let stream_report = json!({
            "activated":stream.activated_chunks, "loaded":stream.loaded_chunks, "unloaded":stream.unloaded_blueprints,
            "in":stream.chunks_loaded_this_frame, "out":stream.chunks_unloaded_this_frame,
            "migrations":stream.migrations_this_frame, "commits":stream.committed_entities,
            "pending":stream.pending_reads,"pending_bytes":stream.pending_read_bytes, "ready_bytes":stream.ready_bytes,
            "deferred":stream.deferred_transitions, "entities":stream.total_entities,
            "hlod":stream.hlod_visible_pages,"warm":stream.hlod_prewarm_pages, "held":stream.hlod_warmup_held,
            "staged":stream.staged_entities, "published":stream.published_entities,
            "toggled":stream.toggled_entities,"retired":stream.retired_entities,
            "stage_ms":stream.stage_ms,"publish_ms":stream.publish_ms,"toggle_ms":stream.toggle_ms,"retire_ms":stream.retire_ms,
            "blocking":stream.blocking_flushes
        });
        let value = json!({
            "exit":flow.exit,"paused":flow.paused,"epoch":frame.time.history_epoch, "step":frame.time.steps.last_step,
            "input_active":sample.input_enabled, "controller":sample.controller,
            "tick":sample.tick,"frame":frame.time.frame_id, "cut":frame.time.resets_history(),
            "wall_ms":sample.wall_ms, "events":sample.events,
            "eye":eye, "target":target, "game":P::inspect(&engine.world),
            "gt_ms":frame.gt_ms, "stream_ms":elapsed.streaming, "move_ms":elapsed.movement,
            "anim_ms":elapsed.animation, "migration_ms":elapsed.migration, "extract_ms":elapsed.extraction,
            "stream":stream_report,
            "render":rt.fresh_delivery.then(||rendered(rt))
        });
        // A complete line is also a synchronization point for external input tests.
        serde_json::to_writer(&mut self.frames, &value).context("encode frame report")?;
        self.frames.write_all(b"\n").context("end frame report")?;
        self.frames.flush().context("publish frame report")?;
        if let Some(image) = &frame.rgba8 {
            image::save_buffer(
                self.dir.join(format!("{:06}.png", sample.tick)),
                image,
                rt.width,
                rt.height,
                image::ColorType::Rgba8,
            )?;
        }
        self.gpu(&engine.render_thread.gpu_profiler)
    }
}

pub struct Sample {
    pub tick: u64,
    pub wall_ms: f64,
    pub events: usize,
    pub input_enabled: bool,
    pub controller: Option<u32>,
}

fn rendered(rt: &RenderThreadMetrics) -> Value {
    let g = &rt.gpu_stream;
    let blocks = &g.static_blocks;
    let memory = &rt.gpu_memory;
    let pages = json!({
        "dag":g.dag_instances_active,"selected":g.dag_groups_selected,"triangles":g.effective_cluster_tris_main,
        "dag_hits":g.dag_cache_hits,"dag_misses":g.dag_cache_misses,
        "roots":g.geom_root_pages_resident, "resident":g.geom_stream_pages_resident,
        "capacity":g.geom_stream_pages_capacity,"requests":g.geom_feedback_requests,
        "streamed":g.geom_total_pages_streamed,"bytes":g.geom_resident_vram_bytes,
        "root_capacity":g.geom_root_pages_capacity,
        "vt":g.virtual_textures_registered,"tiles":g.svt_tiles_resident,"tile_capacity":g.svt_tiles_capacity,
        "tile_requests":g.svt_feedback_requests, "tile_uploads":g.svt_tiles_uploaded_this_frame,
        "fallback":blocks.fallback_pages,"transition_rows":blocks.transition_rows,"detail_rows":blocks.detail_rows,"skipped":blocks.skipped_transitions,
        "switches":blocks.switches,"aggregated":blocks.aggregated_pages,"pages":blocks.pages,
        "probes_failed":[g.geom_feedback_probe_failures,g.svt_feedback_probe_failures]
    });
    let light = json!({
        "lights":g.lights,"vsm_requests":g.vsm_pages_requested,"vsm_dirty":g.vsm_dirty_updates,
        "vsm_hits":g.vsm_cache_hits, "vsm_pool":g.vsm_pool_used,
        "direct":g.direct_history,"traversal":g.mega_traversal,"gi":g.gi_traversal,"radiance":g.radiance,
        "directional":g.directional,"world_cache":g.world_cache,
        "reflections":g.reflection_resampling,"rays":g.ray_dyn_instances
    });
    json!({
        "id":rt.frame_id,"feedback":g.feedback_frame_id,"rt_ms":rt.rt_ms,"wait_ms":rt.gpu_wait_ms,
        "rhi":rt.rhi.frame_index, "submit_ms":rt.rhi.last_submit_ms, "present":rt.rhi.present_source,
        "snapshot_buffer_bytes":rt.snapshot_buffer_bytes,
        "instances":g.gpu_scene_instances,"memory_peak":memory.allocations.peak_device_local_bytes,
        "local_bytes":memory.allocations.live.device_local_bytes,"budget":memory.local_budget_bytes,"staging":memory.staging_used_bytes,
        "overflow":g.traversal.overflow,"shadow_retry":g.shadow_retried, "shadow_drops":g.shadow_jobs_dropped,
        "geometry":pages,"lighting":light
    })
}

pub fn check_capacity(rt: &RenderThreadMetrics) -> Result<()> {
    let g = &rt.gpu_stream;
    ensure!(
        g.traversal.overflow == 0
            && !g.shadow_retried
            && g.shadow_jobs_dropped == [0; 4]
            && g.ray_dyn_instances[2] == 0,
        "frame {} exceeded GPU capacity: DAG {}, shadows {:?} retry {}, ray drop {}",
        rt.frame_id,
        g.traversal.overflow,
        g.shadow_jobs_dropped,
        g.shadow_retried,
        g.ray_dyn_instances[2]
    );
    Ok(())
}
