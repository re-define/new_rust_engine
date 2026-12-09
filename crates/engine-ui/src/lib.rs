//! Non-blocking `gpui 0.2.2` Studio UI modeled after `render_lab/src/ui.rs` & `viewport.rs`.
//! Communicates exclusively through lock-free `UiBridge` (InputRingBuffer + UiCommandQueue
//! + TripleBuffered `TelemetrySnapshot`) so UI rendering never stalls GT, RT, or RHI threads.

pub mod studio;
pub mod viewport;

pub use studio::{StudioView, launch_gpui_studio};
pub use viewport::{ViewportSurface, create_viewport_surface};
