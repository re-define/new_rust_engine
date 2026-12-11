//! Unified UE 5.7+ Nanite Tri+Voxel SGGX Paged Cluster DAG (`.ndag` v10) Offline Baker.
//!
//! Directly delegates to `engine_assets::dag_paging` (`load_or_bake_paged_dag_metadata`,
//! `PagedDagMetadata`) so procedural assets and runtime GPU page streaming share ONE canonical
//! multi-level QEM + 16-ray R-sequence `TSGGX` + `CoverageHeap` + `ReverseBrickBits` + 12-bone
//! Nanite Skin + `FFixupChunk` 64 KiB/128 KiB paged DAG format!

use engine_assets::{
    MeshAsset, PagedDagMetadata, compute_paged_dag_hash, load_or_bake_paged_dag_metadata,
};
use std::path::Path;

/// Unified baked virtual geometry container wrapping canonical `engine_assets::PagedDagMetadata`.
pub struct BakedVirtualGeometry {
    pub mesh: MeshAsset,
    pub dag: PagedDagMetadata,
    pub dag_hash: u64,
    pub cache_hit: bool,
}

/// Bake (or load metadata + root pages from `cache_dir` `.ndag` v10 cache) ANY `MeshAsset` into
/// the canonical multi-level Unified Mixed Triangle + SGGX Voxel Paged Cluster DAG + 8-Way BVH!
pub fn bake_cluster_lod_and_voxels(
    src: &MeshAsset,
    allow_voxels: bool,
    cache_dir: Option<&Path>,
) -> Option<BakedVirtualGeometry> {
    let dag_hash = compute_paged_dag_hash(src, allow_voxels);
    let (dag, cache_hit) = load_or_bake_paged_dag_metadata(src, allow_voxels, cache_dir)?;
    Some(BakedVirtualGeometry {
        mesh: src.clone(),
        dag,
        dag_hash,
        cache_hit,
    })
}
