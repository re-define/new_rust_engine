//! Unified UE 5.7+ Nanite Tri+Voxel SGGX Cluster DAG (`.ndag` v9) Offline Baker.
//!
//! Directly delegates to `engine_assets::dag_bvh` (`load_or_bake_mesh_dag_bvh`, `BakedClusterDag`)
//! so procedural assets and runtime GPU upload share ONE canonical multi-level QEM + 16-ray
//! R-sequence `TSGGX` + `CoverageHeap` + `ReverseBrickBits` + 12-bone Nanite Skin DAG!

use engine_assets::{
    BakedClusterDag, MeshAsset, compute_mesh_dag_hash, load_or_bake_mesh_dag_bvh,
};
use std::path::Path;

/// Unified baked virtual geometry container wrapping the canonical `engine_assets::BakedClusterDag`.
pub struct BakedVirtualGeometry {
    pub mesh: MeshAsset,
    pub dag: BakedClusterDag,
    pub dag_hash: u64,
    pub cache_hit: bool,
}

/// Bake (or load from `cache_dir` `.ndag` offline cache) ANY `MeshAsset` into the canonical
/// multi-level Unified Mixed Triangle + SGGX Voxel Cluster DAG + 8-Way Spatial BVH!
pub fn bake_cluster_lod_and_voxels(
    src: &MeshAsset,
    allow_voxels: bool,
    cache_dir: Option<&Path>,
) -> Option<BakedVirtualGeometry> {
    let dag_hash = compute_mesh_dag_hash(src, allow_voxels);
    let (dag, cache_hit) = load_or_bake_mesh_dag_bvh(src, allow_voxels, cache_dir)?;
    Some(BakedVirtualGeometry {
        mesh: src.clone(),
        dag,
        dag_hash,
        cache_hit,
    })
}
