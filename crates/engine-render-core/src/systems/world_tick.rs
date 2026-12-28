//! Phase 1 (Frame-Global) render graph execution: feedback readback, asset/surface polling,
//! `GPUScene` instance/skin/light uploads, `.ndag`/SVT/RVT streaming, and `RayScene` updates.

use super::{RenderFrame, RenderSystemGraph, Step, WorldTickState, stats};
use anyhow::Result;
use engine_rhi::RayTracingBackend;
use std::time::Instant;

impl RenderSystemGraph {
    /// Phase 1 (Frame-Global): Execute world-level feedback readback, asset/surface polling,
    /// `GPUScene` instance/skin/light sync, `.ndag`/SVT/RVT streaming, and `RayScene` updates
    /// once per frame before any viewport records its RDG passes.
    pub fn tick_world_scene(&self, frame: &mut RenderFrame<'_>) -> Result<WorldTickState> {
        let plan = self.graph.plan()?;
        let snapshot = frame.snapshot;
        let mut effective = *frame.config;
        effective.options.reconstruction =
            frame.gpu_scene.viewport.reconstruction.effective_request();
        let config = &effective;
        let assets = frame.assets;
        let slot = frame.slot();
        let mut capture = config.capture_graph.then(|| self.describe()).transpose()?;
        let mut rays = crate::config::RayDemand::default();
        let mut demands = crate::DemandSet::default();
        let completed = frame
            .gpu_scene
            .shared
            .device
            .completed_graphics_timeline()?;
        let current = frame
            .gpu_scene
            .shared
            .device
            .graphics_timeline_value
            .load(std::sync::atomic::Ordering::Relaxed)
            + 1;
        let lifetime_plan = self.cached_lifetime_plan(&plan.order, config.rdg.extend_lifetimes);
        let device = &frame.gpu_scene.shared.device;
        frame.transfer.reclaim(completed);
        let mut copies = Vec::new();
        let mut image_copies = Vec::new();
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
                .frame(snapshot.time.frame_id, frame.gpu_scene.shared.bindless.set)
                .map(|f| f as Box<dyn engine_rhi::ResourceAuditFrame>),
        );
        let mut rdg_debug = config.rdg;
        rdg_debug.enable_async_compute &= device.queues.has_dedicated_compute;
        rdg_debug.enable_compute_ray_query &= device.supports_ray_queries();
        rdg_debug.enable_transfer_queue &= device.queues.has_dedicated_transfer;
        gpu.set_debug_config(rdg_debug);
        let trace = frame.workers.trace.frame(snapshot.time.frame_id);
        let mut viewport_start_idx = plan.order.len();
        for (pos, &i) in plan.order.iter().enumerate() {
            if matches!(self.graph.tasks()[i], Step::BindTargets) {
                viewport_start_idx = pos;
                break;
            }
            let name = self.graph.specs()[i].name;
            let _system = trace.span("Render", name);
            let start = capture.as_ref().map(|_| Instant::now());
            gpu.set_group(name);
            let mut enabled = true;
            let scene = &mut *frame.gpu_scene;
            let staging = &mut frame.transfer.staging;
            use Step::*;
            match &self.graph.tasks()[i] {
                FeedbackReceive => {
                    scene.receive_feedback(slot)?;
                    frame.transfer.stats.feedback_frame_id =
                        scene.slots.frame_bufs[slot].feedback_frame_id;
                }
                AssetChanges => scene.poll_asset_changes(assets),
                GeometryPool => {
                    scene.refresh_geometry_pool(config.page_budgets.geometry_idle_frames)
                }
                SurfacePool => scene.refresh_material_pool(assets)?,
                SkinUpload => scene.stage_skins(slot, snapshot, staging, current, &mut copies)?,
                LightUpload => scene.write_lights(slot, snapshot)?,
                InstanceSync => {
                    scene.sync_instances(slot, snapshot, assets)?;
                    scene.ensure_brick_output_buffers(current)?;
                    let mut requested = crate::RenderRequests {
                        config,
                        scene,
                        rays: Default::default(),
                        demands: Default::default(),
                    };
                    for step in self.graph.tasks() {
                        if let Step::Feature(f) = step {
                            f.request_resources(&mut requested);
                        }
                    }
                    rays = config.ray_demand(
                        RayTracingBackend::supports_ray_queries(&*scene.shared.device),
                        requested.rays,
                    )?;
                    demands = requested.demands;
                }
                GeometryPrefetch => scene.world.geom_streaming.request_view_pages(
                    &scene.slots.last_geom_feedback_requests,
                    &scene.slots.last_geom_page_used_bits,
                    current,
                    config.page_budgets,
                    snapshot.time.frame_id,
                )?,
                ViewUniforms => scene.write_view(slot, snapshot, config, rays, &demands)?,
                SceneTransfer => scene.stage_scene_tables(staging, current, &mut copies)?,
                TextureStreaming => {
                    let (buffers, images) = scene.world.vt.tick_svt_feedback_and_uploads(
                        crate::virtual_texture::TileFeedback {
                            keys: &scene.slots.last_svt_requests,
                            serial: scene.slots.frame_bufs[slot].feedback_vt_serial,
                            frame: snapshot.time.frame_id,
                        },
                        staging,
                        current,
                        completed,
                        config.page_budgets,
                    )?;
                    copies.extend(buffers);
                    image_copies = images;
                    let fb = &mut scene.slots.frame_bufs[slot];
                    let empty_rvt = crate::RvtFramePacket::default();
                    let rvt_packet = snapshot
                        .extensions
                        .get::<crate::RvtFramePacket>()
                        .unwrap_or(&empty_rvt);
                    scene.world.rvt.tick_and_upload(
                        &scene.shared.device,
                        &scene.shared.bindless,
                        &scene.shared.deletions,
                        rvt_packet,
                        &scene.slots.last_svt_requests,
                        scene.world.surfaces.edits,
                        scene.world.vt.stats.tiles_uploaded_this_frame,
                        snapshot.time.frame_id,
                        staging,
                        current,
                        completed,
                        &mut fb.rvt_stamps_buf,
                        &mut fb.rvt_table_buf,
                        &mut copies,
                    )?;
                }
                GeometryStreaming => {
                    copies.extend(scene.world.geom_streaming.install_ready_pages(
                        staging,
                        current,
                        completed,
                        config.page_budgets,
                    )?);
                    scene.publish_geometry_revisions(slot)?;
                }
                StreamingStats => stats::collect(scene, &mut frame.transfer.stats),
                RayScene => {
                    enabled = prepare_ray_scene(
                        scene,
                        frame.workers,
                        &mut gpu,
                        snapshot,
                        assets,
                        config,
                        slot,
                        rays,
                        current,
                    )?;
                    let _ = scene.release_cold_mesh_cpu_geometry(assets, enabled);
                    frame.transfer.stats.ray_wind = scene.world.rays.wind_stats;
                    frame.transfer.stats.ray_dyn_instances = scene.world.rays.dyn_stats;
                    frame.transfer.stats.fixed_opaque_surfaces =
                        scene.world.rays.surface() != 0 && scene.world.rays.fixed_opaque_surfaces();
                }
                BindTargets | Feature(_) | FrameOutput => unreachable!(),
            }
            if let (Some(g), Some(t)) = (&mut capture, start) {
                g.nodes[i].skipped = !enabled;
                g.nodes[i].detail = format!("{:.4} ms", t.elapsed().as_secs_f64() * 1000.);
            }
        }
        Ok(WorldTickState {
            effective_config: effective,
            rays,
            demands,
            copies,
            image_copies,
            gpu,
            capture,
            current,
            lifetime_plan,
            viewport_start_idx,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_ray_scene(
    scene: &mut crate::GpuSceneCache,
    workers: &engine_jobs::WorkerPool,
    gpu: &mut crate::GpuSystemGraph,
    snapshot: &crate::RenderSnapshot,
    assets: &engine_assets::AssetRegistry,
    config: &crate::RenderConfig,
    slot: usize,
    rays: crate::config::RayDemand,
    current: u64,
) -> Result<bool> {
    scene.world.rays.reset(rays);
    if !rays.any() {
        return Ok(false);
    }
    struct RayCorePipelines {
        update: crate::ray_scene::RayUpdatePipelines,
        clas: crate::geometry_streaming::ClasPipelines,
        blas: crate::ray_scene::BlasPipelines,
        deform: crate::ray_scene::DeformPipelines,
    }
    let pipes = scene.shared.features.get_or_init::<RayCorePipelines>(|| {
        let h = scene.shared.pipeline_registry.compile_compute_batch(
            workers,
            &[
                ("ray_scene_patch", crate::shaders::RAY_SCENE_PATCH_COMP),
                ("ray_scene_clear", crate::shaders::RAY_SCENE_CLEAR_COMP),
                ("ray_scene_compact", crate::shaders::RAY_SCENE_COMPACT_COMP),
                (
                    "ray_scene_ptlas_emit",
                    crate::shaders::RAY_SCENE_PTLAS_EMIT_COMP,
                ),
                ("clas_clear_pages", crate::shaders::CLAS_CLEAR_PAGES_COMP),
                ("clas_prepare", crate::shaders::CLAS_PREPARE_COMP),
                (
                    "clas_prepare_templates",
                    crate::shaders::CLAS_PREPARE_TEMPLATES_COMP,
                ),
                ("clas_plan_move", crate::shaders::CLAS_PLAN_MOVE_COMP),
                ("blas_select", crate::shaders::BLAS_SELECT_COMP),
                ("blas_plan_move", crate::shaders::BLAS_PLAN_MOVE_COMP),
                ("deform_select", crate::shaders::DEFORM_SELECT_COMP),
                ("deform_skin", crate::shaders::DEFORM_SKIN_COMP),
                ("deform_publish", crate::shaders::DEFORM_PUBLISH_COMP),
            ],
        )?;
        Ok(RayCorePipelines {
            update: crate::ray_scene::RayUpdatePipelines {
                patch: h[0],
                clear: h[1],
                compact: h[2],
                ptlas_emit: h[3],
            },
            clas: crate::geometry_streaming::ClasPipelines {
                clear_pages: h[4],
                prepare: h[5],
                prepare_templates: h[6],
                plan_move: h[7],
            },
            blas: crate::ray_scene::BlasPipelines {
                select: h[8],
                plan_move: h[9],
            },
            deform: crate::ray_scene::DeformPipelines {
                select: h[10],
                skin: h[11],
                publish: h[12],
            },
        })
    })?;
    let scene_origin = scene.scene_origin();
    let cam_bda = scene.slots.frame_bufs[slot].camera_buf.device_address;
    let root_table_bda =
        cam_bda + std::mem::offset_of!(crate::snapshot::CameraPacket, root_addresses) as u64;
    let stream_table_bda =
        cam_bda + std::mem::offset_of!(crate::snapshot::CameraPacket, stream_addresses) as u64;
    let surfaces = &scene.world.surfaces;
    let asset_dag_id = &scene.world.asset_dag_id;
    let geom_streaming = &mut scene.world.geom_streaming;
    let skins_buf = (
        scene.slots.frame_bufs[slot].skins_gpu_buf.handle,
        scene.slots.frame_bufs[slot].skins_gpu_buf.device_address,
    );
    scene.world.rays.prepare(
        &scene.shared.device,
        gpu,
        snapshot,
        assets,
        crate::ray_scene::RayInput {
            scene_origin,
            surface_edits: surfaces.pool_edits,
            wind: config.options.ray_wind,
            ray_backend: config.options.ray_backend,
            skins_buf,
            update_pipes: pipes.update,
            clas_pipes: pipes.clas,
            blas_pipes: pipes.blas,
            deform_pipes: pipes.deform,
            geom_streaming,
            asset_dag_id,
            root_table_bda,
            stream_table_bda,
            cur_tl: current,
            deletions: &scene.shared.deletions,
            materials: &|key| surfaces.slot(key),
        },
    )?;
    Ok(true)
}
