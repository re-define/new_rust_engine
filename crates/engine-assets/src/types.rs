use crate::clod::{ClodPagingMeta, ClodPlantData, ClodStreams};
use crate::registry::Asset;
use engine_core::AssetHandle;
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum ColliderShape {
    Box { half_extents: [f32; 3] },
    Sphere { radius: f32 },
    CapsuleY { half_height: f32, radius: f32 },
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
