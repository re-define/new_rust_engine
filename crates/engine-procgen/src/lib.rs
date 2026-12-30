//! Pure-Rust Procedural World Scatter & Hierarchical Runtime Generation (`engine-procgen`):
//! - `biome`: Declarative UE5-PCG-inspired ecological biome scatter evaluator (elevation, slope,
//!   steepness falloff, shoreline distance, 3×3 halo boundary stitching, and O(1) spatial hash
//!   Poisson-disk within-layer & cross-layer competition exclusion).
//! - `higen`: UE 5.10 PCG `HiGen` / `RuntimeGen` multi-tier runtime scheduler prioritizing cells
//!   ahead of the camera with hysteresis cleanup and deterministic `FastGeoPage` tags.

pub mod biome;
pub mod higen;
mod rng;

pub use biome::{
    BiomeEvaluationOptions, BiomeLayerRule, Grid, PcgChunk, PcgPlacement, PointPattern, Scatter,
    SurfaceSamplers, TerrainSurface, evaluate_pcg_chunk, evaluate_pcg_chunk_ex,
};
pub use higen::{
    HiGenBatch, HiGenCellKey, HiGenConfig, HiGenDelta, HiGenScheduler, HiGenStats, HiGenTier,
};
