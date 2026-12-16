//! Resolved profiler values. Query pools, tick offsets and the GPU backend
//! belong to the producer, outside the shared frame.
use std::borrow::Cow;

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
    pub fn writes_data(self) -> bool {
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
