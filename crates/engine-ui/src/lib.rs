//! Non-blocking `gpui 0.2.2` Studio UI and native Vulkan viewport surface host.
//! Communicates exclusively through lock-free `UiBridge` (InputRingBuffer + UiCommandQueue
//! + TripleBuffered `TelemetrySnapshot`) so UI rendering never stalls GT, RT, or RHI threads.

pub mod studio;
pub mod viewport;

pub use studio::{
    PanelId, StudioLaunchOptions, StudioPanel, StudioView, launch_gpui_studio,
    launch_gpui_studio_with_options,
};
pub use viewport::{ViewportPlatform, ViewportSurface, create_viewport_surface};
