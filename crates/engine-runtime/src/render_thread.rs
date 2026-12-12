use anyhow::Result;
use ash::vk;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_assets::AssetRegistry;
use engine_jobs::WorkerPool;
use engine_render_core::snapshot::SnapshotBuffers;
use engine_render_core::{
    FrameRenderTargets, GpuSceneCache, GpuStreamStats, GpuTransferStaging, ModularRenderPipeline,
    RdgBufferUsage, RdgBuilder, RdgCompileReport, RdgImageAccess, RdgPassKind, RdgQueue, RdgUsage,
    RenderBlackboard, RenderConfig, RenderSnapshot, cluster_args, modules::ModuleBuildEnv,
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

type FrameOutput = (RenderThreadMetrics, Option<Vec<u8>>);
type FrameReply = Result<(FrameOutput, SnapshotBuffers)>;

// The bounded queue owns its slots for the lifetime of the thread. Inline the
// snapshot to avoid a per-frame Box allocation on the game thread.
#[allow(clippy::large_enum_variant)]
enum RtMsg {
    RenderFrame {
        snapshot: RenderSnapshot,
        config: RenderConfig,
        readback_rgba: bool,
    },
    Flush {
        done: Sender<Result<()>>,
    },
    Shutdown,
}

/// Dedicated Render Thread owning `GpuSceneCache`, `ModularRenderPipeline`, `GpuTransferStaging`,
/// `WorkerCommandPools`, and dispatching compiled `RhiFramePacket`s asynchronously to `RhiThread`
/// so CPU (Game Thread + Render Thread) prepares Frame N+1 / N while the GPU executes Frame N-1!
pub struct RenderThread {
    pub gpu_profiler: engine_rhi_vulkan::GpuProfiler,
    tx: Sender<RtMsg>,
    /// 1-frame overlapped GT -> RT pipeline reply channel (bounded backpressure without GPU stall).
    replies: Receiver<FrameReply>,
    retired: SnapshotBuffers,
    in_flight: bool,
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
        [width, height]: [u32; 2],
        make_pipeline: fn() -> ModularRenderPipeline,
        swapchain: Option<VulkanSwapchain>,
        dag_cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let device_name = device.device_name.clone();
        let has_swapchain = swapchain.is_some();
        let desired_extent = Arc::new(std::sync::atomic::AtomicU64::new(
            ((width as u64) << 32) | (height as u64),
        ));
        let ext_clone = Arc::clone(&desired_extent);
        let (tx, rx) = bounded::<RtMsg>(1);
        let (reply, replies) = bounded::<FrameReply>(1);
        let (init_tx, init_rx) = bounded::<Result<engine_rhi_vulkan::GpuProfiler>>(1);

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
                        Arc::clone(&deletions),
                        width,
                        height,
                        dag_cache_dir,
                    )?;
                    let transfer = GpuTransferStaging::new(Arc::clone(&device))?;
                    let rhi = RhiThread::spawn(
                        Arc::clone(&device),
                        Arc::clone(&bindless),
                        Arc::clone(&deletions),
                        swapchain,
                    )?;
                    let pipeline = make_pipeline();
                    Ok((cmd_pools, gpu_scene, transfer, rhi, pipeline))
                })();

                let (cmd_pools, mut gpu_scene, mut transfer, rhi, pipeline) = match init {
                    Ok(v) => {
                        let _ = init_tx.send(Ok(v.3.gpu_profiler.clone()));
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
                        RtMsg::RenderFrame {
                            snapshot,
                            config,
                            readback_rgba,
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
                                &mut transfer,
                                &rhi,
                                &pipeline,
                                &mut slot_in_flight_tl,
                                &snapshot,
                                &config,
                                readback_rgba,
                                has_swapchain,
                            );
                            // All CPU reads have ended. The RHI packet owns its upload data.
                            let _ = reply.send(res.map(|out| (out, snapshot.into_buffers())));
                        }
                    }
                }
                let _ = rhi.flush();
                let _ = device.wait_idle();
            })?;

        let gpu_profiler = init_rx.recv()??;
        Ok(Self {
            gpu_profiler,
            tx,
            replies,
            in_flight: false,
            last_metrics: RenderThreadMetrics::default(),
            retired: SnapshotBuffers::default(),
            desired_extent,
            device_name,
            join: Some(join),
        })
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
        readback_rgba: bool,
    ) -> Result<FrameOutput> {
        self.collect_pending()?;
        self.tx.send(RtMsg::RenderFrame {
            snapshot,
            config,
            readback_rgba,
        })?;
        self.in_flight = true;
        let pixels = if readback_rgba {
            self.collect_pending()?
        } else {
            None
        };
        Ok((self.last_metrics.clone(), pixels))
    }

    /// Do not wait for an in-flight snapshot. A pipelined frame reuses N-2.
    pub(crate) fn take_buffers(&mut self) -> SnapshotBuffers {
        std::mem::take(&mut self.retired)
    }

    fn collect_pending(&mut self) -> Result<Option<Vec<u8>>> {
        if !std::mem::take(&mut self.in_flight) {
            return Ok(None);
        }
        let ((metrics, pixels), retired) = self.replies.recv()??;
        self.retired = retired;
        self.last_metrics = metrics;
        Ok(pixels)
    }

    pub fn flush(&mut self) -> Result<()> {
        self.collect_pending()?;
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
        lighting_algorithms: vec![
            Box::new(PhysicalLightingAlgorithm),
            Box::new(render_lighting::Gi12),
        ],
        denoiser: Box::new(RelaxAtrousDenoiser),
        effect_modules: vec![
            Box::new(AerialSkyEffectsModule),
            Box::new(render_effects::WorldScatter),
            Box::new(render_effects::ParticleSystem),
        ],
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
    transfer: &mut GpuTransferStaging,
    rhi: &RhiThread,
    pipeline: &ModularRenderPipeline,
    slot_in_flight_tl: &mut [u64; MAX_FRAMES_IN_FLIGHT],
    snapshot: &RenderSnapshot,
    config: &RenderConfig,
    readback_rgba: bool,
    has_swapchain: bool,
) -> Result<FrameOutput> {
    let frame_slot = (snapshot.frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
    workers.set_frame_index(snapshot.frame_index);

    // 0. Wait ONLY for THIS frame slot's previous GPU execution (Frame N - MAX_FRAMES_IN_FLIGHT),
    //    NEVER waiting for Frame N - 1 currently executing on the GPU!
    let t_wait = Instant::now();
    if slot_in_flight_tl[frame_slot] > 0 {
        rhi.wait_frame(slot_in_flight_tl[frame_slot])?;
    }
    let gpu_wait_ms = t_wait.elapsed().as_secs_f32() * 1000.0;

    let t0 = Instant::now();

    // 1. Upload frame Camera / VSM Clipmap / Instances / 64B Lights / Skin Matrices / Atmosphere / WorldSurface
    //    AND collect zero-stall retired `N - 2` GPU->CPU feedback (Hi-Z, VSM, SVT, DAG)!
    let ray_shadows = config.use_ray_scene(
        device.mega.is_some(),
        pipeline
            .shadow_algorithms
            .iter()
            .any(|s| s.uses_ray_scene()),
    )?;
    gpu_scene.prepare_frame(
        frame_slot,
        snapshot,
        assets,
        config.taa_blend,
        config.denoise_mode as u32,
        config.atmosphere,
        config.world_surface,
        config.page_budgets,
        config.enable_shadows && !ray_shadows,
    )?;

    // 2. Reclaim completed DMA staging + drain GPUScene tables, Skins & Real Compressed BC7/BC5 SVT!
    let completed_tl = device.completed_graphics_timeline()?;
    let cur_tl = device
        .graphics_timeline_value
        .load(std::sync::atomic::Ordering::Relaxed)
        + 1;
    transfer.reclaim(completed_tl);
    let mut transfer_copies =
        gpu_scene.drain_gpu_scene_transfers(frame_slot, &mut transfer.staging, cur_tl)?;
    let (vt_buf_copies, image_copies) = gpu_scene.vt.tick_svt_feedback_and_uploads(
        &gpu_scene.last_svt_requests,
        &mut transfer.staging,
        cur_tl,
        completed_tl,
        config.page_budgets,
    )?;
    transfer_copies.extend(vt_buf_copies);
    let geom_buf_copies = gpu_scene.geom_streaming.tick_streaming_and_uploads(
        &gpu_scene.last_geom_feedback_requests,
        &gpu_scene.last_geom_page_used_bits,
        &mut transfer.staging,
        cur_tl,
        completed_tl,
        config.page_budgets,
    )?;
    transfer_copies.extend(geom_buf_copies);
    gpu_scene.publish_geometry_revisions(frame_slot)?;

    let gpu_fb = gpu_scene.last_gpu_feedback;
    let ca = gpu_scene.last_cluster_args;
    let st = &mut transfer.stats;
    st.svt_tiles_resident = gpu_scene.vt.stats.tiles_resident;
    st.svt_tiles_capacity = gpu_scene.vt.stats.tiles_capacity;
    st.svt_tiles_uploaded_this_frame = gpu_scene.vt.stats.tiles_uploaded_this_frame;
    st.svt_cache_hits = gpu_scene.vt.stats.cache_hits;
    st.svt_feedback_probe_failures = gpu_scene.svt_feedback_probe_failures;
    st.svt_feedback_requests = gpu_scene.vt.stats.feedback_unique_requests;
    st.svt_residency_mip_bias = gpu_scene.vt.stats.residency_mip_bias;
    st.frustum_visible = gpu_fb.frustum_visible();
    st.hiz_culled_pass1 = gpu_fb.hiz_culled_pass1();
    st.hiz_recovered_pass2 = gpu_fb.hiz_recovered_pass2();
    st.vsm_pages_requested = gpu_fb.vsm_requested();
    st.vsm_cache_hits = gpu_fb.vsm_cache_hits();
    st.vsm_dirty_updates = gpu_fb.vsm_dirty_updates();
    st.vsm_pool_used = gpu_fb.vsm_pool_used();
    st.mesh_shader_active = device.supports_mesh_shader;
    st.dag_assets_baked = gpu_scene.dag_assets_baked;
    st.dag_cache_hits = gpu_scene.dag_cache_hits;
    st.dag_cache_misses = gpu_scene.dag_cache_misses;
    st.dag_instances_active = gpu_scene.active_dag_instance_count;
    st.bvh_nodes_visited = ca[cluster_args::STAT_BVH_NODES_VISITED];
    st.dag_groups_selected = ca[cluster_args::STAT_GROUPS_SELECTED];
    st.tri_clusters_pass1 = ca[cluster_args::STAT_TRI_CLUSTERS_P1];
    st.tri_clusters_hiz_culled = ca[cluster_args::STAT_CLUSTERS_HIZ_CULLED];
    st.tri_clusters_recovered = ca[cluster_args::STAT_CLUSTERS_RECOVERED];
    st.soft_tri_clusters_rendered = ca[cluster_args::STAT_SW_TRI_CLUSTERS];
    st.bvh_nodes_hiz_culled = ca[cluster_args::STAT_BVH_HIZ_CULLED];
    st.gpu_scene_dirty_patches = gpu_scene.dirty_patch_count;
    st.voxel_bricks_rendered = ca[cluster_args::STAT_HW_BRICKS];
    st.soft_bricks_rendered = ca[cluster_args::STAT_SW_BRICKS];
    st.voxel_clusters_visible = ca[cluster_args::STAT_VOXEL_CLUSTERS];
    st.root_early_term_clusters = ca[cluster_args::STAT_ROOT_EARLY_TERM_CLUSTERS];
    st.sw_bricks_early_z_rejected = ca[cluster_args::STAT_SW_BRICK_EARLY_Z_REJ];
    st.sw_bricks_traced_pixels = ca[cluster_args::STAT_SW_BRICK_TRACED_PX];
    st.effective_cluster_tris_main = ca[cluster_args::STAT_MAIN_TRIS];
    st.effective_cluster_tris_shadow = ca[cluster_args::STAT_SHADOW_TRIS];
    st.shadow_near_clusters = ca[cluster_args::STAT_SHADOW_NEAR_CLUSTERS];
    st.shadow_far_clusters = ca[cluster_args::STAT_SHADOW_FAR_CLUSTERS];
    st.shadow_bricks = ca[cluster_args::STAT_SHADOW_BRICKS];
    st.shadow_jobs = gpu_fb.shadow_jobs();
    if gpu_fb.raw[14] != 0 && !st.shadow_retried {
        eprintln!(
            "Shadow budget exceeded, retrying with root geometry. Demand {:?}",
            st.shadow_jobs
        );
    }
    st.shadow_retried = gpu_fb.raw[14] != 0;
    let final_jobs = [
        cluster_args::SHADOW_NEAR_BRICK,
        cluster_args::SHADOW_FAR_BRICK,
        cluster_args::SHADOW_NEAR_TRI,
        cluster_args::SHADOW_FAR_TRI,
    ]
    .map(|base| ca[base as usize + 3]);
    let dropped = std::array::from_fn(|i| {
        if gpu_fb.raw[17] & (1 << (i % 2)) != 0 {
            final_jobs[i]
        } else {
            0
        }
    });
    if dropped != [0; 4] && st.shadow_jobs_dropped == [0; 4] {
        eprintln!("Shadow root cut exceeded capacity, skipped incomplete views {dropped:?}");
    }
    st.shadow_jobs_dropped = dropped;
    st.vis64_deferred_material_active = true;
    st.material_pixels_binned = ca[cluster_args::STAT_SHADED_PIXELS];
    let mb = cluster_args::STAT_MAT_BIN_PIXELS_BASE;
    st.material_bin_pixels = [
        ca[mb],
        ca[mb + 1],
        ca[mb + 2],
        ca[mb + 3],
        ca[mb + 4],
        ca[mb + 5],
    ];
    st.virtual_textures_registered = gpu_scene.vt.len() as u32;
    let gs = gpu_scene.geom_streaming.stats;
    st.geom_root_pages_resident = gs.root_pages_resident;
    st.geom_root_pages_capacity = gs.root_pages_capacity;
    st.geom_stream_pages_resident = gs.stream_pages_resident;
    st.geom_stream_pages_capacity = gs.stream_pages_capacity;
    st.geom_pages_uploaded_this_frame = gs.pages_uploaded_this_frame;
    st.geom_pages_evicted_this_frame = gs.pages_evicted_this_frame;
    st.geom_total_pages_streamed = gs.total_pages_streamed_in;
    st.geom_total_pages_evicted = gs.total_pages_evicted;
    st.geom_feedback_requests = gs.feedback_requests;
    st.geom_shadow_requests = gs.shadow_requests;
    st.geom_shadow_installs = gs.shadow_installs;
    st.geom_feedback_probe_failures = gpu_scene.geom_feedback_probe_failures;
    st.geom_active_used_pages = gs.active_used_pages;
    st.geom_io_pending = gs.io_pending;
    st.geom_total_streamable_bytes = gs.total_streamable_bytes;
    st.geom_resident_vram_bytes = gs.resident_vram_bytes;
    st.assembly_instances_active = gpu_scene.active_assembly_instance_count;
    st.assembly_parts_shared = gpu_scene.assembly_parts_used();

    // 3. Reset per-worker Vulkan CommandPools for this frame slot (lock-free)
    cmd_pools.reset_frame_slot(frame_slot)?;

    // 4. Register all RenderTargets onto UE 5.7-Grade RDG & RenderBlackboard
    let mut rdg = RdgBuilder::new();
    gpu_scene.rays.tlas = 0;
    if ray_shadows {
        gpu_scene.rays.prepare(
            &gpu_scene.device,
            &mut rdg,
            snapshot,
            assets,
            gpu_scene.dag_cache_dir.as_deref(),
            (
                gpu_scene.pipelines.ray_skin,
                gpu_scene.frame_bufs[frame_slot]
                    .skins_gpu_buf
                    .device_address,
            ),
        )?;
    }
    rdg.set_async_compute_enabled(gpu_scene.device.queues.has_dedicated_compute);
    rdg.set_transient_saved_bytes(gpu_scene.targets.transient_vram_saved_bytes);
    let mut bb = RenderBlackboard::default();
    let t = &gpu_scene.targets;
    let s = &t.slots;
    let ar = &t.alias_regions;
    let ping = (snapshot.frame_index as usize) % 2;
    let pong = 1 - ping;

    // Transient-Aliased Heap A (`gbuf_albedo | hdr_color | ldr_output`)
    bb.gbuf_albedo = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.gbuf_albedo, s.gbuf_albedo_s, s.gbuf_albedo_u),
        vk::ImageLayout::UNDEFINED,
        ar.gbuf_albedo,
    ));
    bb.gbuf_normal = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.gbuf_normal, s.gbuf_normal_s, s.gbuf_normal_u),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.depth_reverse_z = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.depth, u32::MAX, 0),
        vk::ImageLayout::UNDEFINED,
    ));
    bb.motion_vectors = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.motion, s.motion_s, s.motion_u),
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
    // Transient-Aliased Heap C (`[shadow_mask, gtao_raw, gtao_filtered] | resolved_lighting`)
    bb.shadow_mask = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.shadow_mask, s.shadow_mask_s, s.shadow_mask_u),
        vk::ImageLayout::UNDEFINED,
        ar.shadow_mask,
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
    bb.gtao_raw = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.gtao_raw, s.gtao_raw_s, s.gtao_raw_u),
        vk::ImageLayout::UNDEFINED,
        ar.gtao_raw,
    ));
    bb.gtao_filtered = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.gtao_filtered, s.gtao_filtered_s, s.gtao_filtered_u),
        vk::ImageLayout::UNDEFINED,
        ar.gtao_filtered,
    ));
    // Transient-Aliased Heap B (`raw_direct | vol_fog_raw | bloom_pyramid`)
    bb.raw_direct = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.raw_direct, s.raw_direct_s, s.raw_direct_u),
        vk::ImageLayout::UNDEFINED,
        ar.raw_direct,
    ));
    // Transient-Aliased Heap D (`raw_indirect | vol_fog_integrated`)
    bb.raw_indirect = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.raw_indirect, s.raw_indirect_s, s.raw_indirect_u),
        vk::ImageLayout::UNDEFINED,
        ar.raw_indirect,
    ));
    bb.resolved_lighting = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.resolved_lighting, s.resolved_s, s.resolved_u),
        vk::ImageLayout::UNDEFINED,
        ar.resolved_lighting,
    ));
    bb.vol_fog_raw = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.vol_fog_raw, s.vol_fog_raw_s, s.vol_fog_raw_u),
        vk::ImageLayout::UNDEFINED,
        ar.vol_fog_raw,
    ));
    bb.vol_fog_integrated = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(
            &t.vol_fog_integrated,
            s.vol_fog_integrated_s,
            s.vol_fog_integrated_u,
        ),
        vk::ImageLayout::UNDEFINED,
        ar.vol_fog_integrated,
    ));
    bb.hdr_color = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.hdr_color, s.hdr_s, s.hdr_u),
        vk::ImageLayout::UNDEFINED,
        ar.hdr_color,
    ));
    // Single 6-Mip Bloom Pyramid tracked per-mip by RDG & aliased on Heap B!
    bb.bloom_pyramid = Some(rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.bloom_pyramid, s.bloom_s[0], s.bloom_u[0]),
        vk::ImageLayout::UNDEFINED,
        ar.bloom_pyramid,
    ));
    bb.bloom_mip_slots_s = s.bloom_s;
    bb.bloom_mip_slots_u = s.bloom_u;
    bb.taa_history_prev = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.taa_history[ping], s.taa_s[ping], s.taa_u[ping]),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    ));
    bb.taa_history_next = Some(rdg.register_image(
        FrameRenderTargets::as_rdg_resource(&t.taa_history[pong], s.taa_s[pong], s.taa_u[pong]),
        vk::ImageLayout::UNDEFINED,
    ));
    let ldr_id = rdg.register_aliased_image(
        FrameRenderTargets::as_rdg_resource(&t.ldr_output, s.ldr_s, s.ldr_u),
        vk::ImageLayout::UNDEFINED,
        ar.ldr_output,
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

    // Native RDG External Final Usage: transition TAA next history to SHADER_READ_ONLY_OPTIMAL
    // for next frame (replaces dummy 0-group compute pass!)
    if let Some(hist_next) = bb.taa_history_next {
        rdg.mark_external_output_with_usage(hist_next, RdgUsage::ShaderSampledRead);
    }

    // Copy `GpuOnly` VRAM feedback + Cluster DAG counters (128B + 576B + 1028B) to host-visible
    // readback mirrors ONCE per frame via first-class RDG buffer tracking (zero manual barrier!)
    {
        let fb = &gpu_scene.frame_bufs[frame_slot];
        let fb_buf = rdg.track_buffer(fb.feedback_buf.handle);
        let fb_rb_buf = rdg.track_buffer(fb.feedback_readback_buf.handle);
        let ca_buf = rdg.track_buffer(fb.cluster_args_buf.handle);
        let ca_rb_buf = rdg.track_buffer(fb.cluster_args_readback_buf.handle);
        let svt_buf = rdg.track_buffer(fb.svt_feedback_buf.handle);
        let svt_rb_buf = rdg.track_buffer(fb.svt_feedback_readback_buf.handle);
        let gfb_buf = rdg.track_buffer(fb.geom_feedback_buf.handle);
        let gfb_rb_buf = rdg.track_buffer(fb.geom_feedback_readback_buf.handle);
        let gub_buf = rdg.track_buffer(fb.geom_page_used_bits_buf.handle);
        let gub_rb_buf = rdg.track_buffer(fb.geom_page_used_bits_readback_buf.handle);

        rdg.add_pass_full(
            "CopyGpuFeedbackToHost",
            RdgQueue::Graphics,
            vec![],
            vec![
                (fb_buf, RdgBufferUsage::TransferSrc),
                (fb_rb_buf, RdgBufferUsage::TransferDst),
            ],
            RdgPassKind::CopyBuffer {
                src: fb.feedback_buf.handle,
                dst: fb.feedback_readback_buf.handle,
                size: 128,
            },
            false,
        );
        rdg.add_pass_full(
            "CopyClusterArgsToHost",
            RdgQueue::Graphics,
            vec![],
            vec![
                (ca_buf, RdgBufferUsage::TransferSrc),
                (ca_rb_buf, RdgBufferUsage::TransferDst),
            ],
            RdgPassKind::CopyBuffer {
                src: fb.cluster_args_buf.handle,
                dst: fb.cluster_args_readback_buf.handle,
                size: engine_render_core::cluster_args::BYTE_COUNT as u64,
            },
            false,
        );
        rdg.add_pass_full(
            "CopySvtFeedbackToHost",
            RdgQueue::Graphics,
            vec![],
            vec![
                (svt_buf, RdgBufferUsage::TransferSrc),
                (svt_rb_buf, RdgBufferUsage::TransferDst),
            ],
            RdgPassKind::CopyBuffer {
                src: fb.svt_feedback_buf.handle,
                dst: fb.svt_feedback_readback_buf.handle,
                size: engine_render_core::paging::FEEDBACK_BYTES as u64,
            },
            false,
        );
        rdg.add_pass_full(
            "CopyGeomFeedbackToHost",
            RdgQueue::Graphics,
            vec![],
            vec![
                (gfb_buf, RdgBufferUsage::TransferSrc),
                (gfb_rb_buf, RdgBufferUsage::TransferDst),
            ],
            RdgPassKind::CopyBuffer {
                src: fb.geom_feedback_buf.handle,
                dst: fb.geom_feedback_readback_buf.handle,
                size: engine_render_core::paging::FEEDBACK_BYTES as u64,
            },
            false,
        );
        rdg.add_pass_full(
            "CopyGeomPageUsedBitsToHost",
            RdgQueue::Graphics,
            vec![],
            vec![
                (gub_buf, RdgBufferUsage::TransferSrc),
                (gub_rb_buf, RdgBufferUsage::TransferDst),
            ],
            RdgPassKind::CopyBuffer {
                src: fb.geom_page_used_bits_buf.handle,
                dst: fb.geom_page_used_bits_readback_buf.handle,
                size: (engine_render_core::GeometryStreamingSystem::USED_BITS_WORDS * 4) as u64,
            },
            false,
        );
        rdg.mark_external_buffer_output(fb_rb_buf);
        rdg.mark_external_buffer_output(ca_rb_buf);
        rdg.mark_external_buffer_output(svt_rb_buf);
        rdg.mark_external_buffer_output(gfb_rb_buf);
        rdg.mark_external_buffer_output(gub_rb_buf);
    }

    rdg.mark_external_output(ldr_id);
    if readback_rgba {
        let ldr_rb_buf = rdg.track_buffer(t.readback_rgba8.handle);
        rdg.add_pass_full(
            "ReadbackLdrToHost",
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(ldr_id, RdgUsage::TransferSrc)],
            vec![(ldr_rb_buf, RdgBufferUsage::TransferDst)],
            RdgPassKind::CopyImageToBuffer {
                src_image: ldr_id,
                dst_buffer: t.readback_rgba8.handle,
            },
            false,
        );
        rdg.mark_external_buffer_output(ldr_rb_buf);
    } else if has_swapchain {
        rdg.mark_external_output_with_usage(ldr_id, RdgUsage::TransferSrc);
    }

    // 6. Compile RDG (Dual Image+Buffer Dead-Pass Culling + AsyncCompute Fork/Join + Transient Aliasing
    //    + Per-Mip Synchronization2 + GPU Split Events + Automatic RenderPass Merging!)
    let (mut packet, rdg_report) = rdg.compile(snapshot.frame_index, transfer_copies);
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
            gpu_stream: transfer.stats,
            width: gpu_scene.targets.width,
            height: gpu_scene.targets.height,
            triangles_drawn: gpu_scene.total_triangles_drawn,
            skeletal_foliage_entities: gpu_scene.active_skeletal_foliage_count,
            voxel_foliage_entities: gpu_scene.active_voxel_foliage_count,
        },
        rgba,
    ))
}
