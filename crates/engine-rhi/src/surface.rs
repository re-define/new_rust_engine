//! Cross-platform presentation surface and swapchain configuration.

use crate::types::Format;

/// Outcome of a bounded-timeout swapchain image acquisition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireStatus {
    Image { index: u32, suboptimal: bool },
    OutOfDate,
    Timeout,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PresentMode {
    Immediate,
    #[default]
    Mailbox,
    Fifo,
    FifoRelaxed,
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
}

impl Default for SwapchainConfig {
    fn default() -> Self {
        Self {
            preferred_format: Format::B8G8R8A8Unorm,
            preferred_color_space: SurfaceColorSpace::SrgbNonlinear,
            preferred_present_mode: PresentMode::Mailbox,
            hdr: false,
        }
    }
}

impl SwapchainConfig {
    pub fn hdr10() -> Self {
        Self {
            preferred_format: Format::A2B10G10R10UnormPack32,
            preferred_color_space: SurfaceColorSpace::Hdr10St2084,
            preferred_present_mode: PresentMode::Mailbox,
            hdr: true,
        }
    }
}
