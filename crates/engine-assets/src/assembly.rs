//! UE 5.7-Style Modular **Nanite Assemblies** (`assembly.rs`).
//!
//! Inspired by Unreal Engine 5.7 `FNaniteAssemblyBuilder` / `NaniteAssemblyRootAPI`:
//! - Complex hero foliage & architectural assets are composed of a small set of reusable
//!   **Assembly Parts** (e.g. 1 trunk + 3 reusable 3D branch/frond clusters), each baked ONCE
//!   into a Cluster DAG + 8-Way BVH + Multi-Level `4×4×4` Sparse Voxel Bricks!
//! - A lightweight `Vec<AssemblyPartPlacement>` places dozens of part micro-instances around the
//!   assembly root, each carrying its local transform and hierarchical skeletal wind `bone_index`
//!   (ZERO WPO!), achieving 6×–12× unique geometry & DAG VRAM compression!

use crate::registry::Asset;
use crate::types::{MaterialAsset, MeshAsset};
use engine_core::AssetHandle;
use glam::Mat4;

/// A single unique reusable geometric sub-component inside a `NaniteAssemblyAsset`.
#[derive(Clone, Debug)]
pub struct NaniteAssemblyPart {
    pub name: String,
    pub mesh: AssetHandle<MeshAsset>,
    pub material: AssetHandle<MaterialAsset>,
    pub is_foliage: bool,
    pub triangle_count: u32,
}

/// Lightweight micro-instance placement of a `NaniteAssemblyPart` inside the assembly's local space.
#[derive(Clone, Copy, Debug)]
pub struct AssemblyPartPlacement {
    pub part_index: u32,
    pub local_transform: Mat4,
    /// Dominant hierarchical skeletal wind bone (`0..3`, zero WPO!).
    pub bone_index: u32,
    pub tint: [f32; 4],
}

/// Modular Nanite Assembly asset storing shared parts + micro-instance placements.
#[derive(Clone, Debug)]
pub struct NaniteAssemblyAsset {
    pub name: String,
    pub parts: Vec<NaniteAssemblyPart>,
    pub placements: Vec<AssemblyPartPlacement>,
    pub bounds_radius: f32,
}

impl Asset for NaniteAssemblyAsset {
    const TYPE_NAME: &'static str = "NaniteAssemblyAsset";
}

impl NaniteAssemblyAsset {
    /// Total unique triangles stored once in GPU DAG/BVH VRAM across all distinct parts.
    pub fn unique_triangles(&self) -> u32 {
        self.parts.iter().map(|p| p.triangle_count).sum()
    }

    /// Total effective triangles projected into the world across all micro-instance placements.
    pub fn effective_triangles(&self) -> u32 {
        self.placements
            .iter()
            .filter_map(|pl| self.parts.get(pl.part_index as usize))
            .map(|p| p.triangle_count)
            .sum()
    }

    /// Memory compression ratio (`effective_triangles / unique_triangles`, typically 6×–12× for trees!).
    pub fn compression_ratio(&self) -> f32 {
        let u = self.unique_triangles().max(1) as f32;
        self.effective_triangles() as f32 / u
    }
}
