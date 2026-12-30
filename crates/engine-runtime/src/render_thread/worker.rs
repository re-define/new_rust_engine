use super::{FrameOutput, FrameReply, RenderFrameMsg, RenderThreadMetrics, RtMsg, unpack_extent};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender};
use engine_assets::AssetRegistry;
use engine_core::trace::TraceFrame;
use engine_jobs::WorkerPool;
use engine_jobs::io::IoPool;
use engine_render_core::reconstruction::Reconstruction;
use engine_render_core::{
    GpuSceneCache, GpuTransferStaging, RayAccelBackend, RenderConfig, RenderFrame, RenderSnapshot,
    RenderSystemGraph,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuProfiler, MAX_FRAMES_IN_FLIGHT, RhiStats, RhiThread,
    VulkanDevice, VulkanSwapchain, WorkerCommandPools,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub(super) struct WorkerInit {
    pub device: Arc<VulkanDevice>,
    pub assets: Arc<AssetRegistry>,
    pub workers: Arc<WorkerPool>,
    pub pipeline: RenderSystemGraph,
    pub swapchain: Option<VulkanSwapchain>,
    pub io: IoPool,
    pub reconstruction: Reconstruction,
    pub dag_cache_dir: Option<PathBuf>,
    pub ray_backend: RayAccelBackend,
    pub initial_extent: [u32; 2],
    pub desired_extent: Arc<AtomicU64>,
    pub reload_epoch: Arc<AtomicU64>,
}

pub(super) fn run(
    init: WorkerInit,
    init_tx: Sender<Result<GpuProfiler>>,
    rx: Receiver<RtMsg>,
    reply: Sender<FrameReply>,
) {
    let worker = match RenderWorker::init(init) {
        Ok(worker) => {
            init_tx
                .send(Ok(worker.rhi.gpu_profiler.clone()))
                .expect("render thread startup waits for the profiler");
            worker
        }
        Err(e) => {
            init_tx
                .send(Err(e))
                .expect("render thread startup waits for the failure");
            return;
        }
    };
    worker.run_loop(rx, reply);
}

struct RenderWorker {
    device: Arc<VulkanDevice>,
    assets: Arc<AssetRegistry>,
    workers: Arc<WorkerPool>,
    cmd_pools: WorkerCommandPools,
    gpu_scene: GpuSceneCache,
    transfer: GpuTransferStaging,
    rhi: RhiThread,
    pipeline: RenderSystemGraph,
    bindless: Arc<BindlessHeap>,
    deletions: Arc<DeferredDeletionQueue>,
    slot_in_flight_tl: [u64; MAX_FRAMES_IN_FLIGHT],
    /// Monotonic RHI submission counter driving `frame_slot = submission_seq % MAX_FRAMES_IN_FLIGHT`.
    /// Decoupled from `snapshot.time.frame_id` so multi-viewport recording on the same frame never
    /// clashes on `WorkerCommandPools` or host-mapped `frame_bufs`.
    submission_seq: u64,
    has_swapchain: bool,
    applied_extent: [u32; 2],
    applied_reload_epoch: u64,
    desired_extent: Arc<AtomicU64>,
    reload_epoch: Arc<AtomicU64>,
}

impl RenderWorker {
    fn init(init: WorkerInit) -> Result<Self> {
        let trace = init.device.trace.clone();
        let _scope = trace.startup().span("Startup", "RenderThread");
        let has_swapchain = init.swapchain.is_some();
        init.pipeline.validate()?;
        let transient_plan = init.pipeline.transient_lifetimes()?;
        let bindless = BindlessHeap::new(Arc::clone(&init.device))?;
        let deletions = Arc::new(DeferredDeletionQueue::default());
        let cmd_pools = WorkerCommandPools::new(
            Arc::clone(&init.device),
            init.workers.total_slots(),
            init.device.queues.graphics,
        )?;
        let gpu_scene = GpuSceneCache::new(engine_render_core::gpu_scene::GpuSceneInit {
            device: Arc::clone(&init.device),
            bindless: Arc::clone(&bindless),
            deletions: Arc::clone(&deletions),
            reconstruction: init.reconstruction,
            dag_cache_dir: init.dag_cache_dir,
            io: &init.io,
            transient_plan: Some(&transient_plan),
            ray_backend: init.ray_backend,
        })?;
        let transfer = GpuTransferStaging::new(Arc::clone(&init.device))?;
        let rhi = RhiThread::spawn(
            Arc::clone(&init.device),
            Arc::clone(&bindless),
            Arc::clone(&deletions),
            init.swapchain,
        )?;
        Ok(Self {
            device: init.device,
            assets: init.assets,
            workers: init.workers,
            cmd_pools,
            gpu_scene,
            transfer,
            rhi,
            pipeline: init.pipeline,
            bindless,
            deletions,
            slot_in_flight_tl: [0u64; MAX_FRAMES_IN_FLIGHT],
            submission_seq: 0,
            has_swapchain,
            applied_extent: init.initial_extent,
            applied_reload_epoch: 0,
            desired_extent: init.desired_extent,
            reload_epoch: init.reload_epoch,
        })
    }

    fn run_loop(mut self, rx: Receiver<RtMsg>, reply: Sender<FrameReply>) {
        let mut take_swapchain_reply = None;
        while let Ok(msg) = rx.recv() {
            match msg {
                RtMsg::Shutdown => break,
                RtMsg::ShutdownTakeSwapchain { done } => {
                    take_swapchain_reply = Some(done);
                    break;
                }
                RtMsg::Flush { done } => {
                    let res = self.rhi.flush();
                    if res.is_ok() {
                        self.slot_in_flight_tl.fill(0);
                    }
                    if done.send(res).is_err() {
                        break;
                    }
                }
                RtMsg::RenderFrame(frame) => {
                    let RenderFrameMsg {
                        snapshot,
                        config,
                        readback_rgba,
                    } = *frame;
                    let res = self
                        .apply_pending_changes(&config)
                        .and_then(|()| self.execute_frame(&snapshot, &config, readback_rgba));
                    // All CPU reads have ended. The RHI packet owns its upload data.
                    if reply
                        .send(res.map(|out| (out, snapshot.into_buffers())))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        self.shutdown(take_swapchain_reply);
    }

    fn shutdown(self, take_swapchain_reply: Option<Sender<Result<Option<VulkanSwapchain>>>>) {
        let Self {
            rhi,
            gpu_scene,
            transfer,
            cmd_pools,
            pipeline,
            bindless,
            deletions,
            ..
        } = self;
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
    }

    fn apply_pending_changes(&mut self, config: &RenderConfig) -> Result<()> {
        let device = &self.device;
        let retire_at = || device.graphics_timeline_value.load(Ordering::Relaxed) + 1;
        let reload = self.reload_epoch.load(Ordering::Acquire);
        if reload > self.applied_reload_epoch {
            self.gpu_scene.reload_pipelines(retire_at());
            self.applied_reload_epoch = reload;
        }
        if self.has_swapchain {
            let extent = unpack_extent(self.desired_extent.load(Ordering::Acquire));
            if !extent.contains(&0) && extent != self.applied_extent {
                let plan = self
                    .pipeline
                    .transient_lifetimes_for(config.rdg.extend_lifetimes)?;
                self.gpu_scene
                    .resize_active_viewport(extent, Some(&plan), retire_at())?;
                self.rhi.resize_swapchain(extent);
                self.applied_extent = extent;
            }
        }
        Ok(())
    }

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
            gpu_profiler_active: self.rhi.gpu_profiler.will_sample(snapshot.time.frame_id)
                || tr.enabled(),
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

        if tr.enabled() {
            self.record_trace_marks(tr, &rhi_stats);
        }
        let visibility = if readback_rgba {
            self.read_visibility()?
        } else {
            None
        };
        let gpu_scene = &self.gpu_scene;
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

    fn record_trace_marks(&self, tr: TraceFrame<'_>, rhi_stats: &RhiStats) {
        let b = self.transfer.stats.static_blocks;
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
                    self.transfer.stats.feedback_frame_id.unwrap_or(0),
                ),
                ("heap_frame", self.gpu_scene.memory_stats().heaps_frame_id),
            ],
        );
    }

    fn read_visibility(&self) -> Result<Option<Arc<[u64]>>> {
        let Some(buffer) = &self.gpu_scene.viewport.targets.readback_visibility else {
            return Ok(None);
        };
        Ok(Some(
            buffer
                .read_mapped()?
                .as_chunks::<8>()
                .0
                .iter()
                .copied()
                .map(u64::from_ne_bytes)
                .collect(),
        ))
    }
}
