//! Backend-agnostic scene project catalog, asset provenance, and floating Asset Preview
//! sub-window data transfer types shared across `engine-sim`, `engine-runtime`, and `engine-ui`.

use engine_core::AssetId;
use std::path::PathBuf;
use std::sync::Arc;

/// Where an asset loaded in the current scene originates relative to the active scene project folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AssetOriginKind {
    /// Stored inside the active scene project folder (e.g. `<scene_dir>/assets/...`).
    Local,
    /// Referenced from an external directory or shared kit outside the active scene folder.
    External,
    /// Generated procedurally in memory by the scene builder (no backing file on disk).
    #[default]
    Procedural,
}

impl AssetOriginKind {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Local => "LOCAL",
            Self::External => "EXT",
            Self::Procedural => "PROC",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::External => "External",
            Self::Procedural => "Procedural",
        }
    }
}

/// Asset category shown in the Studio Asset Manager and Preview Sub-Window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetCategory {
    #[default]
    Mesh,
    Material,
    Texture,
    Skeleton,
}

impl AssetCategory {
    pub const ALL: [Self; 4] = [Self::Mesh, Self::Material, Self::Texture, Self::Skeleton];

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Mesh => "MESH",
            Self::Material => "MAT",
            Self::Texture => "TEX",
            Self::Skeleton => "SKEL",
        }
    }

    pub const fn plural_label(self) -> &'static str {
        match self {
            Self::Mesh => "Meshes",
            Self::Material => "Materials",
            Self::Texture => "Textures",
            Self::Skeleton => "Skeletons",
        }
    }
}

/// One discoverable scene project folder (containing `scene.json` or an alternate manifest like `combat.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneProjectEntry {
    pub title: String,
    pub builder: String,
    pub directory: PathBuf,
    pub manifest_path: PathBuf,
    pub npcs: usize,
    pub declared_assets: usize,
    pub is_active: bool,
}

/// Summary row for one asset present in the currently loaded scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneAssetSummary {
    pub id: AssetId,
    pub key: String,
    pub display_name: String,
    pub category: AssetCategory,
    pub origin: AssetOriginKind,
    /// Resolved backing disk path if this asset came from disk (local or external).
    pub source_path: Option<PathBuf>,
    /// Short display path (relative to scene folder for `Local`, full/short path for `External`).
    pub display_path: Option<String>,
    /// Non-empty when declared in the project's `scene.json` `assets` array (removable from UI).
    pub manifest_asset_id: Option<String>,
    /// Usage count in the active scene (instances for Mesh/Material/Skeleton, referencing materials for Texture).
    pub usage_count: u32,
    /// Technical summary (e.g. `12,480 tris · R=2.4m · DAG` or `1024×1024 sRGB`).
    pub detail_line: String,
    /// Representative scene material automatically paired when previewing a `Mesh`.
    pub preview_material_id: Option<AssetId>,
    pub preview_material_name: Option<String>,
    pub file_exists: bool,
}

/// Authoritative Scene Project & Asset Manager snapshot published in [`crate::TelemetrySections`].
#[derive(Clone, Debug, Default)]
pub struct SceneProjectSnapshot {
    pub revision: u64,
    pub active_title: String,
    pub active_builder: String,
    pub active_directory: PathBuf,
    pub active_manifest: PathBuf,
    pub scenes_root: PathBuf,
    pub asset_roots: Vec<PathBuf>,
    pub discovered_scenes: Vec<SceneProjectEntry>,
    pub assets: Arc<[SceneAssetSummary]>,
    pub manifest_dirty: bool,
    pub status_message: Option<String>,
    pub last_error: Option<String>,
}

/// Mesh & Material handles bound to the currently selected entity in World Partition Inspector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectedEntityAssets {
    pub mesh: Option<AssetId>,
    pub material: Option<AssetId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssetPreviewMode {
    #[default]
    Shaded,
    Wireframe,
    Normals,
    Albedo,
    UvChecker,
}

impl AssetPreviewMode {
    pub const ALL: [Self; 5] = [
        Self::Shaded,
        Self::Wireframe,
        Self::Normals,
        Self::Albedo,
        Self::UvChecker,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Shaded => "Shaded",
            Self::Wireframe => "Wire",
            Self::Normals => "Normals",
            Self::Albedo => "Albedo",
            Self::UvChecker => "UV",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewLightPreset {
    #[default]
    Studio,
    Outdoor,
    WarmKey,
    Rim,
}

impl PreviewLightPreset {
    pub const ALL: [Self; 4] = [Self::Studio, Self::Outdoor, Self::WarmKey, Self::Rim];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Outdoor => "Outdoor",
            Self::WarmKey => "Warm",
            Self::Rim => "Rim",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextureChannelMode {
    #[default]
    Rgba,
    Rgb,
    Alpha,
    Red,
    Green,
    Blue,
}

impl TextureChannelMode {
    pub const ALL: [Self; 6] = [
        Self::Rgba,
        Self::Rgb,
        Self::Alpha,
        Self::Red,
        Self::Green,
        Self::Blue,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Rgba => "RGBA",
            Self::Rgb => "RGB",
            Self::Alpha => "A",
            Self::Red => "R",
            Self::Green => "G",
            Self::Blue => "B",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MaterialShapeMode {
    #[default]
    Sphere,
    Cube,
    Plane,
}

impl MaterialShapeMode {
    pub const ALL: [Self; 3] = [Self::Sphere, Self::Cube, Self::Plane];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sphere => "Sphere",
            Self::Cube => "Cube",
            Self::Plane => "Plane",
        }
    }
}

/// Interactive camera & shading parameters sent from the Asset Preview sub-window to the preview worker.
#[derive(Clone, Debug, PartialEq)]
pub struct AssetPreviewRequest {
    pub seq: u64,
    pub asset_id: AssetId,
    pub category: AssetCategory,
    pub material_override: Option<AssetId>,
    pub width: u32,
    pub height: u32,
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub mode: AssetPreviewMode,
    pub light: PreviewLightPreset,
    pub tex_channel: TextureChannelMode,
    pub mat_shape: MaterialShapeMode,
    pub show_grid: bool,
}

/// Rendered BGRA8 image & inspection details returned asynchronously to the Asset Preview sub-window.
#[derive(Clone, Debug)]
pub struct AssetPreviewFrame {
    pub seq: u64,
    pub asset_id: AssetId,
    pub category: AssetCategory,
    pub width: u32,
    pub height: u32,
    pub bgra8: Vec<u8>,
    pub stats_lines: Vec<String>,
}
