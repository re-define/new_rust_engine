use crate::packages::StudioScene;
use anyhow::Result;
use engine_harness::mib;
use engine_runtime::assets::ArchiveDirs;
use std::path::Path;
use std::time::Instant;

/// Offline Unified Tri+SGGX Voxel Cluster DAG Baker (`--bake-dags`):
/// Builds the selected packages purely on CPU (zero Vulkan device or GPU threads),
/// deduplicates all DAG-eligible `MeshAsset`s and material textures across scenes via
/// `engine_baker::OfflineBaker`, and persists `.ndag`/`.vtex` caches.
pub(super) fn run_bake_dags(assets_root: &Path, scenes: Vec<StudioScene>) -> Result<()> {
    let t_all = Instant::now();
    let baked_dir = assets_root.join(ArchiveDirs::DEV_DAG_DIR);
    let vtex_dir = assets_root.join(ArchiveDirs::VTEX_DIR);
    let mut baker = engine_baker::OfflineBaker::new(baked_dir.clone(), vtex_dir.clone())?;
    println!(
        "=== NewRustEngine Offline Unified SGGX DAG + Compressed SVT (.vtex) Baker (Pure CPU) ==="
    );
    println!("DAG Dir : {}", baked_dir.display());
    println!("VTEX Dir: {}", vtex_dir.display());

    for scene in scenes {
        let t_scene = Instant::now();
        let (mut ctx, _) =
            scene.build_cpu(assets_root, scene.default_npcs(), Some(baked_dir.clone()))?;
        engine_world::static_scene::archive::prepare_for_bake(&mut ctx.world, &ctx.assets)?;

        if let Some(cache) = ctx
            .world
            .resource::<engine_world::static_scene::ReductionCache>()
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

        let summary = baker.bake_registry(&ctx.assets, &ctx.workers)?;
        println!(
            "  [{:<34}] {:3} unique NDAG v13 ({:3} baked, {:3} hits) | {:2} SGGX | {:3} root + {:4} stream pgs | {:2} VTEX ({} baked, {} hits) in {:.2}s",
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

    let index = baker.finish_inventory()?;
    println!("Mesh inventory  {}", index.display());

    let (ndag_files, ndag_bytes) = engine_baker::count_cached_ext(&baked_dir, "ndag");
    let (vtex_files, vtex_bytes) = engine_baker::count_cached_ext(&vtex_dir, "vtex");
    println!(
        "=== Offline Bake Complete in {:.2}s | NDAG v13 Fresh: {} Hits: {} | VTEX Fresh: {} Hits: {} | SGGX: {} | Pages: {} root + {} stream ===",
        t_all.elapsed().as_secs_f32(),
        baker.total_baked,
        baker.total_hits,
        baker.total_vtex_baked,
        baker.total_vtex_hits,
        baker.total_voxel_dags,
        baker.total_root_pages,
        baker.total_stream_pages,
    );
    println!(
        "Disk Footprint  : {} .ndag files (all cached versions) ({:.2} MiB) + {} .vtex files ({:.2} MiB)",
        ndag_files,
        mib(ndag_bytes),
        vtex_files,
        mib(vtex_bytes),
    );
    Ok(())
}
