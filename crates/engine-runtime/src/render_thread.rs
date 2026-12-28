use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_assets::AssetRegistry;
use engine_jobs::WorkerPool;
use engine_render_core::snapshot::SnapshotBuffers;
use engine_render_core::{
    GpuSceneCache, GpuStreamStats, GpuTransferStaging, RdgCompileReport, RenderConfig, RenderFrame,
    RenderSnapshot, RenderSystemGraph,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, RhiStats, RhiThread, VulkanDevice,
    VulkanSwapchain, WorkerCommandPools,
};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct RenderThreadMetrics {
    /// Producer of this result. RHI and GPU feedback each have their own stamp.
    pub frame_id: u64,
    /// True iff this metrics snapshot was freshly collected during this `render_frame` call.
    pub fresh_delivery: bool,
    pub rt_ms: f32,
    pub gpu_wait_ms: f32,
    pub rhi: RhiStats,
    pub rdg: Arc<RdgCompileReport>,
    pub gpu_stream: GpuStreamStats,
    pub gpu_memory: engine_render_core::RenderMemoryStats,
    /// Optional, per-pixel reverse-Z depth bits (high 32) and visibility ID (low 32).
    pub visibility: Option<Arc<[u64]>>,
    pub width: u32,
    pub height: u32,
    pub skeletal_foliage_entities: u32,
    /// Incremental GPU-resident static/HLOD page IDs that entered or exited residency this frame,
    /// driving the UE 5.10 5-frame bidirectional HLOD warmup gate without cloning full page lists.
    pub resident_static_entered: Vec<u32>,
    pub resident_static_exited: Vec<u32>,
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
    ShutdownTakeSwapchain {
        done: Sender<Result<Option<VulkanSwapchain>>>,
    },
    Shutdown,
}

/// Dedicated Render Thread owning `GpuSceneCache`, `RenderSystemGraph`, `GpuTransferStaging`,
/// `WorkerCommandPools`, and dispatching compiled `RhiFramePacket`s asynchronously to `RhiThread`
/// so CPU (Game Thread + Render Thread) prepares Frame N+1 / N while the GPU executes Frame N-1!
pub struct RenderThread {
    pub gpu_profiler: engine_rhi_vulkan::GpuProfiler,
    tx: Sender<RtMsg>,
    /// 1-frame overlapped GT -> RT pipeline reply channel (bounded backpressure without GPU stall).
    replies: Receiver<FrameReply>,
    retired: SnapshotBuffers,
    in_flight: Option<u64>,
    last_metrics: RenderThreadMetrics,
    /// Wait-free coalesced swapchain extent `(width << 32) | height` so drag-resizing never blocks!
    desired_extent: Arc<std::sync::atomic::AtomicU64>,
    /// Monotonic shader/pipeline hot-reload epoch polled by `RenderWorker`.
    reload_epoch: Arc<std::sync::atomic::AtomicU64>,
    pub device_name: String,
    device: Arc<VulkanDevice>,
    join: Option<JoinHandle<()>>,
}

impl RenderThread {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        device: Arc<VulkanDevice>,
        assets: Arc<AssetRegistry>,
        workers: Arc<WorkerPool>,
        cfg: &crate::EngineConfig,
        pipeline: RenderSystemGraph,
        swapchain: Option<VulkanSwapchain>,
        io: engine_jobs::io::IoPool,
        reconstruction: engine_render_core::reconstruction::Reconstruction,
    ) -> Result<Self> {
        let (width, height) = (cfg.width, cfg.height);
        let dag_cache_dir = cfg.dag_cache_dir.clone();
        let ray_backend = cfg.render.ray_backend;
        let device_name = device.device_name.clone();
        let render_device = Arc::clone(&device);
        let has_swapchain = swapchain.is_some();
        let desired_extent = Arc::new(std::sync::atomic::AtomicU64::new(
            ((width as u64) << 32) | (height as u64),
        ));
        let ext_clone = Arc::clone(&desired_extent);
        let reload_epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let reload_clone = Arc::clone(&reload_epoch);
        let (tx, rx) = bounded::<RtMsg>(1);
        let (reply, replies) = bounded::<FrameReply>(1);
        let (init_tx, init_rx) = bounded::<Result<engine_rhi_vulkan::GpuProfiler>>(1);

        let join = thread::Builder::new()
            .name("engine-render-thread".into())
            .spawn(move || {
                let init = (|| -> Result<_> {
                    let trace = device.trace.clone();
                    let _scope = trace.startup().span("Startup", "RenderThread");
                    pipeline.validate()?;
                    let transient_plan = pipeline.transient_lifetimes()?;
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
                        reconstruction,
                        dag_cache_dir,
                        &io,
                        Some(&transient_plan),
                        ray_backend,
                    )?;
                    let transfer = GpuTransferStaging::new(Arc::clone(&device))?;
                    let rhi = RhiThread::spawn(
                        Arc::clone(&device),
                        Arc::clone(&bindless),
                        Arc::clone(&deletions),
                        swapchain,
                    )?;
                    Ok((cmd_pools, gpu_scene, transfer, rhi, pipeline, bindless, deletions))
                })();

                let (cmd_pools, gpu_scene, transfer, rhi, pipeline, bindless, deletions) = match init {
                    Ok(v) => {
                        let _ = init_tx.send(Ok(v.3.gpu_profiler.clone()));
                        v
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };

                let mut worker = RenderWorker {
                    assets,
                    workers,
                    cmd_pools,
                    gpu_scene,
                    transfer,
                    rhi,
                    pipeline,
                    slot_in_flight_tl: [0u64; MAX_FRAMES_IN_FLIGHT],
                    submission_seq: 0,
                    has_swapchain,
                    applied_extent: [width, height],
                    applied_reload_epoch: 0,
                };

                let mut take_swapchain_reply = None;
                while let Ok(msg) = rx.recv() {
                    match msg {
                        RtMsg::Shutdown => break,
                        RtMsg::ShutdownTakeSwapchain { done } => {
                            take_swapchain_reply = Some(done);
                            break;
                        }
                        RtMsg::Flush { done } => {
                            let res = worker.rhi.flush();
                            worker.slot_in_flight_tl = [0; MAX_FRAMES_IN_FLIGHT];
                            let _ = done.send(res);
                        }
                        RtMsg::RenderFrame {
                            snapshot,
                            config,
                            readback_rgba,
                        } => {
                            let req_reload =
                                reload_clone.load(std::sync::atomic::Ordering::Acquire);
                            if req_reload > worker.applied_reload_epoch {
                                let retire_tl = device
                                    .graphics_timeline_value
                                    .load(std::sync::atomic::Ordering::Relaxed)
                                    + 1;
                                worker.gpu_scene.reload_pipelines(retire_tl);
                                worker.applied_reload_epoch = req_reload;
                            }
                            let mut resize_res = Ok(());
                            if worker.has_swapchain {
                                let packed = ext_clone.load(std::sync::atomic::Ordering::Acquire);
                                let w = (packed >> 32) as u32;
                                let h = (packed & 0xFFFF_FFFF) as u32;
                                if w > 0 && h > 0 && [w, h] != worker.applied_extent {
                                    // Synchronize RT targets + extent-dependent FeatureStorage +
                                    // native reconstruction ONLY when extent actually changed!
                                    let retire_tl = device
                                        .graphics_timeline_value
                                        .load(std::sync::atomic::Ordering::Relaxed)
                                        + 1;
                                    resize_res = worker
                                        .pipeline
                                        .transient_lifetimes_for(config.rdg.extend_lifetimes)
                                        .and_then(|plan| {
                                            worker
                                                .gpu_scene
                                                .resize_active_viewport(
                                                    [w, h],
                                                    Some(&plan),
                                                    retire_tl,
                                                )
                                                .map(|_| ())
                                        });
                                    if resize_res.is_ok() {
                                        worker.rhi.resize_swapchain([w, h]);
                                        worker.applied_extent = [w, h];
                                    }
                                }
                            }
                            let res = resize_res
                                .and_then(|()| worker.execute_frame(&snapshot, &config, readback_rgba));
                            // All CPU reads have ended. The RHI packet owns its upload data.
                            let _ = reply.send(res.map(|out| (out, snapshot.into_buffers())));
                        }
                    }
                }
                let RenderWorker {
                    rhi,
                    gpu_scene,
                    transfer,
                    cmd_pools,
                    pipeline,
                    ..
                } = worker;
                let sc_res = if take_swapchain_reply.is_some() {
                    rhi.into_swapchain()
                } else {
                    drop(rhi);
                    Ok(None)
                };
                // `rhi_thread_loop` already executed `device.wait_idle()` before joining.
                drop(gpu_scene);
                drop(transfer);
                drop(cmd_pools);
                drop(pipeline);
                deletions.collect(u64::MAX);
                bindless.reclaim_completed(u64::MAX);
                if let Some(done) = take_swapchain_reply {
                    let _ = done.send(sc_res);
                }
            })?;

        let gpu_profiler = init_rx.recv()??;
        Ok(Self {
            gpu_profiler,
            tx,
            replies,
            in_flight: None,
            last_metrics: RenderThreadMetrics::default(),
            retired: SnapshotBuffers::default(),
            desired_extent,
            reload_epoch,
            device_name,
            device: render_device,
            join: Some(join),
        })
    }

    pub fn resize_swapchain(&self, extent: [u32; 2]) {
        let packed = ((extent[0] as u64) << 32) | (extent[1] as u64);
        self.desired_extent
            .store(packed, std::sync::atomic::Ordering::Release);
    }

    /// Schedule an asynchronous, GPU-timeline-safe pipeline & feature-storage hot-reload on RT.
    pub fn request_shader_reload(&self) {
        self.reload_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Release);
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
        let mut delivered = self.collect_pending()?.is_some();
        let frame = snapshot.time.frame_id;
        self.device
            .trace
            .frame(frame)
            .mark("Frame", "DispatchRT", &[]);
        self.tx.send(RtMsg::RenderFrame {
            snapshot,
            config,
            readback_rgba,
        })?;
        self.in_flight = Some(frame);
        // A graph capture needs the matching CPU plan. Keep RHI execution
        // asynchronous and avoid inserting an artificial colour readback.
        let pixels = if readback_rgba || config.capture_graph {
            let collected = self.collect_pending()?;
            delivered |= collected.is_some();
            collected.flatten()
        } else {
            None
        };
        let mut out = self.last_metrics.clone();
        out.fresh_delivery = delivered;
        Ok((out, pixels))
    }

    /// Do not wait for an in-flight snapshot. A pipelined frame reuses N-2.
    pub(crate) fn take_buffers(&mut self) -> SnapshotBuffers {
        std::mem::take(&mut self.retired)
    }

    /// Returns `Ok(None)` when no frame was in flight, or `Ok(Some(pixels))` when a fresh reply arrived.
    fn collect_pending(&mut self) -> Result<Option<Option<Vec<u8>>>> {
        let Some(frame) = self.in_flight.take() else {
            return Ok(None);
        };
        let _reply = self.device.trace.frame(frame).span("Frame", "WaitRTReply");
        let ((mut metrics, pixels), retired) = self.replies.recv()??;
        metrics.fresh_delivery = true;
        self.retired = retired;
        self.last_metrics = metrics;
        Ok(Some(pixels))
    }

    /// One on-demand, consistent allocation inventory. Call after flush for
    /// an idle snapshot, or during rendering to include in-flight resources.
    pub fn allocation_report(&self) -> Result<engine_rhi_vulkan::GpuAllocationReport> {
        self.device.allocation_report()
    }

    /// Most recent result received by the game thread. After flush this
    /// includes the final asynchronous frame, without a colour readback.
    pub fn latest_metrics(&self) -> &RenderThreadMetrics {
        &self.last_metrics
    }

    pub fn flush(&mut self) -> Result<()> {
        self.collect_pending()?;
        let (done_tx, done_rx) = bounded(1);
        self.tx.send(RtMsg::Flush { done: done_tx })?;
        done_rx.recv()?
    }

    /// Underlying Vulkan device handle (used to recycle a live surface across scene switches).
    pub(crate) fn device(&self) -> Arc<VulkanDevice> {
        Arc::clone(&self.device)
    }

    /// Flush, tear down the old scene's GPU resources cleanly, and return the live swapchain.
    pub fn into_swapchain(mut self) -> Result<Option<VulkanSwapchain>> {
        self.collect_pending()?;
        let (done_tx, done_rx) = bounded(1);
        self.tx
            .send(RtMsg::ShutdownTakeSwapchain { done: done_tx })?;
        let sc = done_rx.recv()??;
        if let Some(j) = self.join.take() {
            j.join()
                .map_err(|_| anyhow::anyhow!("render thread panicked during swapchain handoff"))?;
        }
        Ok(sc)
    }
}

impl Drop for RenderThread {
    fn drop(&mut self) {
        if self.join.is_some() {
            let _ = self.flush();
            let _ = self.tx.send(RtMsg::Shutdown);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }
}

struct RenderWorker {
    assets: Arc<AssetRegistry>,
    workers: Arc<WorkerPool>,
    cmd_pools: WorkerCommandPools,
    gpu_scene: GpuSceneCache,
    transfer: GpuTransferStaging,
    rhi: RhiThread,
    pipeline: RenderSystemGraph,
    slot_in_flight_tl: [u64; MAX_FRAMES_IN_FLIGHT],
    /// Monotonic RHI submission counter driving `frame_slot = submission_seq % MAX_FRAMES_IN_FLIGHT`.
    /// Decoupled from `snapshot.time.frame_id` so multi-viewport recording on the same frame never
    /// clashes on `WorkerCommandPools` or host-mapped `frame_bufs`.
    submission_seq: u64,
    has_swapchain: bool,
    applied_extent: [u32; 2],
    applied_reload_epoch: u64,
}

impl RenderWorker {
    fn execute_frame(
        &mut self,
        snapshot: &RenderSnapshot,
        config: &RenderConfig,
        readback_rgba: bool,
    ) -> Result<FrameOutput> {
        let tr = self.workers.trace.frame(snapshot.time.frame_id);
        let _frame = tr.span("Frame", "Render");
        self.workers.set_frame_index(snapshot.time.frame_id);

        // 0. Acquire the next monotonic submission slot and wait ONLY for its previous GPU timeline
        //    (never waiting on the other in-flight slot and never clashing across same-frame viewports).
        let frame_slot = (self.submission_seq as usize) % MAX_FRAMES_IN_FLIGHT;
        self.submission_seq = self.submission_seq.wrapping_add(1);
        let t_wait = Instant::now();
        if self.slot_in_flight_tl[frame_slot] > 0 {
            let _wait = tr.span("Render", "WaitGPUSlot");
            self.rhi.wait_frame(self.slot_in_flight_tl[frame_slot])?;
        }
        let gpu_wait_ms = t_wait.elapsed().as_secs_f32() * 1000.0;

        let t0 = Instant::now();

        let (packet, rdg_report) = self.pipeline.record(RenderFrame {
            snapshot,
            config,
            workers: &self.workers,
            cmd_pools: &self.cmd_pools,
            gpu_scene: &mut self.gpu_scene,
            assets: &self.assets,
            transfer: &mut self.transfer,
            frame_slot,
            readback_rgba,
            has_swapchain: self.has_swapchain,
            gpu_profiler_active: self.rhi.gpu_profiler.is_enabled(),
        })?;
        let rt_ms = t0.elapsed().as_secs_f32() * 1000.0;

        // Dispatch compiled RhiFramePacket to dedicated RHI Thread:
        //    - Pipelined interactive/benchmark mode (`!readback_rgba`): async submit (zero GPU stall!)
        //    - Deterministic readback mode (`readback_rgba`): synchronous GPU completion for exact RGBA8
        let (rhi_stats, rgba) = if readback_rgba {
            let stats = self.rhi.submit_and_wait(packet)?;
            self.slot_in_flight_tl[frame_slot] = 0;
            let bytes = self
                .gpu_scene
                .viewport
                .targets
                .readback_rgba8
                .read_mapped()?
                .to_vec();
            (stats, Some(bytes))
        } else {
            let target_tl = self.rhi.submit_async(packet)?;
            self.slot_in_flight_tl[frame_slot] = target_tl;
            (self.rhi.latest_stats(), None)
        };
        let gpu_scene = &self.gpu_scene;
        let transfer = &self.transfer;

        if tr.enabled() {
            let b = transfer.stats.static_blocks;
            tr.mark(
                "Render",
                "StaticBlocks",
                &[
                    ("pages", b.pages.into()),
                    ("fallback", b.fallback_pages.into()),
                    ("rows", b.rows.into()),
                    ("indexed", b.indexed_rows.into()),
                    ("aggregate", b.aggregated_pages.into()),
                    ("saved", b.merged_rows_saved.into()),
                    ("warm", b.warmed_pages.into()),
                    ("switches", b.switches.into()),
                    ("reused", b.reused_rows.into()),
                    ("patched", b.patched_rows.into()),
                ],
            );
            tr.mark(
                "Render",
                "SampleOrigins",
                &[
                    ("rhi_frame", rhi_stats.frame_index),
                    (
                        "feedback_frame",
                        transfer.stats.feedback_frame_id.unwrap_or(0),
                    ),
                    ("heap_frame", gpu_scene.memory_stats().heaps_frame_id),
                ],
            );
        }
        let visibility = if readback_rgba
            && let Some(buffer) = &gpu_scene.viewport.targets.readback_visibility
        {
                Some(
                    buffer
                        .read_mapped()?
                        .chunks_exact(8)
                        .map(|b| u64::from_ne_bytes(b.try_into().unwrap()))
                        .collect(),
                )
            } else {
                None
            };
        Ok((
            RenderThreadMetrics {
                frame_id: snapshot.time.frame_id,
                fresh_delivery: false,
                visibility,
                rt_ms,
                gpu_wait_ms,
                rhi: rhi_stats,
                rdg: Arc::new(rdg_report),
                gpu_stream: self.transfer.stats,
                gpu_memory: *gpu_scene.memory_stats(),
                width: gpu_scene.viewport.targets.display_extent().width,
                height: gpu_scene.viewport.targets.display_extent().height,
                skeletal_foliage_entities: gpu_scene.world.active_skeletal_foliage_count,
                resident_static_entered: gpu_scene.world.resident_static_entered.clone(),
                resident_static_exited: gpu_scene.world.resident_static_exited.clone(),
            },
            rgba,
        ))
    }
}
