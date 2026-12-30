//! Cross-platform presentation surface and swapchain configuration.

use crate::types::Format;

/// Outcome of a bounded-timeout swapchain image acquisition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireStatus {
    Image { index: u32, suboptimal: bool },
    OutOfDate,
    Timeout,
    DeviceLost,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PresentMode {
    Immediate,
    #[default]
    Mailbox,
    Fifo,
    FifoRelaxed,
    /// `VK_KHR_present_mode_fifo_latest_ready` — VSync without stale queued frames.
    /// Falls back cleanly to `Mailbox` then `Fifo` when unsupported.
    FifoLatestReady,
}

/// Optional scanout pacing policy for interactive vs benchmark presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PresentPacing {
    /// Do not block on compositor scanout (benchmark / max-throughput mode).
    #[default]
    Uncapped,
    /// Bound queued presents via `VK_KHR_present_wait2` so input-to-photon latency stays bounded.
    MaxFramesQueued(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SurfaceColorSpace {
    #[default]
    SrgbNonlinear,
    Hdr10St2084,
    ExtendedSrgbLinear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapchainConfig {
    pub preferred_format: Format,
    pub preferred_color_space: SurfaceColorSpace,
    pub preferred_present_mode: PresentMode,
    pub hdr: bool,
    pub pacing: PresentPacing,
}

impl Default for SwapchainConfig {
    fn default() -> Self {
        Self {
            preferred_format: Format::B8G8R8A8Unorm,
            preferred_color_space: SurfaceColorSpace::SrgbNonlinear,
            preferred_present_mode: PresentMode::Mailbox,
            hdr: false,
            pacing: PresentPacing::Uncapped,
        }
    }
}
