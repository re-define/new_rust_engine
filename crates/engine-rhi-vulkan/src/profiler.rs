//! Optional GPU completion timestamps for the actual Vulkan submissions.
//! Uses `VK_KHR_calibrated_timestamps` / `VK_EXT_calibrated_timestamps` when available to map
//! GPU timestamps onto the shared CPU `Trace` monotonic clock, with a clean per-queue relative
//! fallback on drivers without calibrated timestamp support.
use crate::device::ClockAnchor;
use crate::{CompiledPassSubmit, RhiFramePacket, VulkanDevice};
use ash::vk;
use engine_rhi::StageFlags;
use std::{
    borrow::Cow,
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub use engine_telemetry::{GpuBatch, GpuFrame, GpuPass, GpuPassKind, GpuProfileMode, GpuQueue};

/// Shared by RHI, benchmark and UI. The render path pays one atomic load
/// per frame while disabled. Slow readers cannot grow the capture unboundedly.
#[derive(Clone, Default)]
pub struct GpuProfiler(Arc<Control>);

#[derive(Default)]
struct Control {
    // High 31 bits identify the capture, bit 32 selects overlap, low word is the stride.
    config: AtomicU64,
    frames: Mutex<VecDeque<Arc<GpuFrame>>>,
}

impl GpuProfiler {
    /// Capture every nth submitted frame. Zero disables capture and frees history.
    pub fn set_interval(&self, n: u32) {
        self.configure(n, GpuProfileMode::Isolated);
    }

    pub fn configure(&self, n: u32, mode: GpuProfileMode) {
        let mut frames = self.0.frames.lock().unwrap();
        let generation = (self.0.config.load(Ordering::Relaxed) >> 33).wrapping_add(1);
        let overlap = u64::from(mode == GpuProfileMode::Overlap);
        self.0.config.store(
            (generation << 33) | (overlap << 32) | u64::from(n),
            Ordering::Release,
        );
        frames.clear();
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.0.config.load(Ordering::Relaxed) as u32 != 0
    }

    /// True iff `frame_index` will actually record GPU timestamps under the current stride.
    #[inline]
    pub fn will_sample(&self, frame_index: u64) -> bool {
        let stride = u64::from(self.0.config.load(Ordering::Relaxed) as u32);
        stride != 0 && frame_index.is_multiple_of(stride)
    }

    pub fn latest(&self) -> Option<Arc<GpuFrame>> {
        if !self.is_enabled() {
            return None;
        }
        self.0.frames.lock().unwrap().back().cloned()
    }

    pub fn drain(&self) -> Vec<Arc<GpuFrame>> {
        self.0.frames.lock().unwrap().drain(..).collect()
    }

    fn publish(&self, generation: u64, frame: GpuFrame) {
        let mut frames = self.0.frames.lock().unwrap();
        if generation != self.0.config.load(Ordering::Acquire) {
            return;
        }
        // Synchronous captures can finish before an older async slot is recycled.
        let pos = frames.partition_point(|f| f.frame_index < frame.frame_index);
        frames.insert(pos, Arc::new(frame));
        if frames.len() > 16 {
            frames.pop_front();
        }
    }
}

fn pass_label(pass: &CompiledPassSubmit) -> (Cow<'static, str>, GpuPassKind) {
    match pass {
        CompiledPassSubmit::Acceleration { name, .. } => {
            ((*name).into(), GpuPassKind::Acceleration)
        }
        CompiledPassSubmit::GraphicsSecondary { name, .. } => (name.clone(), GpuPassKind::Draw),
        CompiledPassSubmit::ParallelSecondary { name, .. } => (name.clone(), GpuPassKind::Dispatch),
        CompiledPassSubmit::External { name, .. } => ((*name).into(), GpuPassKind::External),
        CompiledPassSubmit::ComputeDispatch { name, .. } => ((*name).into(), GpuPassKind::Dispatch),
        CompiledPassSubmit::ComputeDispatchIndirect { name, .. } => {
            ((*name).into(), GpuPassKind::Indirect)
        }
        CompiledPassSubmit::CopyImageToBuffer { name, .. } => {
            ((*name).into(), GpuPassKind::Readback)
        }
        CompiledPassSubmit::CopyBuffer { name, .. } => ((*name).into(), GpuPassKind::Copy),
        CompiledPassSubmit::FillBuffer { name, .. }
        | CompiledPassSubmit::ClearColorImage { name, .. } => ((*name).into(), GpuPassKind::Fill),
        CompiledPassSubmit::BarrierOnly { name, .. } => ((*name).into(), GpuPassKind::Barrier),
        CompiledPassSubmit::SetSplitEvent { name, .. } => ((*name).into(), GpuPassKind::SetEvent),
        CompiledPassSubmit::WaitSplitEvent { name, .. } => ((*name).into(), GpuPassKind::WaitEvent),
    }
}

pub(crate) struct TimestampSlot {
    device: Arc<VulkanDevice>,
    output: GpuProfiler,
    period_ns: f64,
    bits: [u32; 3],
    pool: vk::QueryPool,
    capacity: u32,
    used: u32,
    ticks: Vec<u64>,
    // One entry per recorded batch, including unsupported queue families.
    first_queries: Vec<Option<u32>>,
    capture: Option<u64>,
    clock_anchor: Option<ClockAnchor>,
    frame: GpuFrame,
}

impl TimestampSlot {
    pub(crate) fn new(device: Arc<VulkanDevice>, output: GpuProfiler) -> Self {
        let period_ns = f64::from(device.timestamp_period_ns);
        let bits = device.timestamp_valid_bits;
        Self {
            device,
            output,
            bits,
            period_ns,
            pool: vk::QueryPool::null(),
            capacity: 0,
            used: 0,
            ticks: Vec::new(),
            first_queries: Vec::new(),
            capture: None,
            clock_anchor: None,
            frame: GpuFrame::default(),
        }
    }

    /// Called only after the previous owner of this in-flight slot has retired.
    pub(crate) fn begin(&mut self, packet: &RhiFramePacket) {
        let config = self.output.0.config.load(Ordering::Acquire);
        let stride = u64::from(config as u32);
        let profile = stride != 0 && packet.frame_index.is_multiple_of(stride);
        let trace_enabled = self.device.trace.frame(packet.frame_index).enabled();
        if !profile && !trace_enabled {
            return;
        }
        // Trace-only slots never publish into a UI/CSV capture, even if it
        // starts while this frame is in flight.
        self.capture = Some(if profile { config } else { 0 });
        self.clock_anchor = if trace_enabled {
            self.device
                .calibrated_timestamps
                .as_ref()
                .and_then(|cal| cal.sample_anchor(&self.device.trace))
        } else {
            None
        };
        self.frame.mode = if profile && config & (1 << 32) == 0 {
            GpuProfileMode::Isolated
        } else {
            GpuProfileMode::Overlap
        };
        self.frame.frame_index = packet.frame_index;
        // One start per batch, each compiled pass, event resets, DMA, graphics
        // upload prologues, present blit and the possible synthetic empty batch.
        let count = 10
            + packet
                .batches
                .iter()
                .map(|b| 2 + b.passes.len())
                .sum::<usize>();
        let required = count as u32;
        if self.capacity < required && self.period_ns > 0.0 && self.bits != [0; 3] {
            let capacity = required.next_power_of_two();
            let info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(capacity);
            unsafe {
                match self.device.device.create_query_pool(&info, None) {
                    Ok(pool) => {
                        self.device.device.destroy_query_pool(self.pool, None);
                        self.pool = pool;
                        self.capacity = capacity;
                    }
                    Err(err) => eprintln!("[GPU profiler] query pool unavailable: {err:?}"),
                }
            }
        }
        if self.device.host_query_reset && self.capacity != 0 {
            unsafe {
                self.device
                    .device
                    .reset_query_pool(self.pool, 0, required.min(self.capacity))
            };
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.capture.is_some()
    }

    pub(crate) fn begin_batch(
        &mut self,
        cmd: vk::CommandBuffer,
        index: Option<usize>,
        queue: GpuQueue,
        waits: &[(usize, StageFlags)],
    ) {
        if !self.enabled() {
            return;
        }
        let q = self.device.queues;
        let (family, valid_bits) = match queue {
            GpuQueue::Graphics => (q.graphics, self.bits[0]),
            GpuQueue::AsyncCompute => (q.compute, self.bits[1]),
            GpuQueue::Transfer => (q.transfer, self.bits[2]),
        };
        // vkCmdResetQueryPool is illegal on a transfer-only queue.
        let available = valid_bits != 0
            && self.capacity != 0
            && (self.device.host_query_reset || queue != GpuQueue::Transfer);
        self.first_queries.push(available.then_some(self.used));
        self.frame.batches.push(GpuBatch {
            queue,
            family,
            index,
            valid_bits,
            waits: waits.iter().map(|w| w.0).collect(),
            passes: Vec::new(),
        });
        self.stamp(cmd, false);
    }

    fn stamp(&mut self, cmd: vk::CommandBuffer, isolate: bool) {
        let first = self.first_queries.last_mut().unwrap();
        if first.is_none() {
            return;
        }
        if self.used >= self.capacity {
            *first = None;
            return;
        }
        unsafe {
            if !self.device.host_query_reset {
                self.device
                    .device
                    .cmd_reset_query_pool(cmd, self.pool, self.used, 1);
            }
            if isolate && self.frame.mode == GpuProfileMode::Isolated {
                // Wait for prior writes here instead of charging a later indirect
                // argument read for its producer. This intentionally perturbs overlap.
                let dep = [vk::MemoryBarrier2::default()
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags2::MEMORY_READ)
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                self.device.device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().memory_barriers(&dep),
                );
            }
            self.device.device.cmd_write_timestamp2(
                cmd,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                self.pool,
                self.used,
            );
        }
        self.used += 1;
    }

    pub(crate) fn end_pass(&mut self, cmd: vk::CommandBuffer, pass: &CompiledPassSubmit) {
        if self.enabled() {
            let (name, kind) = pass_label(pass);
            self.mark(cmd, name, kind);
        }
    }

    pub(crate) fn mark(
        &mut self,
        cmd: vk::CommandBuffer,
        name: impl Into<Cow<'static, str>>,
        kind: GpuPassKind,
    ) {
        if !self.enabled() {
            return;
        }
        self.stamp(cmd, kind.writes_data());
        self.frame.batches.last_mut().unwrap().passes.push(GpuPass {
            name: name.into(),
            kind,
            start_ms: None,
            gpu_ms: None,
        });
    }

    pub(crate) fn resolve(&mut self) {
        if !self.enabled() {
            return;
        }
        let mut ticks_ok = false;
        if self.used > 0 {
            self.ticks.resize(self.used as usize, 0);
            // Slot timeline waits already covered ALL_COMMANDS. Never WAIT here.
            let result = unsafe {
                self.device.device.get_query_pool_results(
                    self.pool,
                    0,
                    &mut self.ticks,
                    vk::QueryResultFlags::TYPE_64,
                )
            };
            match result {
                Ok(()) => {
                    decode(
                        &mut self.frame,
                        &self.first_queries,
                        &self.ticks,
                        self.period_ns,
                    );
                    ticks_ok = true;
                }
                Err(err) => eprintln!(
                    "[GPU profiler] frame {} unavailable: {err:?}",
                    self.frame.frame_index
                ),
            }
        }
        let anchor = self.clock_anchor.take();
        let frame = std::mem::take(&mut self.frame);
        self.emit_trace_passes(&frame, anchor, ticks_ok);
        if let Some(generation) = self.capture.take().filter(|&n| n != 0) {
            self.output.publish(generation, frame);
        }
        self.used = 0;
        self.first_queries.clear();
    }

    fn emit_trace_passes(&self, frame: &GpuFrame, anchor: Option<ClockAnchor>, ticks_ok: bool) {
        let trace = self.device.trace.frame(frame.frame_index);
        if !trace.enabled() {
            return;
        }
        let ns = |ms: f64| (ms * 1e6).round() as u64;
        let isolated = u64::from(frame.mode == GpuProfileMode::Isolated);
        let cal_dev_ns = anchor.map_or(0, |cal| cal.max_deviation_ns);
        for (batch_index, (batch, &first_q)) in
            frame.batches.iter().zip(&self.first_queries).enumerate()
        {
            let queue = match batch.queue {
                GpuQueue::Graphics => "GPU Graphics",
                GpuQueue::AsyncCompute => "GPU Compute",
                GpuQueue::Transfer => "GPU Transfer",
            };
            let tags = [
                ("family", batch.family.into()),
                ("submission", batch_index as u64),
                ("waits", batch.waits.len() as u64),
                ("isolated", isolated),
                ("cal_dev_ns", cal_dev_ns),
            ];
            for (pass_idx, pass) in batch.passes.iter().enumerate() {
                let (Some(offset), Some(duration)) = (pass.start_ms, pass.gpu_ms) else {
                    trace.mark(
                        "GPU",
                        "TimestampUnavailable",
                        &[("family", batch.family.into())],
                    );
                    continue;
                };
                if let (true, Some(cal), Some(first)) = (ticks_ok, anchor, first_q) {
                    let start_ns = calibrate_tick_ns(
                        self.ticks[first as usize + pass_idx],
                        cal,
                        batch.valid_bits,
                        self.period_ns,
                    );
                    trace.gpu_pass_calibrated(
                        queue,
                        pass.name.clone(),
                        start_ns,
                        ns(duration),
                        &tags,
                    );
                } else {
                    trace.gpu_pass(
                        queue,
                        pass.name.clone(),
                        ns(offset),
                        ns(duration),
                        &tags[..4],
                    );
                }
            }
        }
    }
}

impl Drop for TimestampSlot {
    fn drop(&mut self) {
        // The RHI loop drains the device before tearing down command pools.
        unsafe { self.device.device.destroy_query_pool(self.pool, None) };
    }
}

fn calibrate_tick_ns(tick: u64, anchor: ClockAnchor, valid_bits: u32, period_ns: f64) -> u64 {
    let shift = 64u32.saturating_sub(valid_bits.clamp(1, 64));
    // Signed modular tick difference centered around `anchor.gpu_tick`, handling
    // timestamps recorded slightly before or after calibration across bit-width wraps.
    let signed_ticks = (tick.wrapping_sub(anchor.gpu_tick) << shift) as i64 >> shift;
    let delta_ns = (signed_ticks as f64 * period_ns).round() as i64;
    anchor.cpu_trace_ns.saturating_add_signed(delta_ns)
}

fn decode(frame: &mut GpuFrame, first_queries: &[Option<u32>], ticks: &[u64], period_ns: f64) {
    let mut origins = [None; 3];
    debug_assert_eq!(frame.batches.len(), first_queries.len());
    for (batch, &query) in frame.batches.iter_mut().zip(first_queries) {
        let Some(first) = query else { continue };
        let first = first as usize;
        let base = *origins[batch.queue as usize].get_or_insert(ticks[first]);
        let mask = u64::MAX >> (64 - batch.valid_bits);
        let ms = |a: u64, b: u64| (b.wrapping_sub(a) & mask) as f64 * period_ns * 1e-6;
        for (i, pass) in batch.passes.iter_mut().enumerate() {
            pass.start_ms = Some(ms(base, ticks[first + i]));
            pass.gpu_ms = Some(ms(ticks[first + i], ticks[first + i + 1]));
        }
    }
}

#[cfg(test)]
mod tests;
