//! Pure-Rust High-Precision Procedural Asset & World Authoring Suite (`engine-procgen`):
//! - `foliage`: Botanical 3D conifer/deciduous tree generator inspired by UE 5.6/5.7 Procedural
//!   Vegetation Editor + Nanite Assemblies + Nanite Skinning (true 3D branches & needle fronds,
//!   zero alpha cards, automatic 12-bone hierarchical skeletal wind rigging, procedural PBR bark/needles).
//! - `geology`: High-precision 3D Voronoi brittle-fracture & dipping-strata cliff/ironstone/boulder
//!   generator with baked tangent Normal, Curvature, Cavity AO, and 16-bit Height/Displacement maps.
//! - `baker`: Unified UE 5.7+ Mixed Tri+Voxel SGGX Cluster DAG (`.ndag` v12) + 64 KiB / 128 KiB CRC32
//!   offline virtual geometry baker (directly unified onto `engine_assets::dag_bvh`).
//! - `biome`: Declarative UE5-PCG-inspired ecological biome scatter evaluator (elevation, slope,
//!   curvature, shoreline distance, and crown-competition exclusion radius).

pub mod baker;
pub mod biome;
pub mod foliage;
pub mod geology;
pub mod higen;
mod pbr;
mod rng;

pub use baker::{BakedVirtualGeometry, bake_cluster_lod_and_voxels};
pub use biome::{
    BiomeEvaluationOptions, BiomeLayerRule, Grid, PcgChunk, PcgPlacement, PointPattern, Scatter,
    evaluate_pcg_chunk, evaluate_pcg_chunk_ex,
};
pub use foliage::{
    FoliageRecipe, GeneratedFoliageAssembly, GeneratedFoliageAsset, TreeSpecies,
    generate_conifer_assembly, generate_high_precision_tree,
};
pub use geology::{GeneratedRockAsset, GeologyRecipe, RockKind, generate_high_precision_rock};
pub use higen::{
    HiGenBatch, HiGenCellKey, HiGenConfig, HiGenDelta, HiGenScheduler, HiGenStats, HiGenTier,
};
