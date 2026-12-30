mod worker;

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_assets::AssetRegistry;
use engine_jobs::WorkerPool;
use engine_render_core::snapshot::SnapshotBuffers;
use engine_render_core::{
    GpuStreamStats, RdgCompileReport, RenderConfig, RenderSnapshot, RenderSystemGraph,
};
use engine_rhi_vulkan::{GpuProfiler, RhiStats, VulkanDevice, VulkanSwapchain};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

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

struct RenderFrameMsg {
    snapshot: RenderSnapshot,
    config: RenderConfig,
    readback_rgba: bool,
}

enum RtMsg {
    RenderFrame(Box<RenderFrameMsg>),
    Flush {
        done: Sender<Result<()>>,
    },
    ShutdownTakeSwapchain {
        done: Sender<Result<Option<VulkanSwapchain>>>,
    },
    Shutdown,
}

pub(crate) struct RenderThreadInit<'a> {
    pub device: Arc<VulkanDevice>,
    pub assets: Arc<AssetRegistry>,
    pub workers: Arc<WorkerPool>,
    pub cfg: &'a crate::EngineConfig,
    pub pipeline: RenderSystemGraph,
    pub swapchain: Option<VulkanSwapchain>,
    pub io: engine_jobs::io::IoPool,
    pub reconstruction: engine_render_core::reconstruction::Reconstruction,
}

fn pack_extent(extent: [u32; 2]) -> u64 {
    (u64::from(extent[0]) << 32) | u64::from(extent[1])
}

fn unpack_extent(packed: u64) -> [u32; 2] {
    [(packed >> 32) as u32, packed as u32]
}

/// Dedicated Render Thread owning `GpuSceneCache`, `RenderSystemGraph`, `GpuTransferStaging`,
/// `WorkerCommandPools`, and dispatching compiled `RhiFramePacket`s asynchronously to `RhiThread`
/// so CPU (Game Thread + Render Thread) prepares Frame N+1 / N while the GPU executes Frame N-1!
pub struct RenderThread {
    pub gpu_profiler: GpuProfiler,
    tx: Sender<RtMsg>,
    /// 1-frame overlapped GT -> RT pipeline reply channel (bounded backpressure without GPU stall).
    replies: Receiver<FrameReply>,
    retired: SnapshotBuffers,
    in_flight: Option<u64>,
    last_metrics: RenderThreadMetrics,
    /// Wait-free coalesced swapchain extent `(width << 32) | height` so drag-resizing never blocks!
    desired_extent: Arc<AtomicU64>,
    /// Monotonic shader/pipeline hot-reload epoch polled by `RenderWorker`.
    reload_epoch: Arc<AtomicU64>,
    pub device_name: String,
    device: Arc<VulkanDevice>,
    join: Option<JoinHandle<()>>,
}

impl RenderThread {
    pub(crate) fn spawn(init: RenderThreadInit<'_>) -> Result<Self> {
        let RenderThreadInit {
            device,
            assets,
            workers,
            cfg,
            pipeline,
            swapchain,
            io,
            reconstruction,
        } = init;
        let initial_extent = [cfg.width, cfg.height];
        let device_name = device.device_name.clone();
        let render_device = Arc::clone(&device);
        let desired_extent = Arc::new(AtomicU64::new(pack_extent(initial_extent)));
        let reload_epoch = Arc::new(AtomicU64::new(0));
        let (tx, rx) = bounded::<RtMsg>(1);
        let (reply, replies) = bounded::<FrameReply>(1);
        let (init_tx, init_rx) = bounded::<Result<GpuProfiler>>(1);

        let worker_init = worker::WorkerInit {
            device,
            assets,
            workers,
            pipeline,
            swapchain,
            io,
            reconstruction,
            dag_cache_dir: cfg.dag_cache_dir.clone(),
            ray_backend: cfg.render.ray_backend,
            initial_extent,
            desired_extent: Arc::clone(&desired_extent),
            reload_epoch: Arc::clone(&reload_epoch),
        };

        let join = thread::Builder::new()
            .name("engine-render-thread".into())
            .spawn(move || worker::run(worker_init, init_tx, rx, reply))?;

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
        self.desired_extent
            .store(pack_extent(extent), Ordering::Release);
    }

    /// Schedule an asynchronous, GPU-timeline-safe pipeline & feature-storage hot-reload on RT.
    pub fn request_shader_reload(&self) {
        self.reload_epoch.fetch_add(1, Ordering::Release);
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
        self.tx.send(RtMsg::RenderFrame(Box::new(RenderFrameMsg {
            snapshot,
            config,
            readback_rgba,
        })))?;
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
        let entered = if delivered {
            std::mem::take(&mut self.last_metrics.resident_static_entered)
        } else {
            Vec::new()
        };
        let exited = if delivered {
            std::mem::take(&mut self.last_metrics.resident_static_exited)
        } else {
            Vec::new()
        };
        let mut out = self.last_metrics.clone();
        out.resident_static_entered = entered;
        out.resident_static_exited = exited;
        out.fresh_delivery = delivered;
        Ok((out, pixels))
    }

    /// Do not wait for an in-flight snapshot. A pipelined frame reuses N-2.
    pub(crate) fn take_buffers(&mut self) -> SnapshotBuffers {
        std::mem::take(&mut self.retired)
    }

    /// Returns `Ok(None)` when no frame was in flight, or `Ok(Some(pixels))` when a fresh reply arrived.
    pub(crate) fn collect_pending(&mut self) -> Result<Option<Option<Vec<u8>>>> {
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
