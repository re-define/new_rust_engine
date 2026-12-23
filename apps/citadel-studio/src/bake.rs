use crate::packages::StudioScene;
use anyhow::Result;
use engine_runtime::{EngineConfig, EngineRuntime};
use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

/// Offline Unified Tri+SGGX Voxel Cluster DAG Baker (`--bake-dags`):
/// Builds the selected packages, deduplicates all DAG-eligible `MeshAsset`s
/// by content hash, and delegates parallel `.ndag`/`.vtex` baking to `engine-baker`.
pub(super) fn run_bake_dags(assets_root: &Path, scenes: Vec<StudioScene>) -> Result<()> {
    let t_all = Instant::now();
    let baked_dir = assets_root.join("baked_dag");
    let vtex_dir = assets_root.join("baked_vtex");
    std::fs::create_dir_all(&baked_dir)?;
    std::fs::create_dir_all(&vtex_dir)?;
    println!("=== NewRustEngine Offline Unified SGGX DAG + Compressed SVT (.vtex) Baker ===");
    println!("DAG Dir : {}", baked_dir.display());
    println!("VTEX Dir: {}", vtex_dir.display());

    let mut seen_hashes: HashSet<u64> = HashSet::new();
    let mut reports = Vec::new();
    let mut total_baked = 0u32;
    let mut total_hits = 0u32;
    let mut total_foliage_dags = 0u32;
    let mut total_root_pages = 0u64;
    let mut total_stream_pages = 0u64;
    let mut total_vtex_baked = 0u32;
    let mut total_vtex_hits = 0u32;

    for scene in scenes {
        let t_scene = Instant::now();
        let (engine, _) = scene.load(
            EngineConfig {
                width: 128,
                height: 128,
                dag_cache_dir: Some(baked_dir.clone()),
                ..Default::default()
            },
            assets_root,
            scene.default_npcs(),
            |cfg| EngineRuntime::new(cfg, None),
        )?;

        if let Some(cache) = engine
            .world
            .resource::<engine_render_core::static_scene::ReductionCache>()
        {
            println!(
                "HLOD templates  hits={} misses={} rejected={}",
                cache.hits, cache.misses, cache.rejected
            );
            anyhow::ensure!(
                cache.write_errors == 0,
                "failed to persist {} HLOD decisions",
                cache.write_errors
            );
        }

        let summary = engine_baker::bake_assets_for_registry(
            &engine.assets,
            &engine.workers,
            &baked_dir,
            &vtex_dir,
            &mut seen_hashes,
        )?;
        if summary.joint_parts != 0 {
            println!(
                "MegaGeometry  {} joint-local templates",
                summary.joint_parts
            );
        }

        total_baked += summary.baked_dags;
        total_hits += summary.hit_dags;
        total_foliage_dags += summary.voxel_dags;
        total_root_pages += summary.root_pages;
        total_stream_pages += summary.stream_pages;
        total_vtex_baked += summary.vtex_baked;
        total_vtex_hits += summary.vtex_hits;
        reports.extend(summary.csv_rows);

        println!(
            "  [{:<34}] {:3} unique NDAG v12 ({:3} baked, {:3} hits) | {:2} SGGX | {:3} root + {:4} stream pgs | {:2} VTEX ({} baked, {} hits) in {:.2}s",
            scene.label(),
            summary.unique_dags,
            summary.baked_dags,
            summary.hit_dags,
            summary.voxel_dags,
            summary.root_pages,
            summary.stream_pages,
            summary.vtex_total,
            summary.vtex_baked,
            summary.vtex_hits,
            t_scene.elapsed().as_secs_f32(),
        );
    }

    let index = engine_baker::write_mesh_cost_inventory(&baked_dir, &mut reports)?;
    println!("Mesh inventory  {}", index.display());

    let (ndag_files, ndag_bytes) = engine_baker::count_cached_ext(&baked_dir, "ndag");
    let (vtex_files, vtex_bytes) = engine_baker::count_cached_ext(&vtex_dir, "vtex");
    println!(
        "=== Offline Bake Complete in {:.2}s | NDAG v12 Fresh: {} Hits: {} | VTEX Fresh: {} Hits: {} | SGGX: {} | Pages: {} root + {} stream ===",
        t_all.elapsed().as_secs_f32(),
        total_baked,
        total_hits,
        total_vtex_baked,
        total_vtex_hits,
        total_foliage_dags,
        total_root_pages,
        total_stream_pages,
    );
    println!(
        "Disk Footprint  : {} .ndag files (all cached versions) ({:.2} MiB) + {} .vtex files ({:.2} MiB)",
        ndag_files,
        crate::mib(ndag_bytes),
        vtex_files,
        crate::mib(vtex_bytes),
    );
    Ok(())
}
