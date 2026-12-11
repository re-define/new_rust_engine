use crate::clod::{ClodPagingMeta, ClodPlantData, ClodStreams};
use crate::registry::Asset;
use engine_core::AssetHandle;
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Explicit asset-level geometry classification flags replacing brittle string-name heuristics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshFlags(pub u32);

impl MeshFlags {
    pub const NONE: Self = Self(0);
    /// Asset should be baked/streamed through the Unified Cluster DAG + 8-Way BVH + Mesh Shader pipeline.
    pub const DAG_ELIGIBLE: Self = Self(1 << 0);
    /// Asset is botanical foliage whose coarse DAG levels transition into SGGX `4×4×4` Voxel Clusters.
    pub const FOLIAGE_VOXEL_DAG: Self = Self(1 << 1);
    /// Asset is a traditional terrain heightfield chunk (rendered via traditional VS/FS + 16-bit prim_id).
    pub const TERRAIN_TRADITIONAL: Self = Self(1 << 2);
    /// Asset is an animated water surface / ribbon.
    pub const WATER: Self = Self(1 << 3);
    /// Asset is a low-poly HLOD proxy mesh (not re-baked into a multi-level DAG).
    pub const PROXY_HLOD: Self = Self(1 << 4);
    /// Marks that `flags` were explicitly authored so string-name fallbacks are bypassed.
    pub const EXPLICIT_SET: Self = Self(1 << 31);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for MeshFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Triangle mesh asset supporting static meshes, skinned meshes, and `.clod` v2 Cluster LOD + Voxel foliage.
#[derive(Clone, Debug)]
pub struct MeshAsset {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub flags: MeshFlags,
    pub clod_streams: Option<ClodStreams>,
    pub clod_paging: Option<ClodPagingMeta>,
    pub pages_path: Option<PathBuf>,
    pub plant: Option<ClodPlantData>,
}

impl Asset for MeshAsset {
    const TYPE_NAME: &'static str = "MeshAsset";
}

impl MeshAsset {
    pub fn compute_bounds(&mut self) {
        if self.positions.is_empty() {
            self.bounds_center = [0.0; 3];
            self.bounds_radius = 0.0;
            return;
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &p in &self.positions {
            let v = Vec3::from_array(p);
            min = min.min(v);
            max = max.max(v);
        }
        let center = (min + max) * 0.5;
        let mut r2 = 0.0f32;
        for &p in &self.positions {
            r2 = r2.max(Vec3::from_array(p).distance_squared(center));
        }
        self.bounds_center = center.to_array();
        self.bounds_radius = r2.sqrt();
    }
}

/// Rigged skeleton asset (loaded from glTF skin or SOMA rig).
#[derive(Clone, Debug)]
pub struct SkeletonAsset {
    pub name: String,
    pub joint_names: Vec<String>,
    pub parents: Vec<Option<u16>>,
    pub inverse_bind_matrices: Vec<Mat4>,
    pub bind_local_transforms: Vec<Mat4>,
}

impl Asset for SkeletonAsset {
    const TYPE_NAME: &'static str = "SkeletonAsset";
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShadingModel {
    Pbr = 0,
    Toon = 1,
    Foliage = 2,
    Water = 3,
    Emitter = 4,
    Terrain = 5,
}

/// Explicit, scene-agnostic per-material feature bitflags packed into `GpuMaterial.extra_slots.w`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterialFlags(pub u32);

impl MaterialFlags {
    pub const NONE: Self = Self(0);
    /// Two-sided geometry: flip geometric normal on backfaces for PBR/Toon; two-sided transmission for Foliage.
    pub const DOUBLE_SIDED: Self = Self(1 << 0);
    /// Receive generic world-space environmental top-coat deposition driven by `GpuWorldSurfaceParams`.
    pub const TOP_COAT: Self = Self(1 << 1);
    /// Procedural multi-part vertex-palette encoding `(ao, class)` in `uv.xy` (blends `vertex_palette_secondary` / `base_color` / `vertex_palette_tip`).
    pub const VERTEX_PALETTE: Self = Self(1 << 2);
    /// 4-layer world-space height/slope/strata triplanar terrain blending driven by `GpuWorldSurfaceParams`.
    pub const TRIPLANAR_LAYERS: Self = Self(1 << 3);
    /// Discrete 1D UV-index surface lookup table (`uv_lut_tex`: row 0 = sRGB albedo, row 1 = [_, roughness, metallic, _]).
    pub const UV_LUT: Self = Self(1 << 4);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for MaterialFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for MaterialFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Debug)]
pub struct MaterialAsset {
    pub name: String,
    pub shading: ShadingModel,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// Direct linear HDR radiance (no implicit multiplier in shaders).
    pub emissive: [f32; 3],
    pub alpha_cutoff: f32,
    pub flags: MaterialFlags,
    /// Per-material scale on world top-coat deposition (`MaterialFlags::TOP_COAT`).
    pub coat_strength: f32,
    pub albedo_tex: Option<AssetHandle<TextureAsset>>,
    /// Generic width-dynamic 2-row discrete UV lookup table texture (`MaterialFlags::UV_LUT`).
    pub uv_lut_tex: Option<AssetHandle<TextureAsset>>,
    pub normal_tex: Option<AssetHandle<TextureAsset>>,
    pub orm_tex: Option<AssetHandle<TextureAsset>>,
    /// Extra triplanar terrain layer textures (`MaterialFlags::TRIPLANAR_LAYERS`):
    /// A = top-coat layer, B = steep strata/vein layer, C = flat ground layer.
    pub detail_tex_a: Option<AssetHandle<TextureAsset>>,
    pub detail_tex_b: Option<AssetHandle<TextureAsset>>,
    pub detail_tex_c: Option<AssetHandle<TextureAsset>>,
    /// Secondary linear color for `MaterialFlags::VERTEX_PALETTE` (e.g. wood/bark when `uv.y < 0.25`).
    pub vertex_palette_secondary: [f32; 3],
    /// Tip/highlight linear color for `MaterialFlags::VERTEX_PALETTE` (`uv.y -> 1.0`).
    pub vertex_palette_tip: [f32; 3],
    /// Tip color blend weight (`0..1`) for `MaterialFlags::VERTEX_PALETTE`.
    pub vertex_palette_tip_blend: f32,
    /// Low-frequency world-space color variation amplitude for `MaterialFlags::VERTEX_PALETTE`.
    pub vertex_palette_variation: f32,
    /// Water foam albedo (`ShadingModel::Water`).
    pub water_foam_color: [f32; 3],
    /// Water foam blend strength (`ShadingModel::Water`).
    pub water_foam_strength: f32,
    /// Generic water wave & flow parameters (`ShadingModel::Water`):
    /// `[wave_speed, world_wave_amp, uv_flow_speed, uv_disp_amp]`.
    pub water_wave_params: [f32; 4],
}

impl Default for MaterialAsset {
    fn default() -> Self {
        Self {
            name: "DefaultMaterial".into(),
            shading: ShadingModel::Pbr,
            base_color: [0.8, 0.8, 0.8, 1.0],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            alpha_cutoff: 0.0,
            flags: MaterialFlags::NONE,
            coat_strength: 1.0,
            albedo_tex: None,
            uv_lut_tex: None,
            normal_tex: None,
            orm_tex: None,
            detail_tex_a: None,
            detail_tex_b: None,
            detail_tex_c: None,
            vertex_palette_secondary: [0.15, 0.10, 0.065],
            vertex_palette_tip: [0.55, 0.63, 0.71],
            vertex_palette_tip_blend: 0.0,
            vertex_palette_variation: 0.0,
            water_foam_color: [0.75, 0.85, 0.90],
            water_foam_strength: 0.35,
            water_wave_params: [1.0, 0.0, 0.0, 0.0],
        }
    }
}

impl Asset for MaterialAsset {
    const TYPE_NAME: &'static str = "MaterialAsset";
}

/// 128-byte scene-agnostic per-frame World Surface Parameter Collection (`GpuWorldSurfaceParams`).
/// Double-buffered per frame-in-flight slot in `DynamicFrameBuffers` (zero Frame N-1 overwrite race!).
/// Drives generic 4-layer triplanar terrain blending, world-space top-coat deposition, global wetness,
/// SVT residency mip bias, and frame `dt` with zero scene-specific constants in shaders.
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuWorldSurfaceParams {
    /// x: base_triplanar_scale, y: ground_triplanar_scale, z: coat_triplanar_scale, w: strata_triplanar_scale
    pub triplanar_scales: [f32; 4],
    /// x: coat_alt_min, y: coat_alt_max, z: coat_coverage (0 = disabled), w: base_normal_strength
    pub coat_altitude: [f32; 4],
    /// rgb: coat_tint, w: coat_roughness
    pub coat_tint_rough: [f32; 4],
    /// rgb: strata_tint, w: strata_strength (0 = disabled)
    pub strata_tint_strength: [f32; 4],
    /// x: strata_alt_min, y: strata_alt_max, z: strata_slope_min, w: strata_slope_max
    pub strata_mask_params: [f32; 4],
    /// x: ground_alt_fade_start, y: ground_alt_fade_end, z: ground_slope_min, w: ground_slope_max
    pub ground_mask_params: [f32; 4],
    /// rgb: ground_tint, w: prop_coat_alt_min
    pub ground_tint_prop_alt: [f32; 4],
    /// x: global_wetness (0..1), y: prop_coat_alt_max, z: svt_residency_mip_bias, w: delta_time_s
    pub weather_and_globals: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuWorldSurfaceParams>() == 128);

impl Default for GpuWorldSurfaceParams {
    fn default() -> Self {
        Self {
            triplanar_scales: [0.06, 0.08, 0.07, 0.05],
            coat_altitude: [0.0, 100.0, 0.0, 1.0],
            coat_tint_rough: [0.90, 0.90, 0.90, 0.45],
            strata_tint_strength: [1.0, 1.0, 1.0, 0.0],
            strata_mask_params: [0.0, 100.0, 0.50, 0.85],
            ground_mask_params: [100.0, 200.0, 0.65, 0.88],
            ground_tint_prop_alt: [1.0, 1.0, 1.0, 0.0],
            weather_and_globals: [0.0, 50.0, 0.0, 1.0 / 60.0],
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextureAsset {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub srgb: bool,
    pub rgba8: Vec<u8>,
}

impl Asset for TextureAsset {
    const TYPE_NAME: &'static str = "TextureAsset";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ColliderShape {
    Box { half_extents: [f32; 3] },
    Sphere { radius: f32 },
    CapsuleY { half_height: f32, radius: f32 },
    ConvexHull { points: Vec<[f32; 3]> },
    TriMesh {
        vertices: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
    },
    HeightField {
        nrows: usize,
        ncols: usize,
        heights: Vec<f32>,
        scale: [f32; 3],
    },
    Compound {
        parts: Vec<([f32; 3], [f32; 4], Box<ColliderShape>)>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhysicsProxyAsset {
    pub name: String,
    pub shape: ColliderShape,
    pub mass: f32,
    pub friction: f32,
    pub restitution: f32,
}

impl Asset for PhysicsProxyAsset {
    const TYPE_NAME: &'static str = "PhysicsProxyAsset";
}
