use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_assets::AssetRegistry;
use engine_jobs::WorkerPool;
use engine_render_core::{
    FrameRenderTargets, GpuSceneCache, GpuStreamStats, GpuVirtualPageStreamer,
    ModularRenderPipeline, RdgBuilder, RdgCompileReport, RdgPassKind, RdgUsage, RenderBlackboard,
    RenderConfig, RenderSnapshot, VirtualStreamBudget, modules::ModuleBuildEnv,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, RhiStats, RhiThread, VulkanDevice,
    VulkanSwapchain, WorkerCommandPools,
};
use render_denoise::RelaxAtrousDenoiser;
use render_effects::AerialSkyEffectsModule;
use render_geometry::VisibilityGeometryModule;
use render_lighting::PhysicalLightingAlgorithm;
use render_material::SurfaceMaterialModule;
use render_post::TaaAndAcesPostStage;
use render_shadow::DirectionalShadowAlgorithm;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct RenderThreadMetrics {
    pub rt_ms: f32,
    pub gpu_wait_ms: f32,
    pub rhi: RhiStats,
    pub rdg: RdgCompileReport,
    pub gpu_stream: GpuStreamStats,
    pub width: u32,
    pub height: u32,
    pub triangles_drawn: u64,
    pub skeletal_foliage_entities: u32,
    pub voxel_foliage_entities: u32,
}

enum RtMsg {
    RegisterVirtualPackage {
        unit_id: u32,
        pages_path: PathBuf,
    },
    RenderFrame {
        snapshot: RenderSnapshot,
        config: RenderConfig,
        requested_virtual_units: Vec<u32>,
        readback_rgba: bool,
        reply: Sender<Result<(RenderThreadMetrics, Option<Vec<u8>>)>>,
    },
    Flush {
        done: Sender<Result<()>>,
    },
    Shutdown,
}

/// Dedicated Render Thread owning `GpuSceneCache`, `ModularRenderPipeline`, `GpuVirtualPageStreamer`,
/// `WorkerCommandPools`, and dispatching compiled `RhiFramePacket`s asynchronously to `RhiThread`
/// so CPU (Game Thread + Render Thread) prepares Frame N+1 / N while the GPU executes Frame N-1!
pub struct RenderThread {
    tx: Sender<RtMsg>,
    /// 1-frame overlapped GT -> RT pipeline reply channel (bounded backpressure without GPU stall).
    in_flight_reply: Option<Receiver<Result<(RenderThreadMetrics, Option<Vec<u8>>)>>>,
    last_metrics: RenderThreadMetrics,
    /// Wait-free coalesced swapchain extent `(width << 32) | height` so drag-resizing never blocks!
    desired_extent: Arc<std::sync::atomic::AtomicU64>,
    pub device_name: String,
    join: Option<JoinHandle<()>>,
}

impl RenderThread {
    pub fn spawn(
        device: Arc<VulkanDevice>,
        assets: Arc<AssetRegistry>,
        workers: Arc<WorkerPool>,
        width: u32,
        height: u32,
        swapchain: Option<VulkanSwapchain>,
        dag_cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let device_name = device.device_name.clone();
        let has_swapchain = swapchain.is_some();
        let desired_extent = Arc::new(std::sync::atomic::AtomicU64::new(
            ((width as u64) << 32) | (height as u64),
        ));
        let ext_clone = Arc::clone(&desired_extent);
        let (tx, rx) = bounded::<RtMsg>(MAX_FRAMES_IN_FLIGHT + 2);
        let (init_tx, init_rx) = bounded::<Result<()>>(1);

        let join = thread::Builder::new()
            .name("engine-render-thread".into())
            .spawn(move || {
                let init = (|| -> Result<_> {
                    let bindless = BindlessHeap::new(Arc::clone(&device))?;
                    let deletions = Arc::new(DeferredDeletionQueue::default());
                    let cmd_pools = WorkerCommandPools::new(
                        Arc::clone(&device),
                        workers.total_slots(),
                        device.queues.graphics,
                    )?;
                    let gpu_scene = GpuSceneCache::new(
                        Arc::clone(&device),
                        Arc::clone(&bindless),
                        width,
                        height,
                        dag_cache_dir,
                    )?;
                    let vstreamer = GpuVirtualPageStreamer::new(
                        Arc::clone(&device),
                        &bindless,
                        VirtualStreamBudget::default(),
                    )?;
                    let rhi = RhiThread::spawn(
                        Arc::clone(&device),
                        Arc::clone(&bindless),
                        Arc::clone(&deletions),
                        swapchain,
                    )?;
                    let pipeline = build_default_modular_pipeline();
                    Ok((cmd_pools, gpu_scene, vstreamer, rhi, pipeline))
                })();

                let (cmd_pools, mut gpu_scene, mut vstreamer, rhi, pipeline) = match init {
                    Ok(v) => {
                        let _ = init_tx.send(Ok(()));
                        v
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

                let mut slot_in_flight_tl = [0u64; MAX_FRAMES_IN_FLIGHT];

                while let Ok(msg) = rx.recv() {
                    match msg {
                        RtMsg::Shutdown => break,
                        RtMsg::Flush { done } => {
                            let res = rhi.flush();
                            slot_in_flight_tl = [0; MAX_FRAMES_IN_FLIGHT];
                            let _ = done.send(res);
                        }
                        RtMsg::RegisterVirtualPackage {
                            unit_id,
                            pages_path,
                        } => {
                            vstreamer.register_package(unit_id, pages_path);
                        }
                        RtMsg::RenderFrame {
                            snapshot,
                            config,
                            requested_virtual_units,
                            readback_rgba,
                            reply,
                        } => {
                            if has_swapchain {
                                let packed = ext_clone.load(std::sync::atomic::Ordering::Acquire);
                                let w = (packed >> 32) as u32;
                                let h = (packed & 0xFFFF_FFFF) as u32;
                                if w > 0 && h > 0 {
                                    let _ = rhi.resize_swapchain([w, h]);
                                }
                            }
                            let res = execute_render_frame(
                                &device,
                                &assets,
                                &workers,
                                &cmd_pools,
                                &mut gpu_scene,
                                &mut vstreamer,
                                &rhi,
                                &pipeline,
                                &mut slot_in_flight_tl,
                                &snapshot,
                                &config,
                                &requested_virtual_units,
                                readback_rgba,
                                has_swapchain,
                            );
                            let _ = reply.send(res);
                        }
                    }
                }
                let _ = rhi.flush();
                let _ = device.wait_idle();
            })?;

        init_rx.recv()??;
        Ok(Self {
            tx,
            in_flight_reply: None,
            last_metrics: RenderThreadMetrics::default(),
            desired_extent,
            device_name,
            join: Some(join),
        })
    }

    pub fn register_virtual_package(&self, unit_id: u32, pages_path: PathBuf) {
        let _ = self.tx.send(RtMsg::RegisterVirtualPackage {
            unit_id,
            pages_path,
        });
    }

    pub fn resize_swapchain(&self, extent: [u32; 2]) {
        let packed = ((extent[0] as u64) << 32) | (extent[1] as u64);
        self.desired_extent
            .store(packed, std::sync::atomic::Ordering::Release);
    }

    /// True 3-stage pipelined dispatch (`GT(N+1) || RT(N) || RHI(N) || GPU(N-1)`):
    /// - When `readback_rgba == false`: collects Frame N-1's RT metrics and queues Frame N
    ///   asynchronously, returning immediately so Game Thread prepares Frame N+1 while the GPU
    ///   executes Frame N-1 / N!
    /// - When `readback_rgba == true`: drains any prior in-flight frame, executes deterministically,
    ///   and returns exact RGBA8 pixels.
    pub fn render_frame(
        &mut self,
        snapshot: RenderSnapshot,
        config: RenderConfig,
        requested_virtual_units: Vec<u32>,
        readback_rgba: bool,
    ) -> Result<(RenderThreadMetrics, Option<Vec<u8>>)> {
        if !readback_rgba {
            let prev_metrics = if let Some(rx) = self.in_flight_reply.take() {
                let (m, _) = rx.recv()??;
                self.last_metrics = m.clone();
                m
            } else {
                self.last_metrics.clone()
            };
            let (reply_tx, reply_rx) = bounded(1);
            self.tx.send(RtMsg::RenderFrame {
                snapshot,
                config,
                requested_virtual_units,
                readback_rgba: false,
                reply: reply_tx,
            })?;
            self.in_flight_reply = Some(reply_rx);
            return Ok((prev_metrics, None));
        }

        // Synchronous readback path (video capture): drain previous pipelined frame first
        if let Some(rx) = self.in_flight_reply.take() {
            let (m, _) = rx.recv()??;
            self.last_metrics = m;
        }
        let (reply_tx, reply_rx) = bounded(1);
        self.tx.send(RtMsg::RenderFrame {
            snapshot,
            config,
            requested_virtual_units,
            readback_rgba: true,
            reply: reply_tx,
        })?;
        let (m, rgba) = reply_rx.recv()??;
        self.last_metrics = m.clone();
        Ok((m, rgba))
    }

    /// Drain all in-flight RenderThread + RhiThread + GPU pipelined frames cleanly.
    pub fn flush(&mut self) -> Result<()> {
        if let Some(rx) = self.in_flight_reply.take() {
            let (m, _) = rx.recv()??;
            self.last_metrics = m;
        }
        let (done_tx, done_rx) = bounded(1);
        self.tx.send(RtMsg::Flush { done: done_tx })?;
        done_rx.recv()?
    }
}

impl Drop for RenderThread {
    fn drop(&mut self) {
        let _ = self.flush();
        let _ = self.tx.send(RtMsg::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn build_default_modular_pipeline() -> ModularRenderPipeline {
    ModularRenderPipeline {
        geometry_modules: vec![Box::new(VisibilityGeometryModule)],
        shadow_algorithms: vec![Box::new(DirectionalShadowAlgorithm)],
        material_modules: vec![Box::new(SurfaceMaterialModule)],
        lighting_algorithms: vec![Box::new(PhysicalLightingAlgorithm)],
        denoiser: Box::new(RelaxAtrousDenoiser),
        effect_modules: vec![Box::new(AerialSkyEffectsModule)],
        post_stages: vec![Box::new(TaaAndAcesPostStage)],
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_render_frame(
    device: &VulkanDevice,
    assets: &AssetRegistry,
    workers: &WorkerPool,
    cmd_pools: &WorkerCommandPools,
    gpu_scene: &mut GpuSceneCache,
    vstreamer: &mut GpuVirtualPageStreamer,
    rhi: &RhiThread,
    pipeline: &ModularRenderPipeline,
    slot_in_flight_tl: &mut [u64; MAX_FRAMES_IN_FLIGHT],
    snapshot: &RenderSnapshot,
    config: &RenderConfig,
    requested_virtual_units: &[u32],
    readback_rgba: bool,
    has_swapchain: bool,
) -> Result<(RenderThreadMetrics, Option<Vec<u8>>)> {
    let frame_slot = (snapshot.frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
    workers.set_frame_index(snapshot.frame_index);

    // 0. Wait ONLY for THIS frame slot's previous GPU execution (Frame N - MAX_FRAMES_IN_FLIGHT),
    //    NEVER waiting for Frame N - 1 currently executing on the GPU!
    //    This guarantees `frame_bufs[frame_slot]` and `cmd_pools[frame_slot]` are free to overwrite
    //    while the GPU is busy rendering Frame N - 1 in parallel.
    let t_wait = Instant::now();
    if slot_in_flight_tl[frame_slot] > 0 {
        device.wait_timeline(device.graphics_timeline, slot_in_flight_tl[frame_slot])?;
    }
    let gpu_wait_ms = t_wait.elapsed().as_secs_f32() * 1000.0;

    let t0 = Instant::now();

    // 1. Upload frame Camera / VSM Clipmap / Instances / 64B Lights / Skin Matrices / MPC
    //    AND collect zero-stall retired `N - 2` GPU->CPU feedback (Hi-Z, VSM, SVT, Cluster-LOD)!
    gpu_scene.prepare_frame(
        frame_slot,
        snapshot,
        assets,
        config.taa_blend,
        config.denoise_mode as u32,
        vstreamer.svt_page_table.device_address,
        vstreamer.residency_mip_bias,
        vstreamer.page_residency_bda(),
    )?;

    // 2. Tick 64 KiB GPU Virtual Geometry, Async BC7/BC5 Texture Uploads & Real 2D SVT Atlas Streaming!
    let completed_tl = device.completed_graphics_timeline()?;
    let cur_tl = device
        .graphics_timeline_value
        .load(std::sync::atomic::Ordering::Relaxed)
        + 1;
    let gpu_fb = gpu_scene.last_gpu_feedback;
    let mut combined_units = requested_virtual_units.to_vec();
    for (word_i, &word) in gpu_fb.cluster_unit_mask().iter().enumerate() {
        if word == 0 {
            continue;
        }
        for bit in 0..32u32 {
            if (word & (1u32 << bit)) != 0 {
                let unit_id = (word_i as u32) * 32 + bit;
                if !combined_units.contains(&unit_id) {
                    combined_units.push(unit_id);
                }
            }
        }
    }
    let mut transfer_copies = vstreamer.tick(&combined_units, cur_tl, completed_tl)?;
    // Drain persistent `GpuOnly` Material Table, Mesh Table & Per-Slot Skinning DMA updates into Dedicated Transfer Queue!
    let scene_copies =
        gpu_scene.drain_gpu_scene_transfers(frame_slot, &mut vstreamer.staging, cur_tl)?;
    transfer_copies.extend(scene_copies);
    // Drain async BC7/BC5/RGBA8 texture mip-chain uploads (ZERO `immediate_submit()` stalls!)
    let mut image_copies = gpu_scene
        .vt
        .drain_async_uploads(&mut vstreamer.staging, cur_tl)?;
    let svt_budget = vstreamer
        .budget
        .max_upload_pages_per_frame
        .saturating_sub(transfer_copies.len() as u32)
        .max(12);
    let svt_keys: &[u32] = if !gpu_scene.last_svt_compact_keys.is_empty() {
        &gpu_scene.last_svt_compact_keys
    } else {
        gpu_fb.svt_tile_keys()
    };
    let svt_img_copies = vstreamer.tick_svt_feedback(
        svt_keys,
        gpu_fb.svt_feedback_count(),
        assets,
        &gpu_scene.vt,
        cur_tl,
        completed_tl,
        svt_budget,
    )?;
    image_copies.extend(svt_img_copies);
    vstreamer.stats.frustum_visible = gpu_fb.frustum_visible();
    vstreamer.stats.hiz_culled_pass1 = gpu_fb.hiz_culled_pass1();
    vstreamer.stats.hiz_recovered_pass2 = gpu_fb.hiz_recovered_pass2();
    vstreamer.stats.vsm_pages_requested = gpu_fb.vsm_requested();
    vstreamer.stats.vsm_cache_hits = gpu_fb.vsm_cache_hits();
    vstreamer.stats.vsm_dirty_updates = gpu_fb.vsm_dirty_updates();
    vstreamer.stats.vsm_pool_used = gpu_fb.vsm_pool_used();
    let ca = gpu_scene.last_cluster_args;
    vstreamer.stats.mesh_shader_active = device.supports_mesh_shader;
    vstreamer.stats.dag_assets_baked = gpu_scene.dag_assets_baked;
    vstreamer.stats.dag_cache_hits = gpu_scene.dag_cache_hits;
    vstreamer.stats.dag_cache_misses = gpu_scene.dag_cache_misses;
    vstreamer.stats.dag_instances_active = gpu_scene.active_dag_instance_count;
    vstreamer.stats.bvh_nodes_visited = ca[48];
    vstreamer.stats.dag_groups_selected = ca[49];
    vstreamer.stats.tri_clusters_pass1 = ca[50];
    vstreamer.stats.tri_clusters_hiz_culled = ca[51];
    vstreamer.stats.tri_clusters_recovered = ca[52];
    vstreamer.stats.soft_tri_clusters_rendered = ca[100];
    vstreamer.stats.bvh_nodes_hiz_culled = ca[116];
    vstreamer.stats.gpu_scene_dirty_patches = gpu_scene.dirty_patch_count;
    vstreamer.stats.voxel_bricks_rendered = ca[53];
    vstreamer.stats.soft_bricks_rendered = ca[58];
    vstreamer.stats.voxel_clusters_visible = ca[63];
    vstreamer.stats.proxy_root_voxel_clusters = ca[90];
    vstreamer.stats.sw_bricks_early_z_rejected = ca[61];
    vstreamer.stats.sw_bricks_traced_pixels = ca[62];
    vstreamer.stats.effective_cluster_tris_main = ca[54];
    vstreamer.stats.effective_cluster_tris_shadow = ca[55];
    vstreamer.stats.shadow_near_clusters = ca[56];
    vstreamer.stats.shadow_far_clusters = ca[57];
    vstreamer.stats.shadow_far_bricks = ca[59];
    vstreamer.stats.vis64_deferred_material_active = true;
    vstreamer.stats.material_pixels_binned = ca[60];
    vstreamer.stats.material_bin_pixels = [ca[76], ca[77], ca[78], ca[79], ca[80], ca[81]];
    vstreamer.stats.virtual_textures_registered = gpu_scene.vt.len() as u32;

    // 3. Reset per-worker Vulkan CommandPools for this frame slot (lock-free)
    cmd_pools.reset_frame_slot(frame_slot)?;

    // 4. Register all RenderTargets onto RDG & RenderBlackboard
    let mut rdg = RdgBuilder::new();
    let mut bb = RenderBlackboard::default();
    let t = &gpu_scene.targets;
    let s = &t.slots;
    let ping = (snapshot.frame_index as usize) % 2;
    let pong = 1 - ping;

    bb.gbuf_albedo = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.gbuf_albedo, s.gbuf_albedo_s, s.gbuf_albedo_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.gbuf_normal = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.gbuf_normal, s.gbuf_normal_s, s.gbuf_normal_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.depth_reverse_z = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.depth, s.depth_s, 0),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.motion_vectors = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.motion, s.motion_s, s.motion_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.shadow_map = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.shadow_map, s.shadow_map_s, 0),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.shadow_map_far = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.shadow_map_far, s.shadow_map_far_s, 0),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.vsm_pool = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.vsm_pool, s.vsm_pool_s, s.vsm_pool_u),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    ));
    bb.shadow_mask = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.shadow_mask, s.shadow_mask_s, s.shadow_mask_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.sky_transmittance = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(
            &t.sky_transmittance,
            s.sky_transmittance_s,
            s.sky_transmittance_u,
        ),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.sky_multiscatter = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(
            &t.sky_multiscatter,
            s.sky_multiscatter_s,
            s.sky_multiscatter_u,
        ),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.sky_view = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.sky_view, s.sky_view_s, s.sky_view_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.sky_aerial = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.sky_aerial, s.sky_aerial_s, s.sky_aerial_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.sky_prefilter = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.sky_prefilter, s.sky_prefilter_s, s.sky_prefilter_u),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    ));
    bb.gtao_raw = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.gtao_raw, s.gtao_raw_s, s.gtao_raw_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.gtao_filtered = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.gtao_filtered, s.gtao_filtered_s, s.gtao_filtered_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.raw_direct = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.raw_direct, s.raw_direct_s, s.raw_direct_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.raw_indirect = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.raw_indirect, s.raw_indirect_s, s.raw_indirect_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.resolved_lighting = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.resolved_lighting, s.resolved_s, s.resolved_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.vol_fog_raw = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.vol_fog_raw, s.vol_fog_raw_s, s.vol_fog_raw_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.vol_fog_integrated = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(
            &t.vol_fog_integrated,
            s.vol_fog_integrated_s,
            s.vol_fog_integrated_u,
        ),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.hdr_color = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.hdr_color, s.hdr_s, s.hdr_u),
        vk::ImageLayout::UNDEFINED,
    ));
    for lvl in 0..6usize {
        bb.bloom_mips[lvl] = Some(rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &t.bloom_mips[lvl],
                s.bloom_s[lvl],
                s.bloom_u[lvl],
            ),
            vk::ImageLayout::UNDEFINED,
        ));
    }
    bb.taa_history_prev = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.taa_history[ping], s.taa_s[ping], s.taa_u[ping]),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    ));
    bb.taa_history_next = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.taa_history[pong], s.taa_s[pong], s.taa_u[pong]),
        vk::ImageLayout::UNDEFINED,
    ));
    let ldr_id = rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.ldr_output, s.ldr_s, s.ldr_u),
        vk::ImageLayout::UNDEFINED,
    );
    bb.ldr_output = Some(ldr_id);

    // 5. Build passes across all independent modular crates (parallel Secondary CmdBuf recording!)
    let env = ModuleBuildEnv {
        snapshot,
        config,
        gpu_scene,
        workers,
        cmd_pools,
        frame_slot,
    };
    pipeline.build_frame_graph(&env, &mut rdg, &mut bb)?;

    // Ensure TAA next history transitions cleanly to SHADER_READ_ONLY_OPTIMAL for next frame
    if let Some(hist_next) = bb.taa_history_next {
        rdg.add_pass(
            "TransitionTaaHistoryForNextFrame",
            vec![(hist_next, RdgUsage::ShaderSampledRead)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [0, 0, 0],
            },
            false,
        );
    }

    // Copy `GpuOnly` VRAM feedback + Cluster DAG counters (128B + 256B) to host-visible readback
    // mirrors ONCE per frame (zero PCIe atomic stalls during rendering, zero-stall `N - 2` readback!)
    {
        let fb = &gpu_scene.frame_bufs[frame_slot];
        rdg.add_pass(
            "TelemetryCopyBarrier",
            vec![],
            RdgPassKind::BufferBarrier {
                barriers: vec![
                    engine_rhi_vulkan::BufferBarrierDesc {
                        buffer: fb.feedback_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER
                            | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COPY,
                        dst_access: vk::AccessFlags2::TRANSFER_READ,
                    },
                    engine_rhi_vulkan::BufferBarrierDesc {
                        buffer: fb.cluster_args_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COPY,
                        dst_access: vk::AccessFlags2::TRANSFER_READ,
                    },
                    engine_rhi_vulkan::BufferBarrierDesc {
                        buffer: fb.svt_feedback_compact_buf.handle,
                        offset: 0,
                        size: vk::WHOLE_SIZE,
                        src_stage: vk::PipelineStageFlags2::COMPUTE_SHADER,
                        src_access: vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        dst_stage: vk::PipelineStageFlags2::COPY,
                        dst_access: vk::AccessFlags2::TRANSFER_READ,
                    },
                ],
            },
            true,
        );
        rdg.add_pass(
            "CopyGpuFeedbackToHost",
            vec![],
            RdgPassKind::CopyBuffer {
                src: fb.feedback_buf.handle,
                dst: fb.feedback_readback_buf.handle,
                size: 128,
            },
            true,
        );
        rdg.add_pass(
            "CopyClusterArgsToHost",
            vec![],
            RdgPassKind::CopyBuffer {
                src: fb.cluster_args_buf.handle,
                dst: fb.cluster_args_readback_buf.handle,
                size: 576,
            },
            true,
        );
        rdg.add_pass(
            "CopySvtFeedbackCompactToHost",
            vec![],
            RdgPassKind::CopyBuffer {
                src: fb.svt_feedback_compact_buf.handle,
                dst: fb.svt_feedback_compact_readback_buf.handle,
                size: 257 * 4,
            },
            true,
        );
    }

    rdg.mark_external_output(ldr_id);
    if readback_rgba {
        rdg.add_pass(
            "ReadbackLdrToHost",
            vec![(ldr_id, RdgUsage::TransferSrc)],
            RdgPassKind::CopyImageToBuffer {
                src_image: ldr_id,
                dst_buffer: t.readback_rgba8.handle,
            },
            true,
        );
    } else if has_swapchain {
        rdg.add_pass(
            "PreparePresentBlit",
            vec![(ldr_id, RdgUsage::TransferSrc)],
            RdgPassKind::Compute {
                pipeline: vk::Pipeline::null(),
                push_constants: vec![],
                groups: [0, 0, 0],
            },
            true,
        );
    }

    // 6. Compile RDG (Dead-Pass Culling + Synchronization2 Barrier synthesis)
    let (mut packet, rdg_report) = rdg.compile(snapshot.frame_index, transfer_copies, None);
    packet.image_copies = image_copies;
    if has_swapchain {
        packet.present_blit_src = Some((
            t.ldr_output.handle,
            vk::Extent2D {
                width: t.width,
                height: t.height,
            },
        ));
    }
    // Replace the dummy 0-group transition compute pass with BarrierOnly
    for p in &mut packet.passes {
        if let engine_rhi_vulkan::CompiledPassSubmit::ComputeDispatch {
            name,
            barriers,
            groups,
            ..
        } = p
            && *groups == [0, 0, 0]
        {
            *p = engine_rhi_vulkan::CompiledPassSubmit::BarrierOnly {
                name,
                barriers: std::mem::take(barriers),
            };
        }
    }

    let rt_ms = t0.elapsed().as_secs_f32() * 1000.0;

    // 7. Dispatch compiled RhiFramePacket to dedicated RHI Thread:
    //    - Pipelined interactive/benchmark mode (`!readback_rgba`): async submit (zero GPU stall!)
    //    - Deterministic readback mode (`readback_rgba`): synchronous GPU completion for exact RGBA8
    let (rhi_stats, rgba) = if readback_rgba {
        let stats = rhi.submit_and_wait(packet)?;
        slot_in_flight_tl[frame_slot] = 0;
        let bytes = gpu_scene.targets.readback_rgba8.read_mapped()?.to_vec();
        (stats, Some(bytes))
    } else {
        let target_tl = rhi.submit_async(packet)?;
        slot_in_flight_tl[frame_slot] = target_tl;
        (rhi.latest_stats(), None)
    };

    Ok((
        RenderThreadMetrics {
            rt_ms,
            gpu_wait_ms,
            rhi: rhi_stats,
            rdg: rdg_report,
            gpu_stream: vstreamer.stats,
            width: gpu_scene.targets.width,
            height: gpu_scene.targets.height,
            triangles_drawn: gpu_scene.total_triangles_drawn,
            skeletal_foliage_entities: gpu_scene.active_skeletal_foliage_count,
            voxel_foliage_entities: gpu_scene.active_voxel_foliage_count,
        },
        rgba,
    ))
}
