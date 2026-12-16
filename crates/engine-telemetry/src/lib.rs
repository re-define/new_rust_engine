//! Backend-independent GPU observations and the optional studio handoff.
//! The default build is just data and arithmetic, with no runtime or UI.
mod gpu;
mod memory;
pub use gpu::*;
pub use memory::*;

#[cfg(feature = "bridge")]
mod bridge;
#[cfg(feature = "bridge")]
pub use bridge::*;
#[cfg(feature = "bridge")]
pub use engine_core::time::{FrameTime, TimeMode};
