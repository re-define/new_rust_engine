//! Render-thread ECS. Keep the compiled logical systems across frames. GPU
//! systems use the concrete image versions, buffers and outputs of this frame.
mod lifetimes;
mod output;
mod parallel;
mod stats;

use crate::{
    GpuSceneCache, GpuTransferStaging, RdgCompileReport, RenderBlackboard, RenderConfig,
    RenderContext, RenderSnapshot, RenderSystem,
};
use anyhow::{Context, Result, ensure};
use engine_assets::AssetRegistry;
use engine_core::system_graph::{GraphEdge, GraphSnapshot, SystemGraph, SystemSpec};
use engine_jobs::WorkerPool;
use engine_rhi::{RayTracingBackend, RhiFramePacket};
use engine_rhi_vulkan::{MAX_FRAMES_IN_FLIGHT, WorkerCommandPools};
use std::time::Instant;

pub struct RenderFrame<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub workers: &'a WorkerPool,
    pub cmd_pools: &'a WorkerCommandPools,
    pub gpu_scene: &'a mut GpuSceneCache,
    pub assets: &'a AssetRegistry,
    pub transfer: &'a mut GpuTransferStaging,
    /// Monotonic in-flight submission slot (`0..MAX_FRAMES_IN_FLIGHT`), owned by the caller
    /// and synchronized against `slot_in_flight_tl[frame_slot]` so multiple viewports on the
    /// same `frame_id` never clash on `WorkerCommandPools` or host-mapped `frame_bufs`.
    pub frame_slot: usize,
    pub readback_rgba: bool,
    pub has_swapchain: bool,
    pub gpu_profiler_active: bool,
}
impl RenderFrame<'_> {
    fn slot(&self) -> usize {
        debug_assert!(
            self.frame_slot < MAX_FRAMES_IN_FLIGHT,
            "RenderFrame::frame_slot {} >= MAX_FRAMES_IN_FLIGHT ({MAX_FRAMES_IN_FLIGHT})",
            self.frame_slot
        );
        self.frame_slot % MAX_FRAMES_IN_FLIGHT
    }
    fn env<'b>(&'b self, demands: &'b crate::DemandSet) -> RenderContext<'b> {
        RenderContext {
            snapshot: self.snapshot,
            config: self.config,
            gpu_scene: self.gpu_scene,
            workers: self.workers,
            cmd_pools: self.cmd_pools,
            frame_slot: self.slot(),
            demands,
        }
    }
}

enum Step {
    FeedbackReceive,
    AssetChanges,
    GeometryPool,
    SurfacePool,
    SkinUpload,
    LightUpload,
    InstanceSync,
    GeometryPrefetch,
    ViewUniforms,
    SceneTransfer,
    TextureStreaming,
    GeometryStreaming,
    StreamingStats,
    RayScene,
    BindTargets,
    Feature(Box<dyn RenderSystem>),
    FrameOutput,
}

pub struct RenderSystemGraph {
    graph: SystemGraph<Step>,
    /// Declarative plugin/feature transient images packed automatically alongside built-ins.
    custom_transients: Vec<crate::TransientImageDesc>,
    /// Cached `(extend_lifetimes, plan)` invalidated on graph topology mutation.
    cached_lifetimes: std::sync::Mutex<Option<(bool, std::sync::Arc<crate::TransientLifetimePlan>)>>,
}

/// Frame-level world tick outputs produced once per frame by [`RenderSystemGraph::tick_world_scene`]
/// and consumed by [`RenderSystemGraph::record_viewport`], decoupling global streaming / GPUScene /
/// RayScene updates from per-viewport RDG pass recording.
pub struct WorldTickState {
    effective_config: RenderConfig,
    pub rays: crate::config::RayDemand,
    pub demands: crate::DemandSet,
    copies: Vec<engine_rhi::StagingCopyCmd>,
    image_copies: Vec<engine_rhi::StagingImageCopyCmd>,
    gpu: crate::GpuSystemGraph,
    capture: Option<GraphSnapshot>,
    current: u64,
    lifetime_plan: std::sync::Arc<crate::TransientLifetimePlan>,
    viewport_start_idx: usize,
}

impl Default for RenderSystemGraph {
    fn default() -> Self {
        use crate::prod;
        use Step::*;
        use SystemSpec as S;
        use engine_core::system_graph::GraphProduct;
        let mut graph = SystemGraph::default();
        graph.add(
            S::new("FeedbackReceive")
                .reads(&[prod::RetiredSlot::NAME])
                .writes(&[prod::PageRequests::NAME, prod::Counters::NAME]),
            FeedbackReceive,
        );
        graph.add(
            S::new("AssetChanges")
                .reads(&[prod::Assets::NAME])
                .writes(&[prod::AssetDelta::NAME]),
            AssetChanges,
        );
        graph.add(
            S::new("GeometryPool")
                .after(&["AssetChanges", "FeedbackReceive"])
                .reads(&[prod::AssetDelta::NAME])
                .writes(&[
                    prod::MeshTable::NAME,
                    prod::GeometryPages::NAME,
                    prod::AssemblyRefs::NAME,
                    prod::RayMeshes::NAME,
                ]),
            GeometryPool,
        );
        graph.add(
            S::new("SurfacePool")
                .after(&["GeometryPool"])
                .reads(&[
                    prod::Assets::NAME,
                    prod::AssetDelta::NAME,
                    prod::AssemblyRefs::NAME,
                ])
                .writes(&[prod::Materials::NAME, prod::Textures::NAME]),
            SurfacePool,
        );
        graph.add(
            S::new("SkinUpload")
                .reads(&[prod::SkinPalette::NAME])
                .writes(&[prod::SkinBuffer::NAME, prod::Staging::NAME]),
            SkinUpload,
        );
        graph.add(
            S::new("LightUpload")
                .reads(&[prod::Lights::NAME])
                .writes(&[prod::LightBuffer::NAME]),
            LightUpload,
        );
        graph.add(
            S::new("InstanceSync")
                .after(&["SurfacePool"])
                .reads(&[
                    prod::Camera::NAME,
                    prod::Geometry::NAME,
                    prod::Transforms::NAME,
                    prod::Surfaces::NAME,
                    prod::Motion::NAME,
                    prod::SkinPalette::NAME,
                    prod::Assets::NAME,
                ])
                .writes(&[
                    prod::MeshTable::NAME,
                    prod::Materials::NAME,
                    prod::Textures::NAME,
                    prod::Instances::NAME,
                    prod::DrawBatches::NAME,
                    prod::GeometryHints::NAME,
                ]),
            InstanceSync,
        );
        graph.add(
            S::new("GeometryPrefetch")
                .after(&["InstanceSync", "FeedbackReceive"])
                .reads(&[
                    prod::PageRequests::NAME,
                    prod::MeshTable::NAME,
                    prod::GeometryHints::NAME,
                ])
                .writes(&[prod::GeometryReads::NAME]),
            GeometryPrefetch,
        );
        graph.add(
            S::new("ViewUniforms")
                .after(&["GeometryPrefetch", "LightUpload"])
                .reads(&[
                    prod::Camera::NAME,
                    prod::Instances::NAME,
                    prod::LightBuffer::NAME,
                    prod::Counters::NAME,
                    prod::Textures::NAME,
                ])
                .writes(&[prod::View::NAME, prod::ShadowView::NAME]),
            ViewUniforms,
        );
        graph.add(
            S::new("SceneTransfer")
                .after(&["GeometryPrefetch", "SkinUpload"])
                .reads(&[prod::MeshTable::NAME, prod::Materials::NAME])
                .writes(&[prod::SceneTables::NAME, prod::Staging::NAME]),
            SceneTransfer,
        );
        graph.add(
            S::new("TextureStreaming")
                .after(&["SceneTransfer", "FeedbackReceive"])
                .reads(&[prod::PageRequests::NAME, prod::Textures::NAME])
                .writes(&[prod::TexturePages::NAME, prod::Staging::NAME]),
            TextureStreaming,
        );
        graph.add(
            S::new("GeometryStreaming")
                .after(&["SceneTransfer", "FeedbackReceive", "ViewUniforms"])
                .reads(&[prod::GeometryReads::NAME, prod::MeshTable::NAME])
                .writes(&[
                    prod::GeometryPages::NAME,
                    prod::ShadowView::NAME,
                    prod::Staging::NAME,
                ]),
            GeometryStreaming,
        );
        graph.add(
            S::new("StreamingStats")
                .after(&["GeometryStreaming", "TextureStreaming"])
                .reads(&[
                    prod::Counters::NAME,
                    prod::TexturePages::NAME,
                    prod::GeometryPages::NAME,
                ])
                .writes(&[prod::StreamStats::NAME]),
            StreamingStats,
        );
        graph.add(
            S::new("RayScene")
                .after(&["SkinUpload", "InstanceSync"])
                .reads(&[
                    prod::Geometry::NAME,
                    prod::Transforms::NAME,
                    prod::SkinBuffer::NAME,
                    prod::Assets::NAME,
                ])
                .writes(&[
                    prod::TLAS::NAME,
                    prod::RayMeshes::NAME,
                    prod::RayStats::NAME,
                ]),
            RayScene,
        );
        graph.add(
            S::new("BindTargets")
                .after(&[
                    "ViewUniforms",
                    "GeometryStreaming",
                    "TextureStreaming",
                    "RayScene",
                ])
                .writes(&[prod::Targets::NAME]),
            BindTargets,
        );
        graph.add(
            S::new("FrameOutput")
                .after(&["BindTargets", "StreamingStats"])
                .reads(&[prod::Ldr::NAME, prod::ResolvedHdr::NAME])
                .writes(&[prod::Readback::NAME, prod::Feedback::NAME]),
            FrameOutput,
        );
        Self {
            graph,
            custom_transients: Vec::new(),
            cached_lifetimes: std::sync::Mutex::new(None),
        }
    }
}

impl RenderSystemGraph {
    fn invalidate_lifetime_cache(&mut self) {
        *self.cached_lifetimes.lock().unwrap() = None;
    }

    /// Declaratively request a transient RDG color image whose physical backing is
    /// automatically packed and aliased from the compiled system graph lifetimes.
    pub fn declare_transient_image(&mut self, desc: crate::TransientImageDesc) {
        self.custom_transients.push(desc);
        self.invalidate_lifetime_cache();
    }

    /// Add a feature before or after other features. Target lifetime and the
    /// end-of-frame readbacks are hard boundaries even for a custom renderer.
    pub fn add(&mut self, spec: SystemSpec, system: impl RenderSystem) {
        self.graph.constrain("BindTargets", spec.name);
        self.graph.constrain(spec.name, "FrameOutput");
        self.graph.add(spec, Step::Feature(Box::new(system)));
        self.invalidate_lifetime_cache();
    }
    /// Preserve the current producer/consumer relationships before accepting
    /// extensions. Adding a feature can still split an edge or introduce work
    /// in parallel. An attempt to invert an existing dependency is a cycle.
    pub fn preserve_dependencies(&mut self) -> Result<()> {
        self.invalidate_lifetime_cache();
        self.graph.preserve_dependencies()
    }
    pub fn replace(&mut self, name: &str, system: impl RenderSystem) -> Result<()> {
        let i = self
            .graph
            .specs()
            .iter()
            .position(|s| s.name == name)
            .with_context(|| format!("missing render system {name}"))?;
        ensure!(
            matches!(self.graph.tasks()[i], Step::Feature(_)),
            "{name} is a frame boundary or upload system"
        );
        *self.graph.task_mut(i) = Step::Feature(Box::new(system));
        self.invalidate_lifetime_cache();
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        self.graph.plan()?;
        ensure!(
            self.graph.specs().iter().any(|s| s.writes.contains(&"Ldr")),
            "render graph has no Ldr producer"
        );
        Ok(())
    }
    pub fn describe(&self) -> Result<GraphSnapshot> {
        let mut g = self.graph.describe("Render")?;
        for (node, step) in g.nodes.iter_mut().zip(self.graph.tasks()) {
            node.queue = "RenderThread".into();
            if !matches!(step, Step::Feature(_)) {
                node.group = "Frame".into();
            }
        }
        let id = |name: &str| {
            self.graph
                .specs()
                .iter()
                .position(|s| s.name == name)
                .unwrap()
        };
        g.edges.push(GraphEdge {
            from: id("FrameOutput"),
            to: id("FeedbackReceive"),
            label: format!("feedback N+{MAX_FRAMES_IN_FLIGHT}"),
            next_frame: true,
        });
        Ok(g)
    }

    /// The caller owns the frame slot fence. Executes the frame-level world tick once
    /// (`tick_world_scene`) followed by viewport-level RDG recording (`record_viewport`).
    pub fn record(&self, mut frame: RenderFrame<'_>) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let world_state = self.tick_world_scene(&mut frame)?;
        self.record_viewport(frame, world_state)
    }

    /// Phase 1 (Frame-Global): Execute world-level feedback readback, asset/surface polling,
    /// `GPUScene` instance/skin/light sync, `.ndag`/SVT/RVT streaming, and `RayScene` updates
    /// once per frame before any viewport records its RDG passes.
    pub fn tick_world_scene(&self, frame: &mut RenderFrame<'_>) -> Result<WorldTickState> {
        let plan = self.graph.plan()?;
        let snapshot = frame.snapshot;
        // Negotiated resources are fixed for the lifetime of this view.
        // Freeze one decision per graph. The RHI may signal failure while
        // the next frame is recording, so systems must not poll separately.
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
                    // Resolve feature demand after instantiation and material edits. Both
                    // RayScene and ViewUniforms depend on this step.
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
                        engine_rhi::RayTracingBackend::supports_ray_queries(&*scene.shared.device),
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
                    scene.world.rays.reset(rays);
                    enabled = rays.any();
                    if enabled {
                        struct RayCorePipelines {
                            update: crate::ray_scene::RayUpdatePipelines,
                            clas: crate::geometry_streaming::ClasPipelines,
                            blas: crate::ray_scene::BlasPipelines,
                            deform: crate::ray_scene::DeformPipelines,
                        }
                        let pipes = scene.shared.features.get_or_init::<RayCorePipelines>(|| {
                            let h = scene.shared.pipeline_registry.compile_compute_batch(
                                frame.workers,
                                &[
                                        ("ray_scene_patch", crate::shaders::RAY_SCENE_PATCH_COMP),
                                        ("ray_scene_clear", crate::shaders::RAY_SCENE_CLEAR_COMP),
                                        (
                                            "ray_scene_compact",
                                            crate::shaders::RAY_SCENE_COMPACT_COMP,
                                        ),
                                        (
                                            "ray_scene_ptlas_emit",
                                            crate::shaders::RAY_SCENE_PTLAS_EMIT_COMP,
                                        ),
                                        (
                                            "clas_clear_pages",
                                            crate::shaders::CLAS_CLEAR_PAGES_COMP,
                                        ),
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
                        let root_table_bda = cam_bda
                            + std::mem::offset_of!(crate::snapshot::CameraPacket, root_addresses)
                                as u64;
                        let stream_table_bda = cam_bda
                            + std::mem::offset_of!(crate::snapshot::CameraPacket, stream_addresses)
                                as u64;
                        let surfaces = &scene.world.surfaces;
                        let asset_dag_id = &scene.world.asset_dag_id;
                        let geom_streaming = &mut scene.world.geom_streaming;
                        let skins_buf = (
                            scene.slots.frame_bufs[slot].skins_gpu_buf.handle,
                            scene.slots.frame_bufs[slot].skins_gpu_buf.device_address,
                        );
                        scene.world.rays.prepare(
                            &scene.shared.device,
                            &mut gpu,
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
                    }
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
        frame
            .gpu_scene
            .ensure_transient_targets(&lifetime_plan, current)?;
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
            let mut gantt = Vec::with_capacity(t.transient.gantt.len() + buf_pool.gantt.len());
            gantt.extend(t.transient.gantt.iter().cloned());
            gantt.extend(buf_pool.gantt.iter().cloned());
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

        let cfg_hash = lifetimes::transient_config_hash(
            lifetime_plan.topology_hash,
            frame.gpu_scene,
            config,
        );
        frame.gpu_scene.update_transient_pools(
            current,
            cfg_hash,
            &lifetime_plan,
            &report.observed_lifetimes,
        )?;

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
