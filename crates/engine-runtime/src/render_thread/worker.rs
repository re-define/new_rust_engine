use super::connection::WorkerChannels;
use super::{
    FrameOutput, FrameReply, RenderFrameMsg, RenderThreadMetrics, RtMsg, WorkerExit, unpack_extent,
};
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
    BindlessHeap, DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, RhiStats, RhiThread, VulkanDevice,
    VulkanSwapchain, WorkerCommandPools,
};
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
    pub dag_dirs: engine_assets::ArchiveDirs,
    pub ray_backend: RayAccelBackend,
    pub initial_extent: [u32; 2],
    pub desired_extent: Arc<AtomicU64>,
    pub reload_epoch: Arc<AtomicU64>,
}

pub(super) fn run(init: WorkerInit, channels: WorkerChannels) -> WorkerExit {
    let worker = RenderWorker::init(init)?;
    channels
        .ready
        .send(worker.rhi.gpu_profiler.clone())
        .map_err(|_| anyhow::anyhow!("render thread startup cancelled"))?;
    worker.run_loop(channels.commands, channels.frames, channels.flushed)
}

/// Only RHI submissions advance the cursor. Several views may share one
/// simulation frame ID and a failed recording may be retried.
#[derive(Default)]
struct SubmissionSlots {
    sequence: u64,
    in_flight: [u64; MAX_FRAMES_IN_FLIGHT],
}

impl SubmissionSlots {
    fn current(&self) -> (usize, u64) {
        let slot = (self.sequence as usize) % MAX_FRAMES_IN_FLIGHT;
        (slot, self.in_flight[slot])
    }

    fn submitted(&mut self, slot: usize, target: u64) {
        self.in_flight[slot] = target;
        self.sequence = self.sequence.wrapping_add(1);
    }

    fn finish_attempt<T>(
        &self,
        before: u64,
        result: Result<T>,
        discard: impl FnOnce(),
    ) -> Result<T> {
        if result.is_err() && self.sequence == before {
            discard();
        }
        result
    }

    fn finish_flush(&mut self, result: Result<()>) -> Result<()> {
        result?;
        self.in_flight.fill(0);
        Ok(())
    }
}

struct RenderWorker {
    // Field order also protects the unwind path: join RHI before dropping any
    // pools, staging buffers or scene resources referenced by queued packets.
    rhi: RhiThread,
    device: Arc<VulkanDevice>,
    assets: Arc<AssetRegistry>,
    workers: Arc<WorkerPool>,
    cmd_pools: WorkerCommandPools,
    gpu_scene: GpuSceneCache,
    transfer: GpuTransferStaging,
    pipeline: RenderSystemGraph,
    bindless: Arc<BindlessHeap>,
    deletions: Arc<DeferredDeletionQueue>,
    slots: SubmissionSlots,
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
            dag_dirs: init.dag_dirs,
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
            slots: SubmissionSlots::default(),
            has_swapchain,
            applied_extent: init.initial_extent,
            applied_reload_epoch: 0,
            desired_extent: init.desired_extent,
            reload_epoch: init.reload_epoch,
        })
    }

    fn run_loop(
        mut self,
        rx: Receiver<RtMsg>,
        reply: Sender<FrameReply>,
        flushed: Sender<Result<()>>,
    ) -> WorkerExit {
        let mut take_swapchain = false;
        while let Ok(msg) = rx.recv() {
            match msg {
                RtMsg::ShutdownTakeSwapchain => {
                    take_swapchain = true;
                    break;
                }
                RtMsg::Flush => {
                    let res = self.slots.finish_flush(self.rhi.flush());
                    if flushed.send(res).is_err() {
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
                    let has_feedback = res.is_ok();
                    // All CPU reads have ended. The RHI packet owns its upload data.
                    if reply
                        .send(res.map(|out| (out, snapshot.into_buffers())))
                        .is_err()
                    {
                        break;
                    }
                    // A synchronous wait or readback can still fail after packet acceptance.
                    if has_feedback {
                        self.gpu_scene.world.static_feedback_delivered();
                    }
                }
            }
        }
        self.shutdown(take_swapchain)
    }

    fn shutdown(self, take_swapchain: bool) -> WorkerExit {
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
        let sc_res = if take_swapchain {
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
        sc_res
    }

    fn apply_pending_changes(&mut self, config: &RenderConfig) -> Result<()> {
        let device = &self.device;
        // Old viewport and pipeline state cannot be used by this next frame.
        // Retire behind actual submissions, even if reconfiguration fails.
        let retire_at = device.reserved_graphics_timeline();
        let reload = self.reload_epoch.load(Ordering::Acquire);
        if reload > self.applied_reload_epoch {
            self.gpu_scene.reload_pipelines(retire_at);
            self.applied_reload_epoch = reload;
        }
        if self.has_swapchain {
            let extent = unpack_extent(self.desired_extent.load(Ordering::Acquire));
            if !extent.contains(&0) && extent != self.applied_extent {
                let plan = self
                    .pipeline
                    .transient_lifetimes_for(config.rdg.extend_lifetimes)?;
                self.gpu_scene
                    .resize_active_viewport(extent, Some(&plan), retire_at)?;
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

        // Wait on this slot only. A failure before submission must leave the
        // cursor aligned with the RHI executor's count of submitted packets.
        let (frame_slot, previous) = self.slots.current();
        let t_wait = Instant::now();
        if previous > 0 {
            let _wait = tr.span("Render", "WaitGPUSlot");
            self.rhi.wait_frame(previous)?;
        }
        let gpu_wait_ms = t_wait.elapsed().as_secs_f32() * 1000.0;

        let t0 = Instant::now();
        let before = self.slots.sequence;
        let result = self
            .pipeline
            .record(RenderFrame {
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
            })
            .and_then(|(packet, rdg_report)| {
                let rt_ms = t0.elapsed().as_secs_f32() * 1000.0;
                let stats = if readback_rgba {
                    let stats = self.rhi.submit_and_wait_notified(packet, |target| {
                        self.slots.submitted(frame_slot, target);
                    })?;
                    // The synchronous wait completed. No slot wait remains for this packet.
                    self.slots.in_flight[frame_slot] = 0;
                    stats
                } else {
                    let target = self.rhi.submit_async(packet)?;
                    self.slots.submitted(frame_slot, target);
                    self.rhi.latest_stats()
                };
                Ok((rdg_report, rt_ms, stats))
            });
        let (rdg_report, rt_ms, rhi_stats) = self.slots.finish_attempt(before, result, || {
            self.gpu_scene.discard_unsubmitted_view();
        })?;
        let rgba = if readback_rgba {
            Some(
                self.gpu_scene
                    .viewport
                    .targets
                    .readback_rgba8
                    .read_mapped()?
                    .to_vec(),
            )
        } else {
            None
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
                static_directory: snapshot.scene.static_frame.directory_stamp(),
                snapshot_buffer_bytes: 0,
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

#[test]
fn recording_failure_rolls_back_only_until_packet_acceptance() {
    let mut slots = SubmissionSlots::default();
    let before = slots.sequence;
    let (slot, _) = slots.current();
    let mut discards = 0;
    let failed = || Err::<(), _>(anyhow::anyhow!("frame failed"));
    assert!(
        slots
            .finish_attempt(before, failed(), || discards += 1)
            .is_err()
    );
    assert_eq!(slots.current(), (slot, 0));
    assert_eq!(discards, 1);

    // The same attempt failed in a synchronous wait, after its packet was sent.
    slots.submitted(slot, 73);
    assert!(
        slots
            .finish_attempt(before, failed(), || discards += 1)
            .is_err()
    );
    assert_eq!(slots.in_flight[slot], 73);
    assert_eq!(discards, 1);
}

#[test]
fn submission_slots_retry_the_same_slot_and_preserve_waits_on_failed_flush() {
    let mut slots = SubmissionSlots::default();
    for i in 0..MAX_FRAMES_IN_FLIGHT {
        let (slot, prior) = slots.current();
        assert_eq!((slot, prior), (i, 0));
        slots.submitted(slot, 100 + i as u64);
    }
    let attempted = slots.current();
    assert_eq!(attempted, (0, 100));
    // A wait or recording failed before enqueue, then an attempted flush failed.
    assert!(
        slots
            .finish_flush(Err(anyhow::anyhow!("device busy")))
            .is_err()
    );
    let retry = slots.current();
    assert_eq!(retry, attempted);
    slots.submitted(retry.0, 0); // Synchronous readback already finished.
    let next = slots.current();
    assert_eq!(next, (1, 101));
    slots.finish_flush(Ok(())).unwrap();
    // A drain clears all waits while preserving the RHI submission cursor.
    for i in 1..=MAX_FRAMES_IN_FLIGHT {
        let (slot, prior) = slots.current();
        assert_eq!((slot, prior), (i % MAX_FRAMES_IN_FLIGHT, 0));
        slots.submitted(slot, 200 + i as u64);
    }
}
