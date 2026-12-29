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

/// Open, extensible Look-Dev & renderer debug visualization identifier (`0..=7` built-in,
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
        debug_view_registry()
            .map_desc(self, |d| d.label.clone())
            .unwrap_or_else(|| format!("View {}", self.0))
    }

    pub fn legend(self) -> String {
        debug_view_registry()
            .map_desc(self, |d| d.legend.clone())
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

    /// The first registration owns its CLI name and aliases.
    pub fn register(
        &self,
        cli_name: impl Into<String>,
        label: impl Into<String>,
        legend: impl Into<String>,
        aliases: &[&str],
    ) -> DebugViewId {
        let cli_lower = cli_name.into().to_ascii_lowercase();
        let label = label.into();
        let legend = legend.into();
        let mut entries = self.entries.write().unwrap();
        if let Some(id) = Self::lookup(&entries, &cli_lower) {
            return id;
        }
        let id = DebugViewId(entries.len() as u32);
        let aliases = aliases
            .iter()
            .filter(|alias| Self::lookup(&entries, alias).is_none())
            .map(|alias| alias.to_ascii_lowercase())
            .collect();
        entries.push(DebugViewDesc {
            id,
            cli_name: cli_lower,
            aliases,
            label,
            legend,
        });
        id
    }

    fn lookup(entries: &[DebugViewDesc], key: &str) -> Option<DebugViewId> {
        entries
            .iter()
            .find(|e| {
                e.cli_name.eq_ignore_ascii_case(key)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(key))
            })
            .map(|e| e.id)
    }

    fn map_desc<T>(&self, id: DebugViewId, f: impl FnOnce(&DebugViewDesc) -> T) -> Option<T> {
        let entries = self.entries.read().unwrap();
        entries.get(id.0 as usize).map(f)
    }

    pub fn describe(&self, id: DebugViewId) -> Option<DebugViewDesc> {
        self.map_desc(id, Clone::clone)
    }

    pub fn all(&self) -> Vec<DebugViewDesc> {
        self.entries.read().unwrap().clone()
    }

    pub fn parse_cli(&self, raw: &str) -> Option<DebugViewId> {
        Self::lookup(&self.entries.read().unwrap(), raw)
    }

    pub fn next(&self, current: DebugViewId) -> DebugViewId {
        let guard = self.entries.read().unwrap();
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
        let custom = reg.register(
            "rvt-tiles",
            "RVT",
            "RVT physical page heat",
            &["rvt", "LoD"],
        );
        assert_eq!(reg.parse_cli("LOD"), Some(DebugViewId::CLOD));
        assert_eq!(reg.register("RVT", "duplicate", "", &[]), custom);
        assert_eq!(reg.describe(custom).unwrap().aliases, ["rvt"]);
        assert_eq!(custom.as_u32(), 8);
        assert_eq!(reg.parse_cli("rvt"), Some(custom));
        assert_eq!(reg.parse_cli("rvt-tiles"), Some(custom));
        assert_eq!(reg.next(DebugViewId::MOTION_VECTORS), custom);
        assert_eq!(reg.next(custom), DebugViewId::LIT);
    }
}

#[cfg(feature = "catalog")]
mod assets;
#[cfg(feature = "bridge")]
mod bridge;
#[cfg(feature = "bridge")]
mod timeline;
#[cfg(feature = "catalog")]
pub use assets::*;
#[cfg(feature = "bridge")]
pub use bridge::*;
#[cfg(feature = "bridge")]
pub use engine_core::time::{FrameTime, TimeMode};
#[cfg(feature = "bridge")]
pub use timeline::*;
