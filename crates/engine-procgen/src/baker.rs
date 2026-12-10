//! Unified UE 5.7+ Nanite Tri+Voxel SGGX Cluster DAG & 64 KiB `.pages` / `.ndag` Offline Baker.
//!
//! Directly delegates to `engine_assets::dag_bvh` (`load_or_bake_mesh_dag_bvh`, `BakedClusterDag`,
//! `NDAG` v1 binary) so procedural assets and runtime GPU upload share ONE canonical multi-level
//! QEM + 12-ray Fibonacci `TSGGX` + `CoverageHeap` + `ReverseBrickBits` + 12-bone Nanite Skin DAG!

use anyhow::{Context, Result};
use engine_assets::{
    BakedClusterDag, DAG_BINARY_VERSION, MeshAsset, PAGE_BYTES, compute_mesh_dag_hash, crc32,
    load_or_bake_mesh_dag_bvh,
};
use std::fs::File;
use std::io::Write;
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
    is_foliage: bool,
    cache_dir: Option<&Path>,
) -> Option<BakedVirtualGeometry> {
    let dag_hash = compute_mesh_dag_hash(src, is_foliage);
    let (dag, cache_hit) = load_or_bake_mesh_dag_bvh(src, is_foliage, Some(0), cache_dir)?;
    Some(BakedVirtualGeometry {
        mesh: src.clone(),
        dag,
        dag_hash,
        cache_hit,
    })
}

/// Write a CRC32-verified 64 KiB aligned `.pages` + `.index` virtual geometry streaming package
/// carrying the real canonical `NDAG` v1 Unified Tri+Voxel SGGX DAG payload!
pub fn write_virtual_pages_package(
    baked: &BakedVirtualGeometry,
    pages_path: &Path,
    index_path: &Path,
) -> Result<usize> {
    let payload = baked.dag.to_bytes();
    let page_count = payload.len().div_ceil(PAGE_BYTES).max(1);
    if let Some(parent) = pages_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut pf = File::create(pages_path)
        .with_context(|| format!("create {}", pages_path.display()))?;
    let mut checksums = Vec::with_capacity(page_count);
    let mut page_buf = vec![0u8; PAGE_BYTES];
    for p in 0..page_count {
        page_buf.fill(0);
        let start = p * PAGE_BYTES;
        let end = (start + PAGE_BYTES).min(payload.len());
        if start < end {
            page_buf[..(end - start)].copy_from_slice(&payload[start..end]);
        }
        checksums.push(crc32(&page_buf));
        pf.write_all(&page_buf)?;
    }

    let index_json = serde_json::json!({
        "format": format!("NDAG_v{DAG_BINARY_VERSION}"),
        "mesh": baked.mesh.name,
        "dag_hash": format!("{:016x}", baked.dag_hash),
        "payload_bytes": payload.len(),
        "page_bytes": PAGE_BYTES,
        "page_count": page_count,
        "lod_levels": baked.dag.lod_level_count,
        "bvh_nodes": baked.dag.bvh_nodes.len(),
        "groups": baked.dag.groups.len(),
        "meshlets": baked.dag.meshlets.len(),
        "voxel_clusters": baked.dag.voxel_cluster_count,
        "voxel_bricks": baked.dag.voxel_bricks.len(),
        "voxel_cells": baked.dag.voxel_cells.len(),
        "crc32": checksums,
    });
    std::fs::write(index_path, serde_json::to_vec_pretty(&index_json)?)
        .with_context(|| format!("write {}", index_path.display()))?;
    Ok(page_count)
}
