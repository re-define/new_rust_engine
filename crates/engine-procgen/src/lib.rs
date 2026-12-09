//! Pure-Rust High-Precision Procedural Asset & World Authoring Suite (`engine-procgen`):
//! - `foliage`: Botanical 3D conifer/deciduous tree generator inspired by UE 5.6/5.7 Procedural
//!   Vegetation Editor + Nanite Assemblies + Nanite Skinning (true 3D branches & needle fronds,
//!   zero alpha cards, automatic 4-bone hierarchical skeletal wind rigging, procedural PBR bark/needles).
//! - `geology`: High-precision 3D Voronoi brittle-fracture & dipping-strata cliff/ironstone/boulder
//!   generator with baked tangent Normal, Curvature, Cavity AO, and 16-bit Height/Displacement maps.
//! - `baker`: Nanite-style Morton-ordered Meshlet Clusterizer (64–128 tris/cluster) + 4×4×4 64-bit
//!   Sparse Voxel Brick encoder + 64 KiB CRC32 `.pages`/`.index` virtual geometry package baker.
//! - `biome`: Declarative UE5-PCG-inspired ecological biome scatter evaluator (elevation, slope,
//!   curvature, shoreline distance, and crown-competition exclusion radius).

pub mod baker;
pub mod biome;
pub mod foliage;
pub mod geology;

pub use baker::{
    BakedVirtualGeometry, GpuMeshletCluster, SparseVoxelBrick4x4x4, bake_cluster_lod_and_voxels,
    write_virtual_pages_package,
};
pub use biome::{BiomeLayerRule, PcgPlacement, evaluate_pcg_chunk};
pub use foliage::{
    FoliageRecipe, GeneratedFoliageAssembly, GeneratedFoliageAsset, TreeSpecies,
    generate_conifer_assembly, generate_high_precision_tree,
};
pub use geology::{
    GeneratedRockAsset, GeologyRecipe, RockKind, generate_high_precision_rock,
};
