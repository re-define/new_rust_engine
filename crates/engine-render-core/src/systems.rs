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
use engine_rhi_vulkan::{MAX_FRAMES_IN_FLIGHT, RhiFramePacket, WorkerCommandPools};
use std::time::Instant;

pub struct RenderFrame<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub workers: &'a WorkerPool,
    pub cmd_pools: &'a WorkerCommandPools,
    pub gpu_scene: &'a mut GpuSceneCache,
    pub assets: &'a AssetRegistry,
    pub transfer: &'a mut GpuTransferStaging,
    pub readback_rgba: bool,
    pub has_swapchain: bool,
}
impl RenderFrame<'_> {
    fn slot(&self) -> usize {
        self.snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT
    }
    fn env(&self, lighting: crate::LightingDemand) -> RenderContext<'_> {
        RenderContext {
            snapshot: self.snapshot,
            config: self.config,
            gpu_scene: self.gpu_scene,
            workers: self.workers,
            cmd_pools: self.cmd_pools,
            frame_slot: self.slot(),
            lighting,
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
    // Logical product and first feature allowed to overwrite its backing memory.
    reuse: &'static [(&'static str, &'static str)],
}

impl Default for RenderSystemGraph {
    fn default() -> Self {
        use Step::*;
        use SystemSpec as S;
        let mut graph = SystemGraph::default();
        graph.add(
            S::new("FeedbackReceive")
                .reads(&["RetiredSlot"])
                .writes(&["PageRequests", "Counters"]),
            FeedbackReceive,
        );
        graph.add(
            S::new("AssetChanges")
                .reads(&["Assets"])
                .writes(&["AssetDelta"]),
            AssetChanges,
        );
        graph.add(
            S::new("GeometryPool")
                .after(&["AssetChanges", "FeedbackReceive"])
                .reads(&["AssetDelta"])
                .writes(&["MeshTable", "GeometryPages", "AssemblyRefs", "RayMeshes"]),
            GeometryPool,
        );
        graph.add(
            S::new("SurfacePool")
                .after(&["GeometryPool"])
                .reads(&["Assets", "AssetDelta", "AssemblyRefs"])
                .writes(&["Materials", "Textures"]),
            SurfacePool,
        );
        graph.add(
            S::new("SkinUpload")
                .reads(&["SkinPalette"])
                .writes(&["SkinBuffer", "Staging"]),
            SkinUpload,
        );
        graph.add(
            S::new("LightUpload")
                .reads(&["Lights"])
                .writes(&["LightBuffer"]),
            LightUpload,
        );
        graph.add(
            S::new("InstanceSync")
                .after(&["SurfacePool"])
                .reads(&[
                    "Camera",
                    "Geometry",
                    "Transforms",
                    "Surfaces",
                    "Motion",
                    "SkinPalette",
                    "Assets",
                ])
                .writes(&[
                    "MeshTable",
                    "Materials",
                    "Textures",
                    "Instances",
                    "DrawBatches",
                    "GeometryHints",
                ]),
            InstanceSync,
        );
        graph.add(
            S::new("GeometryPrefetch")
                .after(&["InstanceSync", "FeedbackReceive"])
                .reads(&["PageRequests", "MeshTable", "GeometryHints"])
                .writes(&["GeometryReads"]),
            GeometryPrefetch,
        );
        graph.add(
            S::new("ViewUniforms")
                .after(&["GeometryPrefetch", "LightUpload"])
                .reads(&["Camera", "Instances", "LightBuffer", "Counters", "Textures"])
                .writes(&["View", "ShadowView"]),
            ViewUniforms,
        );
        graph.add(
            S::new("SceneTransfer")
                .after(&["GeometryPrefetch", "SkinUpload"])
                .reads(&["MeshTable", "Materials"])
                .writes(&["SceneTables", "Staging"]),
            SceneTransfer,
        );
        graph.add(
            S::new("TextureStreaming")
                .after(&["SceneTransfer", "FeedbackReceive"])
                .reads(&["PageRequests", "Textures"])
                .writes(&["TexturePages", "Staging"]),
            TextureStreaming,
        );
        graph.add(
            S::new("GeometryStreaming")
                .after(&["SceneTransfer", "FeedbackReceive", "ViewUniforms"])
                .reads(&["GeometryReads", "MeshTable"])
                .writes(&["GeometryPages", "ShadowView", "Staging"]),
            GeometryStreaming,
        );
        graph.add(
            S::new("StreamingStats")
                .after(&["GeometryStreaming", "TextureStreaming"])
                .reads(&["Counters", "TexturePages", "GeometryPages"])
                .writes(&["StreamStats"]),
            StreamingStats,
        );
        graph.add(
            S::new("RayScene")
                .after(&["SkinUpload", "InstanceSync"])
                .reads(&["Geometry", "Transforms", "SkinBuffer", "Assets"])
                .writes(&["TLAS", "RayMeshes", "RayStats"]),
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
                .writes(&["Targets"]),
            BindTargets,
        );
        graph.add(
            S::new("FrameOutput")
                .after(&["BindTargets", "StreamingStats"])
                .reads(&["Ldr", "ResolvedHdr"])
                .writes(&["Readback", "Feedback"]),
            FrameOutput,
        );
        Self { graph, reuse: &[] }
    }
}

impl RenderSystemGraph {
    /// Set target lifetimes for the selected pipeline before adding features.
    /// All users of an old product (including later plugins) must finish before
    /// the first writer of its alias. RDG still verifies the actual byte ranges.
    pub fn with_target_reuse(reuse: &'static [(&'static str, &'static str)]) -> Self {
        Self {
            reuse,
            ..Self::default()
        }
    }

    /// Add a feature before or after other features. Target lifetime and the
    /// end-of-frame readbacks are hard boundaries even for a custom renderer.
    pub fn add(&mut self, spec: SystemSpec, system: impl RenderSystem) {
        self.graph.constrain("BindTargets", spec.name);
        self.graph.constrain(spec.name, "FrameOutput");
        for &(product, next_writer) in self.reuse {
            if spec.reads.contains(&product) || spec.writes.contains(&product) {
                self.graph.constrain(spec.name, next_writer);
            }
        }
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

    /// The caller owns the frame slot fence. This consumes CPU components and
    /// produces a self-contained packet which the RHI thread can execute later.
    pub fn record(&self, frame: RenderFrame<'_>) -> Result<(RhiFramePacket, RdgCompileReport)> {
        let plan = self.graph.plan()?;
        let snapshot = frame.snapshot;
        // Negotiated resources are fixed for the lifetime of this view.
        // Freeze one decision per graph. The RHI may signal failure while
        // the next frame is recording, so systems must not poll separately.
        let mut effective = *frame.config;
        effective.options.reconstruction = frame.gpu_scene.reconstruction.effective_request();
        let frame = RenderFrame {
            config: &effective,
            ..frame
        };
        let config = frame.config;
        frame.gpu_scene.targets.visibility_capture(
            &frame.gpu_scene.device,
            frame.readback_rgba && config.capture_visibility,
        )?;
        let assets = frame.assets;
        let slot = frame.slot();
        let mut capture = config.capture_graph.then(|| self.describe()).transpose()?;
        let mut rays = crate::config::RayDemand::default();
        let mut lighting = crate::LightingDemand::default();
        let device = &frame.gpu_scene.device;
        let completed = device.completed_graphics_timeline()?;
        let current = device
            .graphics_timeline_value
            .load(std::sync::atomic::Ordering::Relaxed)
            + 1;
        frame.transfer.reclaim(completed);
        let mut copies = Vec::new();
        let mut image_copies = Vec::new();
        let mut gpu = GpuSystemGraph::new();
        gpu.validate_resources(
            device
                .validation
                .frame(snapshot.time.frame_id, frame.gpu_scene.bindless.set),
        );
        gpu.set_async_compute_enabled(device.queues.has_dedicated_compute);
        gpu.set_transient_saved_bytes(frame.gpu_scene.targets.transient_vram_saved_bytes);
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
                        scene.frame_bufs[slot].feedback_frame_id;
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
                    // Resolve feature demand after instantiation and material edits. Both
                    // RayScene and ViewUniforms depend on this step.
                    let mut requested = crate::RenderRequests {
                        config,
                        scene,
                        rays: Default::default(),
                        lighting: Default::default(),
                    };
                    for step in self.graph.tasks() {
                        if let Step::Feature(f) = step {
                            f.request_resources(&mut requested);
                        }
                    }
                    rays = config.ray_demand(scene.device.mega.is_some(), requested.rays)?;
                    lighting = requested.lighting;
                }
                GeometryPrefetch => scene.geom_streaming.request_view_pages(
                    &scene.last_geom_feedback_requests,
                    &scene.last_geom_page_used_bits,
                    current,
                    config.page_budgets,
                    snapshot.time.frame_id,
                )?,
                ViewUniforms => scene.write_view(slot, snapshot, config, rays, lighting)?,
                SceneTransfer => scene.stage_scene_tables(staging, current, &mut copies)?,
                TextureStreaming => {
                    let (buffers, images) = scene.vt.tick_svt_feedback_and_uploads(
                        crate::virtual_texture::TileFeedback {
                            keys: &scene.last_svt_requests,
                            serial: scene.frame_bufs[slot].feedback_vt_serial,
                            frame: snapshot.time.frame_id,
                        },
                        staging,
                        current,
                        completed,
                        config.page_budgets,
                    )?;
                    copies.extend(buffers);
                    image_copies = images;
                }
                GeometryStreaming => {
                    copies.extend(scene.geom_streaming.install_ready_pages(
                        staging,
                        current,
                        completed,
                        config.page_budgets,
                    )?);
                    scene.publish_geometry_revisions(slot)?;
                }
                StreamingStats => stats::collect(scene, &mut frame.transfer.stats),
                RayScene => {
                    scene.rays.reset(rays);
                    enabled = rays.any();
                    if enabled {
                        scene.rays.prepare(
                            &scene.device,
                            &mut gpu,
                            snapshot,
                            assets,
                            crate::ray_scene::RayInput {
                                dir: scene.dag_cache_dir.as_deref(),
                                wind: config.options.ray_wind,
                                skin: (
                                    scene.pipelines.ray_skin,
                                    scene.frame_bufs[slot].skins_gpu_buf.device_address,
                                ),
                                materials: &|key| scene.surfaces.slot(key),
                            },
                        )?;
                    }
                    frame.transfer.stats.ray_wind = scene.rays.wind_stats;
                    frame.transfer.stats.fixed_opaque_surfaces =
                        scene.rays.surface() != 0 && scene.rays.fixed_opaque_surfaces();
                }
                BindTargets => {
                    frame.cmd_pools.reset_frame_slot(slot)?;
                    targets = Some(RenderBlackboard::register(
                        &scene.targets,
                        snapshot.time.frame_id,
                        &mut gpu,
                    ));
                }
                Feature(system) => {
                    let env = frame.env(lighting);
                    enabled = system.is_enabled(&env);
                    if enabled {
                        system
                            .record(
                                &env,
                                &mut gpu,
                                targets.as_mut().context("targets not bound")?,
                            )
                            .with_context(|| format!("render system {name}"))?;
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
                gpu.label_resources(board, frame.gpu_scene, slot);
            }
        }
        if let Some(resources) = gpu.resources_mut() {
            let targets = &frame.gpu_scene.targets;
            for mip in 1..targets.bloom_pyramid.mip_levels as usize {
                resources.image_slot(targets.bloom_pyramid.handle, 0, targets.slots.bloom_s[mip]);
                resources.image_slot(targets.bloom_pyramid.handle, 1, targets.slots.bloom_u[mip]);
            }
            frame
                .gpu_scene
                .declare_resources(resources)
                .inspect_err(|err| resources.record_rejection(err))?;
        }
        let _compile = trace.span("Render", "CompileGPU");
        let (mut packet, report) = gpu.compile(snapshot.time.frame_id, copies)?;
        packet.image_copies = image_copies;
        if frame.has_swapchain {
            let t = &frame.gpu_scene.targets;
            packet.present_blit_src = Some((t.ldr_output.handle, t.display_extent()));
        }
        frame.gpu_scene.frame_bufs[slot].feedback_vt_serial =
            frame.gpu_scene.vt.registration_serial;
        frame.gpu_scene.frame_bufs[slot].feedback_frame_id = Some(snapshot.time.frame_id);
        frame.gpu_scene.record_memory(
            snapshot.time.frame_id,
            config.gpu_memory_budget_bytes,
            frame.transfer,
        );
        Ok((packet, report))
    }
}
