//! Backend-independent GPU observations and the optional studio handoff.
//! The default build is just data and arithmetic, with no runtime or UI.
mod gpu;
mod memory;
pub use gpu::*;
pub use memory::*;

/// Interactive Look-Dev & Nanite/CLOD/Voxel debug visualization mode shared across renderers and Studio UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum DebugViewMode {
    #[default]
    Lit = 0,
    /// Per-cluster / meshlet false-color (NDAG triangle clusters, voxel clusters & traditional meshes).
    Clusters = 1,
    /// CLOD selection & DAG geometric error cut (LOD 0 leaf -> simplified CLOD -> root -> 4x4x4 voxel bricks).
    Clod = 2,
    /// Rasterizer & voxel breakdown: HW Tri / SW MicroTri / HW 4x4x4 Brick / SW Brick / Traditional Mesh.
    Voxels = 3,
    /// Per-triangle / per-voxel-cell 64-bit Visibility Buffer ID hash.
    VisBuffer = 4,
    /// World-space octahedral surface normals.
    Normals = 5,
    /// Surface roughness (grayscale, cyan tint for SGGX voxel roughness).
    Roughness = 6,
    /// Screen-space motion vectors (amplified RG velocity).
    MotionVectors = 7,
}

impl DebugViewMode {
    pub const ALL: [Self; 8] = [
        Self::Lit,
        Self::Clusters,
        Self::Clod,
        Self::Voxels,
        Self::VisBuffer,
        Self::Normals,
        Self::Roughness,
        Self::MotionVectors,
    ];

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Lit => "Lit",
            Self::Clusters => "Clusters",
            Self::Clod => "CLOD",
            Self::Voxels => "Voxels",
            Self::VisBuffer => "VisBuf",
            Self::Normals => "Normal",
            Self::Roughness => "Rough",
            Self::MotionVectors => "Motion",
        }
    }

    pub const fn cli_name(self) -> &'static str {
        match self {
            Self::Lit => "lit",
            Self::Clusters => "clusters",
            Self::Clod => "clod",
            Self::Voxels => "voxels",
            Self::VisBuffer => "visbuf",
            Self::Normals => "normals",
            Self::Roughness => "roughness",
            Self::MotionVectors => "motion",
        }
    }

    pub const fn legend(self) -> &'static str {
        match self {
            Self::Lit => "Keys 1-8 / V: switch or cycle debug visualization",
            Self::Clusters => "Hue = NDAG cluster/meshlet ID | Checker = 4x4x4 voxel | Gray = traditional",
            Self::Clod => "Blue=LOD0 | Cyan=LOD1 | Green=LOD2 | Yellow=LOD3 | Red=LOD4+ | Magenta=Voxel | WhiteCyan=StreamLeaf",
            Self::Voxels => "Magenta=HW 4x4x4 Brick | Orange=SW Brick | Green=SW MicroTri | Blue=HW Tri | Gray=Trad",
            Self::VisBuffer => "Hash = per-triangle or per-4x4x4-voxel-cell Vis64 ID",
            Self::Normals => "RGB = world-space octahedral normal (N * 0.5 + 0.5)",
            Self::Roughness => "Gray = linear roughness | Cyan tint = SGGX voxel alpha",
            Self::MotionVectors => "RG = amplified screen-space velocity | Blue = moving tag",
        }
    }

    pub fn parse_cli(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "lit" | "off" | "none" => Some(Self::Lit),
            "cluster" | "clusters" | "meshlet" | "meshlets" => Some(Self::Clusters),
            "clod" | "lod" | "dag" => Some(Self::Clod),
            "voxel" | "voxels" | "brick" | "bricks" | "raster" => Some(Self::Voxels),
            "vis" | "visbuf" | "visbuffer" | "tris" | "triangles" => Some(Self::VisBuffer),
            "normal" | "normals" => Some(Self::Normals),
            "rough" | "roughness" => Some(Self::Roughness),
            "motion" | "mv" | "velocity" => Some(Self::MotionVectors),
            _ => None,
        }
    }

    pub const fn next(self) -> Self {
        Self::ALL[(self.as_u32() as usize + 1) % Self::ALL.len()]
    }
}

#[cfg(feature = "bridge")]
mod bridge;
#[cfg(feature = "bridge")]
pub use bridge::*;
#[cfg(feature = "bridge")]
pub use engine_core::time::{FrameTime, TimeMode};
