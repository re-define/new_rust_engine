//! Backend-independent GPU observations and the optional studio handoff.
//! The default build is just data and arithmetic, with no runtime or UI.
mod gpu;
mod memory;
pub use gpu::*;
pub use memory::*;

/// Interactive Look-Dev debug visualization mode shared across renderers and Studio UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DebugViewMode {
    #[default]
    Lit,
    VisBuffer,
    Overdraw,
    WorldCache,
    VsmPages,
    MotionVectors,
    Roughness,
    Normals,
}

impl DebugViewMode {
    pub const ALL: [Self; 8] = [
        Self::Lit,
        Self::VisBuffer,
        Self::Overdraw,
        Self::WorldCache,
        Self::VsmPages,
        Self::MotionVectors,
        Self::Roughness,
        Self::Normals,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Lit => "Lit",
            Self::VisBuffer => "VisBuf",
            Self::Overdraw => "Overdraw",
            Self::WorldCache => "WorldCache",
            Self::VsmPages => "VSM",
            Self::MotionVectors => "Motion",
            Self::Roughness => "Rough",
            Self::Normals => "Normal",
        }
    }
}

#[cfg(feature = "bridge")]
mod bridge;
#[cfg(feature = "bridge")]
pub use bridge::*;
#[cfg(feature = "bridge")]
pub use engine_core::time::{FrameTime, TimeMode};
