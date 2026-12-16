//! Optional GPU completion timestamps for the actual Vulkan submissions.
//! Use one query per boundary. Never subtract clocks
//! from two different hardware queues.
use crate::{CompiledPassSubmit, RhiFramePacket, VulkanDevice, vk};
use std::{
    borrow::Cow,
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum GpuQueue {
    Graphics,
    AsyncCompute,
    Transfer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum GpuPassKind {
    Acceleration,
    Draw,
    Dispatch,
    External,
    Indirect,
    Readback,
    Copy,
    Fill,
    Barrier,
    SetEvent,
    WaitEvent,
    Blit,
    ResetEvent,
}

impl GpuPassKind {
    fn writes_data(self) -> bool {
        matches!(
            self,
            Self::Acceleration
                | Self::Draw
                | Self::Dispatch
                | Self::External
                | Self::Indirect
                | Self::Readback
                | Self::Copy
                | Self::Fill
                | Self::Blit
        )
    }
}

impl std::fmt::Display for GpuPassKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

#[derive(Debug)]
pub struct GpuPass {
    pub name: Cow<'static, str>,
    pub kind: GpuPassKind,
    /// Relative to this hardware queue's first boundary in this frame.
    pub start_ms: Option<f64>,
    /// Completion-to-completion interval, including the leading barrier.
    pub gpu_ms: Option<f64>,
}

#[derive(Debug)]
pub struct GpuBatch {
    /// RDG batch index. The separate upload submission has no RDG index.
    pub index: Option<usize>,
    pub queue: GpuQueue,
    pub family: u32,
    pub valid_bits: u32,
    pub waits: Vec<usize>,
    pub passes: Vec<GpuPass>,
    first: Option<u32>,
}

impl GpuBatch {
    pub fn duration_ms(&self) -> Option<f64> {
        self.passes.iter().map(|p| p.gpu_ms).sum()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum GpuProfileMode {
    /// Fence pass writes on the sampled queue for more precise attribution.
    #[default]
    Isolated,
    /// Preserve RDG barriers and allow overlap to shift time to a consumer.
    Overlap,
}

#[derive(Debug, Default)]
pub struct GpuFrame {
    pub mode: GpuProfileMode,
    pub frame_index: u64,
    pub batches: Vec<GpuBatch>,
}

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

    pub fn latest(&self) -> Option<Arc<GpuFrame>> {
        if self.0.config.load(Ordering::Relaxed) as u32 == 0 {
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

impl CompiledPassSubmit {
    fn label(&self) -> (Cow<'static, str>, GpuPassKind) {
        match self {
            Self::Acceleration { name, .. } => ((*name).into(), GpuPassKind::Acceleration),
            Self::GraphicsSecondary { name, .. } => (name.clone(), GpuPassKind::Draw),
            Self::External { name, .. } => ((*name).into(), GpuPassKind::External),
            Self::ComputeDispatch { name, .. } => ((*name).into(), GpuPassKind::Dispatch),
            Self::ComputeDispatchIndirect { name, .. } => ((*name).into(), GpuPassKind::Indirect),
            Self::CopyImageToBuffer { name, .. } => ((*name).into(), GpuPassKind::Readback),
            Self::CopyBuffer { name, .. } => ((*name).into(), GpuPassKind::Copy),
            Self::FillBuffer { name, .. } => ((*name).into(), GpuPassKind::Fill),
            Self::BarrierOnly { name, .. } => ((*name).into(), GpuPassKind::Barrier),
            Self::SetSplitEvent { name, .. } => ((*name).into(), GpuPassKind::SetEvent),
            Self::WaitSplitEvent { name, .. } => ((*name).into(), GpuPassKind::WaitEvent),
        }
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
    capture: Option<u64>,
    frame: GpuFrame,
}

impl TimestampSlot {
    pub fn new(device: Arc<VulkanDevice>, output: GpuProfiler) -> Self {
        let props = unsafe {
            device
                .instance
                .get_physical_device_properties(device.physical_device)
        };
        let families = unsafe {
            device
                .instance
                .get_physical_device_queue_family_properties(device.physical_device)
        };
        let q = device.queues;
        let bits =
            [q.graphics, q.compute, q.transfer].map(|i| families[i as usize].timestamp_valid_bits);
        Self {
            device,
            output,
            bits,
            period_ns: f64::from(props.limits.timestamp_period),
            pool: vk::QueryPool::null(),
            capacity: 0,
            used: 0,
            ticks: Vec::new(),
            capture: None,
            frame: GpuFrame::default(),
        }
    }

    /// Called only after the previous owner of this in-flight slot has retired.
    pub fn begin(&mut self, packet: &RhiFramePacket) {
        let config = self.output.0.config.load(Ordering::Acquire);
        let stride = u64::from(config as u32);
        let profile = stride != 0 && packet.frame_index.is_multiple_of(stride);
        if !profile && !self.device.trace.frame(packet.frame_index).enabled() {
            return;
        }
        // Trace-only slots never publish into a UI/CSV capture, even if it
        // starts while this frame is in flight.
        self.capture = Some(if profile { config } else { 0 });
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

    pub fn enabled(&self) -> bool {
        self.capture.is_some()
    }

    pub fn begin_batch(
        &mut self,
        cmd: vk::CommandBuffer,
        index: Option<usize>,
        queue: GpuQueue,
        waits: &[(usize, vk::PipelineStageFlags2)],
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
        let first = available.then_some(self.used);
        self.frame.batches.push(GpuBatch {
            queue,
            family,
            index,
            valid_bits,
            first,
            waits: waits.iter().map(|w| w.0).collect(),
            passes: Vec::new(),
        });
        self.stamp(cmd, false);
    }

    fn stamp(&mut self, cmd: vk::CommandBuffer, isolate: bool) {
        let batch = self.frame.batches.last_mut().unwrap();
        if batch.first.is_none() {
            return;
        }
        if self.used >= self.capacity {
            batch.first = None;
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

    pub fn end_pass(&mut self, cmd: vk::CommandBuffer, pass: &CompiledPassSubmit) {
        if self.enabled() {
            let (name, kind) = pass.label();
            self.mark(cmd, name, kind);
        }
    }

    pub fn mark(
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

    pub fn resolve(&mut self) {
        if !self.enabled() {
            return;
        }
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
                Ok(()) => decode(&mut self.frame, &self.ticks, self.period_ns),
                Err(err) => eprintln!(
                    "[GPU profiler] frame {} unavailable: {err:?}",
                    self.frame.frame_index
                ),
            }
        }
        let frame = std::mem::take(&mut self.frame);
        let trace = self.device.trace.frame(frame.frame_index);
        if trace.enabled() {
            let ns = |ms: f64| (ms * 1e6).round() as u64;
            for (batch_index, batch) in frame.batches.iter().enumerate() {
                let queue = match batch.queue {
                    GpuQueue::Graphics => "GPU Graphics",
                    GpuQueue::AsyncCompute => "GPU Compute",
                    GpuQueue::Transfer => "GPU Transfer",
                };
                for pass in &batch.passes {
                    if let (Some(offset), Some(duration)) = (pass.start_ms, pass.gpu_ms) {
                        trace.gpu_pass(
                            queue,
                            pass.name.clone(),
                            ns(offset),
                            ns(duration),
                            &[
                                ("family", batch.family.into()),
                                ("submission", batch_index as u64),
                                ("waits", batch.waits.len() as u64),
                                (
                                    "isolated",
                                    u64::from(frame.mode == GpuProfileMode::Isolated),
                                ),
                            ],
                        );
                    } else {
                        trace.mark(
                            "GPU",
                            "TimestampUnavailable",
                            &[("family", batch.family.into())],
                        );
                    }
                }
            }
        }
        if let Some(generation) = self.capture.take().filter(|&n| n != 0) {
            self.output.publish(generation, frame);
        }
        self.used = 0;
    }
}

impl Drop for TimestampSlot {
    fn drop(&mut self) {
        // The RHI loop drains the device before tearing down command pools.
        unsafe { self.device.device.destroy_query_pool(self.pool, None) };
    }
}

fn decode(frame: &mut GpuFrame, ticks: &[u64], period_ns: f64) {
    let mut origins = [None; 3];
    for batch in &mut frame.batches {
        let Some(first) = batch.first else { continue };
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
mod tests {
    use super::*;

    fn batch(queue: GpuQueue, bits: u32, first: Option<u32>) -> GpuBatch {
        GpuBatch {
            queue,
            family: 0,
            first,
            valid_bits: bits,
            index: None,
            waits: vec![],
            passes: vec![GpuPass {
                name: "test".into(),
                kind: GpuPassKind::Dispatch,
                start_ms: None,
                gpu_ms: None,
            }],
        }
    }

    #[test]
    fn wraps_valid_bits_and_keeps_queue_origins_independent() {
        use GpuQueue::*;
        let mut frame = GpuFrame {
            mode: GpuProfileMode::Overlap,
            frame_index: 17,
            batches: vec![
                batch(Graphics, 36, Some(0)),
                batch(AsyncCompute, 64, Some(2)),
                batch(Transfer, 0, None),
                batch(Graphics, 36, Some(4)),
            ],
        };
        decode(&mut frame, &[(1 << 36) - 3, 2, u64::MAX - 1, 1, 8, 12], 2.0);
        let g = &frame.batches;
        assert!((g[0].duration_ms().unwrap() - 0.000010).abs() < 1e-12);
        assert_eq!(g[1].passes[0].start_ms, Some(0.));
        assert!((g[1].duration_ms().unwrap() - 0.000006).abs() < 1e-12);
        assert!(g[2].duration_ms().is_none());
        assert!((g[3].passes[0].start_ms.unwrap() - 0.000022).abs() < 1e-12);
    }

    #[test]
    fn late_results_do_not_leak_into_new_captures() {
        let p = GpuProfiler::default();
        p.set_interval(12);
        let old = p.0.config.load(Ordering::Relaxed);
        p.set_interval(1);
        p.publish(old, GpuFrame::default());
        assert!(p.latest().is_none());
        let current = p.0.config.load(Ordering::Relaxed);
        for n in [12, 11] {
            p.publish(
                current,
                GpuFrame {
                    frame_index: n,
                    ..Default::default()
                },
            );
        }
        assert_eq!(p.latest().unwrap().frame_index, 12);
        assert_eq!(
            p.drain().iter().map(|f| f.frame_index).collect::<Vec<_>>(),
            [11, 12]
        );
        assert!(p.latest().is_none());
    }
}
