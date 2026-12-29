//! Non-blocking `gpui 0.2.2` Studio UI and native Vulkan viewport surface host.
//! Sends typed commands over `UiBridge` and reads triple-buffered telemetry and previews.
//! The host attaches gameplay input directly to the native surface.

pub mod studio;
pub mod viewport;

pub use studio::{
    PanelId, StudioLaunchOptions, StudioPanel, StudioView, launch_gpui_studio_with_options,
};
pub use viewport::{ViewportPlatform, ViewportSurface, create_viewport_surface};
