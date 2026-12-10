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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutlineMode {
    Off = 0,
    Hull = 1,
    Image = 2,
}

#[derive(Clone, Debug)]
pub struct MaterialAsset {
    pub name: String,
    pub shading: ShadingModel,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub outline: OutlineMode,
    pub albedo_tex: Option<AssetHandle<TextureAsset>>,
    pub surface_palette_tex: Option<AssetHandle<TextureAsset>>,
    pub normal_tex: Option<AssetHandle<TextureAsset>>,
    pub orm_tex: Option<AssetHandle<TextureAsset>>,
    /// Extra biome textures (used by Tri-planar Alpine Terrain: A=Snow, B=Red Ironstone Cliff, C=Forest Floor).
    pub detail_tex_a: Option<AssetHandle<TextureAsset>>,
    pub detail_tex_b: Option<AssetHandle<TextureAsset>>,
    pub detail_tex_c: Option<AssetHandle<TextureAsset>>,
    /// Enables Alpine Tri-Planar terrain blending, glacial fjord water ripples, or voxel foliage AO shading.
    pub alpine_biome: bool,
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
            double_sided: false,
            outline: OutlineMode::Off,
            albedo_tex: None,
            surface_palette_tex: None,
            normal_tex: None,
            orm_tex: None,
            detail_tex_a: None,
            detail_tex_b: None,
            detail_tex_c: None,
            alpine_biome: false,
        }
    }
}

impl Asset for MaterialAsset {
    const TYPE_NAME: &'static str = "MaterialAsset";
}

/// Dynamic parameter override value for UE-style `MaterialInstanceAsset` inheritance.
#[derive(Clone, Debug)]
pub enum MaterialParamValue {
    Scalar(f32),
    Vector([f32; 4]),
    Texture(AssetHandle<TextureAsset>),
}

/// UE-style `MaterialInstanceConstant` / `MaterialInstanceDynamic`: inherits from a parent
/// `MaterialAsset` and overrides only changed scalar/vector/texture parameters without
/// duplicating shaders or material graphs!
#[derive(Clone, Debug)]
pub struct MaterialInstanceAsset {
    pub name: String,
    pub parent: AssetHandle<MaterialAsset>,
    pub base_color_override: Option<[f32; 4]>,
    pub metallic_override: Option<f32>,
    pub roughness_override: Option<f32>,
    pub emissive_override: Option<[f32; 3]>,
    pub albedo_tex_override: Option<AssetHandle<TextureAsset>>,
    pub normal_tex_override: Option<AssetHandle<TextureAsset>>,
    pub orm_tex_override: Option<AssetHandle<TextureAsset>>,
    pub scalar_params: std::collections::HashMap<String, f32>,
    pub vector_params: std::collections::HashMap<String, [f32; 4]>,
}

impl MaterialInstanceAsset {
    pub fn new(name: impl Into<String>, parent: AssetHandle<MaterialAsset>) -> Self {
        Self {
            name: name.into(),
            parent,
            base_color_override: None,
            metallic_override: None,
            roughness_override: None,
            emissive_override: None,
            albedo_tex_override: None,
            normal_tex_override: None,
            orm_tex_override: None,
            scalar_params: std::collections::HashMap::new(),
            vector_params: std::collections::HashMap::new(),
        }
    }

    /// Resolve this instance against its parent `MaterialAsset` into a concrete `MaterialAsset`.
    pub fn resolve(&self, assets: &crate::registry::AssetRegistry) -> MaterialAsset {
        let mut mat = assets
            .get(self.parent)
            .map(|m| (*m).clone())
            .unwrap_or_default();
        mat.name = self.name.clone();
        if let Some(c) = self.base_color_override {
            mat.base_color = c;
        }
        if let Some(m) = self.metallic_override {
            mat.metallic = m;
        }
        if let Some(r) = self.roughness_override {
            mat.roughness = r;
        }
        if let Some(e) = self.emissive_override {
            mat.emissive = e;
        }
        if let Some(t) = self.albedo_tex_override {
            mat.albedo_tex = Some(t);
        }
        if let Some(t) = self.normal_tex_override {
            mat.normal_tex = Some(t);
        }
        if let Some(t) = self.orm_tex_override {
            mat.orm_tex = Some(t);
        }
        mat
    }
}

impl Asset for MaterialInstanceAsset {
    const TYPE_NAME: &'static str = "MaterialInstanceAsset";
}

/// 128-byte UE-style `MaterialParameterCollection` (MPC) GPU Uniform Buffer (BDA-addressed).
/// Replaces hardcoded alpine/biome/water/foliage shader constants with live data-driven parameters!
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuMaterialParamCollection {
    /// x: rock_triplanar_scale, y: ground_triplanar_scale, z: snow_triplanar_scale, w: snow_altitude_min
    pub terrain_scales: [f32; 4],
    /// x: snow_altitude_max, y: snow_coverage_scale, z: cliff_vein_strength, w: normal_strength_rock
    pub terrain_snow: [f32; 4],
    /// rgb: snow_tint, w: snow_roughness
    pub snow_tint_rough: [f32; 4],
    /// rgb: red_cliff_tint, w: global_wetness (0..1)
    pub cliff_tint_wetness: [f32; 4],
    /// rgb: water_deep_color, w: water_wave_speed_scale
    pub water_deep_speed: [f32; 4],
    /// rgb: water_foam_color, w: water_foam_strength
    pub water_foam_params: [f32; 4],
    /// rgb: foliage_bark_color, w: foliage_frost_blend
    pub foliage_bark_frost: [f32; 4],
    /// x: foliage_var_strength, y: emitter_boost, z: svt_residency_mip_bias, w: frame_jitter_seed
    pub misc_globals: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuMaterialParamCollection>() == 128);

impl Default for GpuMaterialParamCollection {
    fn default() -> Self {
        Self {
            terrain_scales: [0.055, 0.085, 0.070, 45.0],
            terrain_snow: [185.0, 1.0, 0.86, 1.05],
            snow_tint_rough: [0.92, 0.95, 1.00, 0.34],
            cliff_tint_wetness: [1.22, 0.50, 0.38, 0.0],
            water_deep_speed: [0.025, 0.115, 0.165, 1.0],
            water_foam_params: [0.58, 0.70, 0.78, 0.28],
            foliage_bark_frost: [0.15, 0.10, 0.065, 0.48],
            misc_globals: [0.28, 3.2, 0.0, 0.0],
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

/// Optional photometric IES profile asset attachable to Light entities.
#[derive(Clone, Debug)]
pub struct IesProfileAsset {
    pub name: String,
    pub samples: Vec<f32>,
}

impl Asset for IesProfileAsset {
    const TYPE_NAME: &'static str = "IesProfileAsset";
}
