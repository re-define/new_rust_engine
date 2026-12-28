//! Backend-independent GPU observations and the optional studio handoff.
//! The default build is just data and arithmetic, with no runtime or UI.
mod gpu;
mod memory;
mod preview;
pub use gpu::*;
pub use memory::*;
pub use preview::*;

/// Convert a byte count to mebibytes (MiB).
#[inline]
pub fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

use std::sync::{OnceLock, RwLock};

/// Open, extensible Look-Dev & renderer debug visualization identifier (`0..7` built-in,
/// `>= 8` dynamically registered by render feature crates via `debug_view_registry()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct DebugViewId(pub u32);

/// Descriptor metadata for one registered debug visualization mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugViewDesc {
    pub id: DebugViewId,
    pub cli_name: String,
    pub aliases: Vec<String>,
    pub label: String,
    pub legend: String,
}

impl DebugViewId {
    pub const LIT: Self = Self(0);
    /// Per-cluster / meshlet false-color (NDAG triangle clusters, voxel clusters & traditional meshes).
    pub const CLUSTERS: Self = Self(1);
    /// CLOD selection & DAG geometric error cut (LOD 0 leaf -> simplified CLOD -> root -> 4x4x4 voxel bricks).
    pub const CLOD: Self = Self(2);
    /// Rasterizer & voxel breakdown: HW Tri / SW MicroTri / HW 4x4x4 Brick / SW Brick / Traditional Mesh.
    pub const VOXELS: Self = Self(3);
    /// Per-triangle / per-voxel-cell 64-bit Visibility Buffer ID hash.
    pub const VIS_BUFFER: Self = Self(4);
    /// World-space octahedral surface normals.
    pub const NORMALS: Self = Self(5);
    /// Surface roughness (grayscale, cyan tint for SGGX voxel roughness).
    pub const ROUGHNESS: Self = Self(6);
    /// Screen-space motion vectors (amplified RG velocity).
    pub const MOTION_VECTORS: Self = Self(7);

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    pub fn label(self) -> String {
        match self {
            Self::LIT => return "Lit".into(),
            Self::CLUSTERS => return "Clusters".into(),
            Self::CLOD => return "CLOD".into(),
            Self::VOXELS => return "Voxels".into(),
            Self::VIS_BUFFER => return "VisBuf".into(),
            Self::NORMALS => return "Normal".into(),
            Self::ROUGHNESS => return "Rough".into(),
            Self::MOTION_VECTORS => return "Motion".into(),
            _ => {}
        }
        debug_view_registry()
            .describe(self)
            .map(|d| d.label)
            .unwrap_or_else(|| format!("View {}", self.0))
    }

    pub fn legend(self) -> String {
        match self {
            Self::LIT => return "Keys 1-8 / V: switch or cycle debug visualization".into(),
            Self::CLUSTERS => return "Hue = NDAG cluster/meshlet ID | Checker = 4x4x4 voxel | Gray = traditional".into(),
            Self::CLOD => return "Blue=LOD0 | Cyan=LOD1 | Green=LOD2 | Yellow=LOD3 | Red=LOD4+ | Magenta=Voxel | WhiteCyan=StreamLeaf".into(),
            Self::VOXELS => return "Magenta=HW 4x4x4 Brick | Orange=SW Brick | Green=SW MicroTri | Blue=HW Tri | Gray=Trad".into(),
            Self::VIS_BUFFER => return "Hash = per-triangle or per-4x4x4-voxel-cell Vis64 ID".into(),
            Self::NORMALS => return "RGB = world-space octahedral normal (N * 0.5 + 0.5)".into(),
            Self::ROUGHNESS => return "Gray = linear roughness | Cyan tint = SGGX voxel alpha".into(),
            Self::MOTION_VECTORS => return "RG = amplified screen-space velocity | Blue = moving tag".into(),
            _ => {}
        }
        debug_view_registry()
            .describe(self)
            .map(|d| d.legend)
            .unwrap_or_default()
    }

    pub fn parse_cli(raw: &str) -> Option<Self> {
        debug_view_registry().parse_cli(raw)
    }

    pub fn next(self) -> Self {
        debug_view_registry().next(self)
    }
}

/// Process-global thread-safe open registry of Look-Dev & render-feature debug views.
/// Built-in views `0..8` are pre-populated; any `render-*` feature crate or plugin can
/// register custom visualization passes without modifying Layer 0 `engine-telemetry`.
pub struct DebugViewRegistry {
    entries: RwLock<Vec<DebugViewDesc>>,
}

impl DebugViewRegistry {
    fn with_builtins() -> Self {
        let builtins = vec![
            DebugViewDesc {
                id: DebugViewId::LIT,
                cli_name: "lit".into(),
                aliases: vec!["off".into(), "none".into()],
                label: "Lit".into(),
                legend: "Keys 1-8 / V: switch or cycle debug visualization".into(),
            },
            DebugViewDesc {
                id: DebugViewId::CLUSTERS,
                cli_name: "clusters".into(),
                aliases: vec!["cluster".into(), "meshlet".into(), "meshlets".into()],
                label: "Clusters".into(),
                legend: "Hue = NDAG cluster/meshlet ID | Checker = 4x4x4 voxel | Gray = traditional".into(),
            },
            DebugViewDesc {
                id: DebugViewId::CLOD,
                cli_name: "clod".into(),
                aliases: vec!["lod".into(), "dag".into()],
                label: "CLOD".into(),
                legend: "Blue=LOD0 | Cyan=LOD1 | Green=LOD2 | Yellow=LOD3 | Red=LOD4+ | Magenta=Voxel | WhiteCyan=StreamLeaf".into(),
            },
            DebugViewDesc {
                id: DebugViewId::VOXELS,
                cli_name: "voxels".into(),
                aliases: vec!["voxel".into(), "brick".into(), "bricks".into(), "raster".into()],
                label: "Voxels".into(),
                legend: "Magenta=HW 4x4x4 Brick | Orange=SW Brick | Green=SW MicroTri | Blue=HW Tri | Gray=Trad".into(),
            },
            DebugViewDesc {
                id: DebugViewId::VIS_BUFFER,
                cli_name: "visbuf".into(),
                aliases: vec!["vis".into(), "visbuffer".into(), "tris".into(), "triangles".into()],
                label: "VisBuf".into(),
                legend: "Hash = per-triangle or per-4x4x4-voxel-cell Vis64 ID".into(),
            },
            DebugViewDesc {
                id: DebugViewId::NORMALS,
                cli_name: "normals".into(),
                aliases: vec!["normal".into()],
                label: "Normal".into(),
                legend: "RGB = world-space octahedral normal (N * 0.5 + 0.5)".into(),
            },
            DebugViewDesc {
                id: DebugViewId::ROUGHNESS,
                cli_name: "roughness".into(),
                aliases: vec!["rough".into()],
                label: "Rough".into(),
                legend: "Gray = linear roughness | Cyan tint = SGGX voxel alpha".into(),
            },
            DebugViewDesc {
                id: DebugViewId::MOTION_VECTORS,
                cli_name: "motion".into(),
                aliases: vec!["mv".into(), "velocity".into()],
                label: "Motion".into(),
                legend: "RG = amplified screen-space velocity | Blue = moving tag".into(),
            },
        ];
        Self {
            entries: RwLock::new(builtins),
        }
    }

    /// Register (or return existing) open custom debug view for a render feature or plugin.
    pub fn register(
        &self,
        cli_name: impl Into<String>,
        label: impl Into<String>,
        legend: impl Into<String>,
        aliases: &[&str],
    ) -> DebugViewId {
        let cli_lower = cli_name.into().to_ascii_lowercase();
        let mut guard = self.entries.write().unwrap();
        if let Some(existing) = guard.iter().find(|e| e.cli_name == cli_lower) {
            return existing.id;
        }
        let id = DebugViewId(guard.len() as u32);
        guard.push(DebugViewDesc {
            id,
            cli_name: cli_lower,
            aliases: aliases.iter().map(|a| a.to_ascii_lowercase()).collect(),
            label: label.into(),
            legend: legend.into(),
        });
        id
    }

    pub fn describe(&self, id: DebugViewId) -> Option<DebugViewDesc> {
        self.entries.read().unwrap().get(id.0 as usize).cloned()
    }

    pub fn all(&self) -> Vec<DebugViewDesc> {
        self.entries.read().unwrap().clone()
    }

    pub fn parse_cli(&self, raw: &str) -> Option<DebugViewId> {
        let key = raw.to_ascii_lowercase();
        let guard = self.entries.read().unwrap();
        guard
            .iter()
            .find(|e| e.cli_name == key || e.aliases.iter().any(|a| a == &key))
            .map(|e| e.id)
    }

    pub fn next(&self, current: DebugViewId) -> DebugViewId {
        let guard = self.entries.read().unwrap();
        if guard.is_empty() {
            return DebugViewId::LIT;
        }
        let idx = (current.0 as usize + 1) % guard.len();
        guard[idx].id
    }

    pub fn cli_names_joined(&self) -> String {
        self.entries
            .read()
            .unwrap()
            .iter()
            .map(|e| e.cli_name.as_str())
            .collect::<Vec<_>>()
            .join("|")
    }
}

/// Access the process-global open [`DebugViewRegistry`].
pub fn debug_view_registry() -> &'static DebugViewRegistry {
    static REGISTRY: OnceLock<DebugViewRegistry> = OnceLock::new();
    REGISTRY.get_or_init(DebugViewRegistry::with_builtins)
}

#[cfg(test)]
mod debug_view_tests {
    use super::*;

    #[test]
    fn open_debug_view_registry_supports_builtins_and_custom_views() {
        let reg = DebugViewRegistry::with_builtins();
        assert_eq!(reg.parse_cli("clod"), Some(DebugViewId::CLOD));
        assert_eq!(reg.parse_cli("voxels"), Some(DebugViewId::VOXELS));
        assert_eq!(reg.parse_cli("invalid"), None);
        let custom = reg.register("rvt-tiles", "RVT", "RVT physical page heat", &["rvt"]);
        assert_eq!(custom.as_u32(), 8);
        assert_eq!(reg.parse_cli("rvt"), Some(custom));
        assert_eq!(reg.parse_cli("rvt-tiles"), Some(custom));
        assert_eq!(reg.next(DebugViewId::MOTION_VECTORS), custom);
        assert_eq!(reg.next(custom), DebugViewId::LIT);
    }
}

#[cfg(feature = "bridge")]
mod assets;
#[cfg(feature = "bridge")]
mod bridge;
#[cfg(feature = "bridge")]
pub use assets::*;
#[cfg(feature = "bridge")]
pub use bridge::*;
#[cfg(feature = "bridge")]
pub use engine_core::time::{FrameTime, TimeMode};
