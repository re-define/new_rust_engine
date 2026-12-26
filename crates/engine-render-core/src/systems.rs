//! Render-thread ECS. Keep the compiled logical systems across frames. GPU
//! systems use the concrete image versions, buffers and outputs of this frame.
mod output;
mod stats;

use crate::{
    GpuSceneCache, GpuSystemGraph, GpuTransferStaging, RdgCompileReport, RenderBlackboard,
    RenderConfig, RenderContext, RenderSnapshot, RenderSystem,
};
use anyhow::{Context, Result, ensure};
use engine_assets::AssetRegistry;
use engine_core::system_graph::{GraphEdge, GraphSnapshot, SystemGraph, SystemSpec};
use engine_jobs::WorkerPool;
use engine_rhi::{
    BarrierPlan, CompiledPassSubmit, RayTracingBackend, RhiFramePacket, RhiQueueKind,
};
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
        }
    }
}

impl RenderSystemGraph {
    /// Declaratively request a transient RDG color image whose physical backing is
    /// automatically packed and aliased from the compiled system graph lifetimes.
    pub fn declare_transient_image(&mut self, desc: crate::TransientImageDesc) {
        self.custom_transients.push(desc);
    }

    /// Compute the exact logical lifetime intervals for every product in the compiled graph.
    /// Drives automatic RDG transient heap aliasing with zero manual reuse strings.
    pub fn transient_lifetimes(&self) -> Result<crate::TransientLifetimePlan> {
        self.transient_lifetimes_for(false)
    }

    pub fn transient_lifetimes_for(
        &self,
        extend_lifetimes: bool,
    ) -> Result<crate::TransientLifetimePlan> {
        let plan = self.graph.plan()?;
        Ok(self.build_lifetime_plan(&plan.order, extend_lifetimes))
    }

    fn build_lifetime_plan(
        &self,
        order: &[usize],
        extend_lifetimes: bool,
    ) -> crate::TransientLifetimePlan {
        use std::collections::{HashMap, HashSet};
        use std::hash::{Hash, Hasher};

        let mut intervals: HashMap<&'static str, (usize, usize)> = HashMap::new();
        let specs = self.graph.specs();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        order.len().hash(&mut hasher);
        extend_lifetimes.hash(&mut hasher);
        for (pos, &idx) in order.iter().enumerate() {
            let spec = &specs[idx];
            spec.name.hash(&mut hasher);
            // Scale system ordinals into the exact 256-tick coordinate space used by
            // `ObservedPassLifetimes` (`group_ord * 256 + sub_pass`) so fallback
            // `product_intervals` and refined `pass_image_intervals` live in one timeline.
            let tick_start = pos * 256;
            let tick_end = pos * 256 + 255;
            for &p in spec.reads.iter().chain(spec.writes.iter()) {
                intervals
                    .entry(p)
                    .and_modify(|(first, last)| {
                        *first = (*first).min(tick_start);
                        *last = (*last).max(tick_end);
                    })
                    .or_insert((tick_start, tick_end));
            }
        }
        self.custom_transients.len().hash(&mut hasher);
        for desc in &self.custom_transients {
            desc.name.hash(&mut hasher);
            desc.extent.hash(&mut hasher);
            desc.mip_levels.hash(&mut hasher);
            desc.max_mips.hash(&mut hasher);
            desc.products.hash(&mut hasher);
            desc.external_output.hash(&mut hasher);
            desc.per_mip_views.hash(&mut hasher);
        }
        let async_products: HashSet<&'static str> = crate::products::prod::ASYNC_COMPUTE_PRODUCTS
            .iter()
            .copied()
            .collect();
        crate::TransientLifetimePlan {
            topology_hash: hasher.finish().max(1),
            product_intervals: intervals,
            async_products,
            pass_image_intervals: HashMap::new(),
            custom_images: self.custom_transients.clone(),
            extend_lifetimes,
        }
    }

    /// Add a feature before or after other features. Target lifetime and the
    /// end-of-frame readbacks are hard boundaries even for a custom renderer.
    pub fn add(&mut self, spec: SystemSpec, system: impl RenderSystem) {
        self.graph.constrain("BindTargets", spec.name);
        self.graph.constrain(spec.name, "FrameOutput");
        self.graph.add(spec, Step::Feature(Box::new(system)));
    }
    /// Preserve the current producer/consumer relationships before accepting
    /// extensions. Adding a feature can still split an edge or introduce work
    /// in parallel. An attempt to invert an existing dependency is a cycle.
    pub fn preserve_dependencies(&mut self) -> Result<()> {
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

    /// Record this render graph targeting an explicit isolated `ViewportId` (e.g. PiP,
    /// reflection camera, or editor secondary viewport), restoring the previous viewport afterward.
    pub fn record_viewport(
        &self,
        viewport: crate::ViewportId,
        frame: RenderFrame<'_>,
    ) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let prev = frame.gpu_scene.switch_active_viewport(viewport)?;
        let res = self.record(RenderFrame {
            gpu_scene: frame.gpu_scene,
            ..frame
        });
        let restore = frame.gpu_scene.switch_active_viewport(prev);
        let out = res?;
        restore?;
        Ok(out)
    }

    /// The caller owns the frame slot fence. This consumes CPU components and
    /// produces a self-contained packet which the RHI thread can execute later.
    pub fn record(&self, frame: RenderFrame<'_>) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.graph.plan()?;
        let snapshot = frame.snapshot;
        // Negotiated resources are fixed for the lifetime of this view.
        // Freeze one decision per graph. The RHI may signal failure while
        // the next frame is recording, so systems must not poll separately.
        let mut effective = *frame.config;
        effective.options.reconstruction =
            frame.gpu_scene.viewport.reconstruction.effective_request();
        let frame = RenderFrame {
            config: &effective,
            ..frame
        };
        let config = frame.config;
        frame.gpu_scene.viewport.targets.visibility_capture(
            &frame.gpu_scene.shared.device,
            frame.readback_rgba && config.capture_visibility,
        )?;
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
        let lifetime_plan = self.build_lifetime_plan(&plan.order, config.rdg.extend_lifetimes);
        frame
            .gpu_scene
            .ensure_transient_targets(&lifetime_plan, current)?;
        frame.gpu_scene.viewport.targets.gc_compute_buffers(
            snapshot.time.frame_id,
            current,
            &frame.gpu_scene.shared.deletions,
        );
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
        let mut targets = None;
        for &i in &plan.order {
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
                            use engine_rhi::RayTracingBackend;
                            if scene.shared.device.supports_ray_queries() {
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
                            } else {
                                let null = engine_rhi::PipelineHandle::null();
                                Ok(RayCorePipelines {
                                    update: crate::ray_scene::RayUpdatePipelines {
                                        patch: null,
                                        clear: null,
                                        compact: null,
                                        ptlas_emit: null,
                                    },
                                    clas: crate::geometry_streaming::ClasPipelines {
                                        clear_pages: null,
                                        prepare: null,
                                        prepare_templates: null,
                                        plan_move: null,
                                    },
                                    blas: crate::ray_scene::BlasPipelines {
                                        select: null,
                                        plan_move: null,
                                    },
                                    deform: crate::ray_scene::DeformPipelines {
                                        select: null,
                                        skin: null,
                                        publish: null,
                                    },
                                })
                            }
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
                BindTargets => {
                    frame.cmd_pools.reset_frame_slot(slot)?;
                    targets = Some(RenderBlackboard::register(
                        &scene.viewport.targets,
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
            }
            if let (Some(g), Some(t)) = (&mut capture, start) {
                g.nodes[i].skipped = !enabled;
                g.nodes[i].detail = format!("{:.4} ms", t.elapsed().as_secs_f64() * 1000.);
            }
        }
        if let Some(g) = capture {
            gpu.capture(g);
            if let Some(ref board) = targets {
                label_rdg_resources(&mut gpu, board, frame.gpu_scene, slot);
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

        // Pass-level observed lifetime feedback -> repack both transient image & buffer pools
        // for steady state using a full configuration hash covering all pass-enabling toggles.
        {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            lifetime_plan.topology_hash.hash(&mut h);
            frame.gpu_scene.viewport.targets.width.hash(&mut h);
            frame.gpu_scene.viewport.targets.height.hash(&mut h);
            frame.gpu_scene.viewport.targets.display_width.hash(&mut h);
            frame.gpu_scene.viewport.targets.display_height.hash(&mut h);
            config.enable_shadows.hash(&mut h);
            config.rdg.enable_async_compute.hash(&mut h);
            (config.options.shadow as u8).hash(&mut h);
            (config.options.rays as u8).hash(&mut h);
            (config.options.local_shadows as u8).hash(&mut h);
            (config.options.direct as u8).hash(&mut h);
            (config.options.indirect as u8).hash(&mut h);
            (config.options.reflections as u8).hash(&mut h);
            (config.options.transmission as u8).hash(&mut h);
            (config.options.clouds as u8).hash(&mut h);
            (config.options.radiance_cache as u8).hash(&mut h);
            (config.options.reflection_cache as u8).hash(&mut h);
            (config.options.denoise as u8).hash(&mut h);
            (config.options.particles as u8).hash(&mut h);
            (config.options.pcg as u8).hash(&mut h);
            config.options.reflection_resampling.hash(&mut h);
            (config.options.reconstruction.mode as u8).hash(&mut h);
            (config.options.reconstruction.quality as u8).hash(&mut h);
            frame.gpu_scene.has_voxel_bricks().hash(&mut h);
            frame.gpu_scene.has_tessellation().hash(&mut h);
            frame.gpu_scene.update_transient_pools(
                current,
                h.finish().max(1),
                &lifetime_plan,
                &report.observed_lifetimes,
            )?;
        }

        // P1: Worker-parallel secondary command buffer recording for contiguous compute/transfer slices.
        // Disabled automatically when per-pass GPU timestamp profiling is active so individual passes stay visible.
        if config.rdg.enable_parallel_record
            && !frame.gpu_profiler_active
            && frame.workers.total_slots() > 1
        {
            let _par = trace.span("Render", "ParallelComputeRecord");
            parallel_record_compute_batches(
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
}

/// Minimum contiguous compute/transfer/barrier run length worth splitting across worker threads.
const MIN_PARALLEL_COMPUTE_RUN: usize = 8;

#[inline]
fn is_parallel_secondary_eligible(pass: &CompiledPassSubmit) -> bool {
    matches!(
        pass,
        CompiledPassSubmit::ComputeDispatch { .. }
            | CompiledPassSubmit::ComputeDispatchIndirect { .. }
            | CompiledPassSubmit::BarrierOnly { .. }
            | CompiledPassSubmit::FillBuffer { .. }
            | CompiledPassSubmit::CopyBuffer { .. }
    )
}

/// Record long contiguous runs of compute/transfer passes inside Graphics batches concurrently
/// across `WorkerPool` into Vulkan Secondary Command Buffers (`CompiledPassSubmit::ParallelSecondary`).
fn parallel_record_compute_batches(
    packet: &mut RhiFramePacket,
    report: &mut RdgCompileReport,
    device: &engine_rhi_vulkan::VulkanDevice,
    bindless: &engine_rhi_vulkan::BindlessHeap,
    workers: &WorkerPool,
    cmd_pools: &WorkerCommandPools,
    frame_slot: usize,
) -> Result<()> {
    let resources = &mut packet.resources;
    for batch in &mut packet.batches {
        if batch.queue != RhiQueueKind::Graphics || batch.passes.len() < MIN_PARALLEL_COMPUTE_RUN {
            continue;
        }
        let queue = batch.queue;
        let old_passes = std::mem::take(&mut batch.passes);
        let mut new_passes = Vec::with_capacity(old_passes.len());
        let mut run_buf: Vec<CompiledPassSubmit> = Vec::new();

        let mut flush_run = |run: &mut Vec<CompiledPassSubmit>,
                             out: &mut Vec<CompiledPassSubmit>,
                             report: &mut RdgCompileReport|
         -> Result<()> {
            if run.len() < MIN_PARALLEL_COMPUTE_RUN {
                out.append(run);
                return Ok(());
            }
            // Audit every folded pass BEFORE replacing the run with `ParallelSecondary`,
            // so indirect args buffers, CopyBuffer, and FillBuffer never bypass validation.
            if let Some(audit) = resources.as_deref_mut() {
                for pass in run.iter() {
                    if let Err(err) = audit.audit_pass(queue, pass) {
                        audit.record_rejection(&err);
                        return Err(err);
                    }
                }
            }
            let recorded = workers.try_map_chunks_with_priority(
                engine_jobs::JobPriority::High,
                run,
                |chunk, ctx| {
                    let sec = cmd_pools.acquire_secondary(ctx.worker_index, frame_slot)?;
                    engine_rhi_vulkan::record_parallel_secondary_slice(device, bindless, sec, chunk)
                },
            )?;
            let pass_count = run.len() as u32;
            let mut secondary_cmds = Vec::with_capacity(recorded.len());
            let mut bind_calls_saved = 0u32;
            for (cmd, saved) in recorded {
                secondary_cmds.push(cmd);
                bind_calls_saved += saved;
            }
            report.parallel_recorded_passes += pass_count as usize;
            report.parallel_secondary_cmds += secondary_cmds.len();
            out.push(CompiledPassSubmit::ParallelSecondary {
                name: format!("ParallelCompute({pass_count} passes)").into(),
                barriers: BarrierPlan::default(),
                pass_count,
                bind_calls_saved,
                secondary_cmds,
            });
            run.clear();
            Ok(())
        };

        for pass in old_passes {
            if is_parallel_secondary_eligible(&pass) {
                run_buf.push(pass);
            } else {
                flush_run(&mut run_buf, &mut new_passes, report)?;
                new_passes.push(pass);
            }
        }
        flush_run(&mut run_buf, &mut new_passes, report)?;
        batch.passes = new_passes;
    }
    Ok(())
}

/// Resolve diagnostic names for all frame targets and scene buffers only when capturing an RDG graph.
fn label_rdg_resources(
    gpu: &mut GpuSystemGraph,
    board: &RenderBlackboard,
    scene: &GpuSceneCache,
    slot: usize,
) {
    let targets = &scene.viewport.targets;
    let world = &scene.world;
    let frame = &scene.slots.frame_bufs[slot];
    macro_rules! images { ($($name:ident),*) => {$(gpu.name_image(board.$name, stringify!($name));)*} }
    macro_rules! buffers { ($obj:ident,$($name:ident),*) => {$(gpu.name_buffer($obj.$name.handle, stringify!($name));)*} }
    // Transient images already carry their canonical `TransientImageDesc::name` registered by
    // `RenderBlackboard::register` so Pass-level interval lookup always matches `desc.name`.
    images!(gbuf_normal, depth_reverse_z, motion_vectors);
    if let Some(taa) = board.slot::<crate::TaaHistorySlot>() {
        gpu.name_image(taa.prev, "taa_history_prev");
        gpu.name_image(taa.next, "taa_history_next");
    }
    buffers!(
        targets,
        readback_rgba8,
        vis64_buf,
        shading_mask_buf,
        mat_pixel_list_buf,
        hiz_pyramid_buf
    );
    buffers!(
        world,
        mesh_table_buf,
        assembly_transforms_buf,
        instances_gpu_buf,
        material_table_buf
    );
    buffers!(
        frame,
        camera_buf,
        dirty_patches_buf,
        prev_models_buf,
        skins_gpu_buf,
        lights_buf,
        light_grid_buf,
        world_lights,
        world_light_grid,
        world_surface_buf,
        cluster_args_buf,
        cluster_vis_pass1_buf,
        cluster_vis_pass2_buf,
        cluster_soft_tri_pass1_buf,
        cluster_soft_tri_pass2_buf,
        brick_vis_pass1_buf,
        brick_vis_pass2_buf,
        brick_soft_pass1_buf,
        brick_soft_pass2_buf,
        brick_depth_buckets_buf,
        visible_main_buf,
        visible_pass2_buf,
        indirect_template_buf,
        indirect_main_buf,
        indirect_pass2_buf,
        indirect_near_buf,
        indirect_far_buf,
        vis_frame_buf,
        vsm_frame_buf,
        atmosphere_buf,
        stylized_buf,
        feedback_buf,
        feedback_readback_buf
    );
    for (&name, entry) in targets.compute_buffers.lock().unwrap().iter() {
        gpu.name_buffer(entry.buffer.handle, name);
    }
    if let Some(buf) = &targets.readback_visibility {
        gpu.name_buffer(buf.handle, "visibility_readback");
    }
}
