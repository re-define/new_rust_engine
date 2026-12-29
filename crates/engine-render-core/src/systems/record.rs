//! Phase 2 (Per-Viewport) render graph recording, RDG compilation, transient lifetime
//! observation, parallel Secondary Compute recording, and secondary viewport entry.

use super::{RenderFrame, RenderSystemGraph, Step, WorldTickState, lifetimes, output, parallel};
use crate::{RdgCompileReport, RenderBlackboard};
use anyhow::{Context, Result, ensure};
use engine_rhi::{RayTracingBackend, RhiFramePacket};
use std::time::Instant;

impl RenderSystemGraph {
    /// Phase 2 (Per-Viewport): Bind the active viewport's targets, record all `RenderSystem`
    /// feature passes, observe transient lifetimes, compile RDG, and record parallel compute batches.
    pub fn record_viewport(
        &self,
        frame: RenderFrame<'_>,
        state: WorldTickState,
    ) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.graph.plan()?;
        let WorldTickState {
            effective_config,
            rays: _,
            demands,
            copies,
            image_copies,
            mut gpu,
            mut capture,
            current,
            lifetime_plan,
            viewport_start_idx,
        } = state;
        let frame = RenderFrame {
            config: &effective_config,
            ..frame
        };
        let config = frame.config;
        let snapshot = frame.snapshot;
        let slot = frame.slot();
        frame.gpu_scene.viewport.targets.visibility_capture(
            &frame.gpu_scene.shared.device,
            frame.readback_rgba && config.capture_visibility,
        )?;
        let cfg_hash =
            lifetimes::transient_config_hash(lifetime_plan.topology_hash, frame.gpu_scene, config);
        frame
            .gpu_scene
            .ensure_transient_targets(&lifetime_plan, current, cfg_hash)?;
        frame.gpu_scene.viewport.targets.gc_compute_buffers(
            snapshot.time.frame_id,
            current,
            &frame.gpu_scene.shared.deletions,
        );
        let trace = frame.workers.trace.frame(snapshot.time.frame_id);
        let mut targets = None;
        for &i in &plan.order[viewport_start_idx..] {
            let name = self.graph.specs()[i].name;
            let _system = trace.span("Render", name);
            let start = capture.as_ref().map(|_| Instant::now());
            gpu.set_group(name);
            let mut enabled = true;
            use Step::*;
            match &self.graph.tasks()[i] {
                BindTargets => {
                    frame.cmd_pools.reset_frame_slot(slot)?;
                    targets = Some(RenderBlackboard::register(
                        &frame.gpu_scene.viewport.targets,
                        snapshot.time.frame_id,
                        &mut gpu,
                    ));
                }
                Feature(system) => {
                    let env = frame.env(&demands);
                    enabled = system.is_enabled(&env);
                    if enabled {
                        let board = targets.as_mut().context("targets not bound")?;
                        board.begin_system_writes();
                        system
                            .record(&env, &mut gpu, board)
                            .with_context(|| format!("render system {name}"))?;
                        board.verify_system_writes(name, self.graph.specs()[i].writes)?;
                    }
                }
                FrameOutput => {
                    let board = targets.as_ref().context("frame has no targets")?;
                    ensure!(
                        gpu.writes_image(board.ldr_output),
                        "no enabled GPU system wrote the Ldr output of this frame"
                    );
                    output::record(&frame, board, &mut gpu);
                }
                _ => unreachable!("world tick step appeared after BindTargets"),
            }
            if let (Some(g), Some(t)) = (&mut capture, start) {
                g.nodes[i].skipped = !enabled;
                g.nodes[i].detail = format!("{:.4} ms", t.elapsed().as_secs_f64() * 1000.);
            }
        }
        if let Some(g) = capture {
            gpu.capture(g);
            if let Some(ref board) = targets {
                parallel::label_rdg_resources(&mut gpu, board, frame.gpu_scene, slot);
            }
        }
        if let Some(resources) = gpu.resources_mut() {
            let targets = &frame.gpu_scene.viewport.targets;
            for item in &targets.transient.items {
                for (&s, &u) in item
                    .mip_sampled_slots
                    .iter()
                    .zip(item.mip_storage_slots.iter())
                    .skip(1)
                {
                    resources.image_slot(item.image.handle, 0, s);
                    resources.image_slot(item.image.handle, 1, u);
                }
            }
            frame
                .gpu_scene
                .declare_resources(resources)
                .inspect_err(|err| resources.record_rejection(err))?;
        }
        {
            let t = &frame.gpu_scene.viewport.targets;
            let (img_hits, img_misses) = t.transient.cache_stats();
            let buf_pool = t.transient_buffers.lock().unwrap();
            let (buf_hits, buf_misses) = buf_pool.cache_stats();
            let gantt = if config.capture_graph || config.capture_timeline {
                t.transient
                    .gantt
                    .iter()
                    .chain(&buf_pool.gantt)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            gpu.set_transient_telemetry(
                t.transient.physical_bytes,
                t.transient.saved_bytes,
                buf_pool.physical_bytes,
                buf_pool.saved_bytes,
                img_hits + buf_hits,
                img_misses + buf_misses,
                gantt,
            );
        }
        let _compile = trace.span("Render", "CompileGPU");
        let compiled = gpu.compile_in_place(snapshot.time.frame_id, copies);
        *frame
            .gpu_scene
            .slots
            .rdg_scratch
            .get_mut()
            .expect("rdg_scratch mutex poisoned") = gpu;
        let (mut packet, mut report) = compiled?;
        packet.image_copies = image_copies;

        frame
            .gpu_scene
            .observe_transient_pools(lifetime_plan.extend_lifetimes, &report.observed_lifetimes);

        if config.rdg.enable_parallel_record
            && !frame.gpu_profiler_active
            && frame.workers.total_slots() > 1
        {
            let _par = trace.span("Render", "ParallelComputeRecord");
            parallel::parallel_record_compute_batches(
                &mut packet,
                &mut report,
                &frame.gpu_scene.shared.device,
                &frame.gpu_scene.shared.bindless,
                frame.workers,
                frame.cmd_pools,
                slot,
            )?;
        }

        if frame.has_swapchain {
            let t = &frame.gpu_scene.viewport.targets;
            packet.present_blit_src = Some((t.ldr_image().handle, t.display_extent()));
        }
        frame.gpu_scene.slots.frame_bufs[slot].feedback_vt_serial =
            frame.gpu_scene.world.vt.registration_serial;
        frame.gpu_scene.slots.frame_bufs[slot].feedback_frame_id = Some(snapshot.time.frame_id);
        frame.gpu_scene.record_memory(
            snapshot.time.frame_id,
            config.gpu_memory_budget_bytes,
            frame.transfer,
        );
        Ok((packet, report))
    }

    /// Record an additional viewport on the same frame after `tick_world_scene` has already run
    /// for the primary viewport: updates only per-viewport `ViewUniforms` and records
    /// `BindTargets..=FrameOutput` without re-running global streaming, `GPUScene`, or `RayScene`.
    pub fn record_secondary_viewport(
        &self,
        frame: RenderFrame<'_>,
        demands: crate::DemandSet,
        rays: crate::config::RayDemand,
    ) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.graph.plan()?;
        let viewport_start_idx = plan
            .order
            .iter()
            .position(|&i| matches!(self.graph.tasks()[i], Step::BindTargets))
            .unwrap_or(plan.order.len());
        let mut effective = *frame.config;
        effective.options.reconstruction =
            frame.gpu_scene.viewport.reconstruction.effective_request();
        let slot = frame.slot();
        let current = frame
            .gpu_scene
            .shared
            .device
            .graphics_timeline_value
            .load(std::sync::atomic::Ordering::Relaxed)
            + 1;
        let lifetime_plan = self.cached_lifetime_plan(&plan.order, effective.rdg.extend_lifetimes);
        let device = &frame.gpu_scene.shared.device;
        let mut gpu = std::mem::take(
            frame
                .gpu_scene
                .slots
                .rdg_scratch
                .get_mut()
                .expect("rdg_scratch mutex poisoned"),
        );
        gpu.reset();
        gpu.set_group_order(plan.order.iter().map(|&idx| self.graph.specs()[idx].name));
        gpu.validate_resources(
            device
                .validation
                .frame(
                    frame.snapshot.time.frame_id,
                    frame.gpu_scene.shared.bindless.set,
                )
                .map(|f| f as Box<dyn engine_rhi::ResourceAuditFrame>),
        );
        let mut rdg_debug = effective.rdg;
        rdg_debug.enable_async_compute &= device.queues.has_dedicated_compute;
        rdg_debug.enable_compute_ray_query &= device.supports_ray_queries();
        rdg_debug.enable_transfer_queue &= device.queues.has_dedicated_transfer;
        gpu.set_debug_config(rdg_debug);
        frame
            .gpu_scene
            .write_view(slot, frame.snapshot, &effective, rays, &demands)?;
        let state = WorldTickState {
            effective_config: effective,
            rays,
            demands,
            copies: Vec::new(),
            image_copies: Vec::new(),
            gpu,
            capture: None,
            current,
            lifetime_plan,
            viewport_start_idx,
        };
        self.record_viewport(frame, state)
    }
}
