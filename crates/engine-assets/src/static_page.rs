//! Pure, zero-ECS static rendering & HLOD page contracts shared across `engine-world`,
//! `engine-render-api`, `engine-render-core`, and `engine-sim`.
//!
//! Keeping these POD / immutable page descriptors at Layer 1A (`engine-assets`) lets
//! `engine-render-core` and all `render-*` feature crates drop `engine-world` completely.

use crate::MeshAsset;
use bytemuck::{Pod, Zeroable};
use engine_core::{AssetId, EntityTags};
use glam::{DVec3, Mat4, Vec3};
use std::sync::Arc;

#[inline]
pub fn pack_unorm8x4(c: [f32; 4]) -> u32 {
    let r = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let g = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let b = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let a = (c[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    r | (g << 8) | (b << 16) | (a << 24)
}

#[inline]
pub fn mat4_to_rows3(m: Mat4) -> [[f32; 4]; 3] {
    [
        [m.x_axis.x, m.y_axis.x, m.z_axis.x, m.w_axis.x],
        [m.x_axis.y, m.y_axis.y, m.z_axis.y, m.w_axis.y],
        [m.x_axis.z, m.y_axis.z, m.z_axis.z, m.w_axis.z],
    ]
}

/// Geometry submission policy attached to mesh/assembly entities and static pages.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Default,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum GeometryMode {
    #[default]
    Auto,
    Traditional,
    ClusterLod,
}

/// Per-entity or per-page cluster-LOD rendering policy.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ClusterGeometryComponent {
    pub mode: GeometryMode,
    pub allow_voxel_fallback: bool,
}

impl ClusterGeometryComponent {
    pub fn from_tags(tags: EntityTags) -> Self {
        let mode = if tags.contains(EntityTags::TRADITIONAL_MESH) {
            GeometryMode::Traditional
        } else if tags.contains(EntityTags::CLUSTER_LOD) {
            GeometryMode::ClusterLod
        } else {
            GeometryMode::Auto
        };
        Self {
            mode,
            ..Default::default()
        }
    }
}

impl Default for ClusterGeometryComponent {
    fn default() -> Self {
        Self {
            mode: GeometryMode::Auto,
            allow_voxel_fallback: true,
        }
    }
}

/// Optional companion registered under a FastGeo foliage mesh ID.
/// Rasterization and VSM use the original mesh at all distances. Ray queries
/// use a projection with the same local frame, joint palette and bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoliageGeometry {
    pub ray_mesh: AssetId,
    pub ray_material: AssetId,
    /// Local +Y length of a dense canopy in metres. Zero uses ordinary error control.
    pub canopy_height_m: u8,
}

impl crate::Asset for FoliageGeometry {
    const TYPE_NAME: &'static str = "FoliageGeometry";
}

/// High bit set on `StaticPage::id` for zero-entity `FastGeoStaticCluster` pages so they
/// share the persistent GPU `Blocks` slot allocator and parallel `RayScene` static emitter
/// without colliding with `StaticScene` HLOD page directory indices.
pub const FAST_GEO_PAGE_BIT: u32 = 1 << 31;

/// Maximum positive axis scale extracted from an affine `Mat4` (clamped `>= 0.01`).
pub fn max_scale(m: Mat4) -> f32 {
    m.x_axis
        .length_squared()
        .max(m.y_axis.length_squared())
        .max(m.z_axis.length_squared())
        .sqrt()
        .max(0.01)
}

/// Transform and sphere relative to the block origin. Assets, draw flags,
/// shadow policy, and spatial ownership are stored once on the block.
#[derive(Clone, Copy, Debug, Pod, Zeroable, serde::Serialize, serde::Deserialize)]
#[repr(C)]
pub struct StaticRow {
    pub model: [[f32; 4]; 3],
    pub bounds: [f32; 4],
    pub radius_floor: f32,
    pub wind_offset: u32,
}
const _: () = assert!(std::mem::size_of::<StaticRow>() == 72);

impl StaticRow {
    pub fn model_at(&self, delta: DVec3) -> Mat4 {
        let [x, y, z] = self.model;
        let mut m = Mat4::from_cols_array_2d(&[x, y, z, [0., 0., 0., 1.]]).transpose();
        m.w_axis += (delta.as_vec3()).extend(0.);
        m
    }

    pub fn center(&self) -> Vec3 {
        Vec3::from_slice(&self.bounds)
    }

    pub fn from_model(model: Mat4, mesh: &MeshAsset, floor: f32, wind_offset: u32) -> Self {
        let center = model.transform_point3(Vec3::from_array(mesh.bounds_center));
        let radius = (max_scale(model) * mesh.bounds_radius).max(floor);
        Self {
            model: mat4_to_rows3(model),
            bounds: center.extend(radius).to_array(),
            radius_floor: floor,
            wind_offset,
        }
    }
}

/// Immutable, spatially partitioned batch of homogeneous static geometry rows.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct StaticPage {
    pub id: u32,
    pub origin: DVec3,
    pub mesh: AssetId,
    pub material: AssetId,
    /// Resolved at FastGeo mount. Cooked static directories do not contain FastGeo pages.
    #[serde(skip)]
    pub foliage: Option<FoliageGeometry>,
    pub tint: u32,
    pub policy: ClusterGeometryComponent,
    pub wind: bool,
    pub cast_shadow: bool,
    pub far_shadow: bool,
    pub horizon: bool,
    pub rows: Box<[StaticRow]>,
    /// Original render pages represented by this merged block. Empty for originals.
    pub sources: Box<[u32]>,
    pub original_rows: u32,
    pub center: DVec3,
    pub radius: f32,
    pub max_scale: f32,
}

impl StaticPage {
    pub fn ray_mesh(&self) -> AssetId {
        self.foliage.map_or(self.mesh, |f| f.ray_mesh)
    }

    pub fn ray_material(&self) -> AssetId {
        self.foliage.map_or(self.material, |f| f.ray_material)
    }

    /// Leaves represented by this page in its immutable static directory.
    /// An original covers itself, an aggregate covers each source once.
    pub fn source_ids(&self) -> &[u32] {
        if self.is_aggregate() {
            &self.sources
        } else {
            std::slice::from_ref(&self.id)
        }
    }

    pub fn is_aggregate(&self) -> bool {
        !self.sources.is_empty()
    }

    #[inline]
    pub fn is_fast_geo(&self) -> bool {
        (self.id & FAST_GEO_PAGE_BIT) != 0
    }

    /// Returns true if any row in this static page has a negative-determinant (mirrored) 3×3 transform.
    pub fn has_mirrored_rows(&self) -> bool {
        self.rows.iter().any(|r| {
            let r0 = Vec3::new(r.model[0][0], r.model[0][1], r.model[0][2]);
            let r1 = Vec3::new(r.model[1][0], r.model[1][1], r.model[1][2]);
            let r2 = Vec3::new(r.model[2][0], r.model[2][1], r.model[2][2]);
            r0.cross(r1).dot(r2) < 0.0
        })
    }
}

/// Screen-door crossfade transition table emitted for HLOD cutovers and residency horizon fades.
#[derive(Default, Clone)]
pub struct StaticOverlap {
    /// False when blending into empty space at the streaming horizon.
    pub paired: bool,
    /// Page index in the target snapshot and its complementary coverage code.
    pub incoming: Vec<(usize, u8)>,
    pub outgoing: Vec<(Arc<StaticPage>, u8)>,
}

/// Per-frame HLOD representation traversal counters.
#[derive(Default, Clone, Copy, Debug)]
pub struct RepresentationStats {
    pub visited: u32,
    pub visible_leaves: u32,
    pub aggregates: u32,
    pub originals: u32,
    pub prewarm: u32,
    pub switches: u32,
    /// Number of HLOD transitions held on the previous cut awaiting GPU residency warmup.
    pub warmup_held: u32,
}

/// Page numbers are local to one immutable directory. A weak token prevents
/// allocator address reuse without keeping old geometry or mesh leases alive.
#[derive(Clone, Debug, Default)]
pub struct StaticDirectoryStamp(Option<std::sync::Weak<[Arc<StaticPage>]>>);

impl StaticDirectoryStamp {
    pub fn matches(&self, directory: &Arc<[Arc<StaticPage>]>) -> bool {
        self.0
            .as_ref()
            .is_some_and(|old| std::ptr::eq(old.as_ptr(), Arc::as_ptr(directory)))
    }
}

/// Immutable per-frame static & HLOD page selection crossing Game Thread -> Render Thread.
#[derive(Default, Clone)]
pub struct StaticFrame {
    /// Keep this frame's immutable page directory alive across edits. A ray
    /// pass can resolve an aggregate to its original placements without a
    /// second per-frame copy of the instance stream.
    pub directory: Arc<[Arc<StaticPage>]>,
    /// Pins decoded archive geometry through submission, including outgoing fades.
    pub archive_meshes: std::collections::HashMap<AssetId, Arc<crate::StreamedMeshLease>>,
    /// Distant HLOD / representation static pages (indexed by `Handoffs` and `RepresentationIndex`).
    pub pages: Vec<Arc<StaticPage>>,
    /// Zero-entity `FastGeoStaticCluster` pages sharing the persistent GPU `Blocks` slot allocator
    /// and multi-threaded `RayScene` static emitter (`page.id & FAST_GEO_PAGE_BIT != 0`).
    pub fast_geo_pages: Vec<Arc<StaticPage>>,
    pub prewarm: Vec<Arc<StaticPage>>,
    /// Per-prewarm-page UE 5.10 screen-pixel & VT mip sizing `(screen_pixels, vt_requested_pixels)`.
    pub prewarm_sizing: Vec<(f32, f32)>,
    pub overlap: Option<Box<StaticOverlap>>,
    pub boundary: Option<Box<StaticOverlap>>,
    /// A visibility-only fade was shortened to respect the presentation budget.
    pub clipped_transitions: bool,
    pub row_count: usize,
    pub stats: RepresentationStats,
    pub fallback_pages: u32,
    pub wind: Option<(u32, u32)>,
}

impl StaticFrame {
    pub fn directory_stamp(&self) -> StaticDirectoryStamp {
        StaticDirectoryStamp(Some(Arc::downgrade(&self.directory)))
    }

    pub fn valid_wind(&self, uploaded: usize) -> Option<(u32, u32)> {
        let palette = (crate::FOLIAGE_WIND_VARIANTS * crate::FOLIAGE_BONE_COUNT) as u32;
        self.wind.filter(|&(a, b)| {
            a.max(b).saturating_add(palette) as usize
                <= uploaded.min(engine_gpu_abi::GPU_MAX_SKIN_MATRICES)
        })
    }

    /// Iterate just one side of each cut. Prewarm pages only prepare mesh
    /// templates and the optional screen-door overlap never enters the TLAS.
    pub fn sources<'a>(&'a self, page: &'a StaticPage) -> impl Iterator<Item = &'a StaticPage> {
        let ids = page.source_ids();
        ids.iter().map(|&id| self.directory[id as usize].as_ref())
    }
}
