use crate::packages::StudioScene;
use anyhow::Result;
use engine_assets::{
    MaterialAsset, MeshAsset, TextureAsset, TextureUsage, bake_and_write_paged_dag,
    compute_paged_dag_hash, is_dag_eligible_mesh, is_voxel_dag_mesh, load_or_compress_texture,
};
use engine_runtime::{EngineConfig, EngineRuntime};
use std::path::Path;
use std::time::Instant;

/// Offline Unified Tri+SGGX Voxel Cluster DAG Baker (`--bake-dags`):
/// Builds the selected packages, deduplicates all DAG-eligible `MeshAsset`s
/// by content hash, and bakes canonical CRC32-verified `.ndag` caches in parallel into `assets/baked_dag/`.
pub(super) fn run_bake_dags(assets_root: &Path, scenes: Vec<StudioScene>) -> Result<()> {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU32, Ordering};

    let t_all = Instant::now();
    let baked_dir = assets_root.join("baked_dag");
    let vtex_dir = assets_root.join("baked_vtex");
    std::fs::create_dir_all(&baked_dir)?;
    std::fs::create_dir_all(&vtex_dir)?;
    println!("=== NewRustEngine Offline Unified SGGX DAG + Compressed SVT (.vtex v2) Baker ===");
    println!("DAG Dir : {}", baked_dir.display());
    println!("VTEX Dir: {}", vtex_dir.display());

    let mut seen_hashes: HashSet<u64> = HashSet::new();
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
            8,
            |cfg| EngineRuntime::new(cfg, None),
        )?;

        let mut work: Vec<(std::sync::Arc<MeshAsset>, bool)> = Vec::new();
        for (_, mesh) in engine.assets.iter::<MeshAsset>() {
            if !mesh.indices.is_empty() {
                engine_render_core::cluster_templates::ClusterTemplate::load(
                    &mesh,
                    Some(&baked_dir),
                )?;
            }

            if !is_dag_eligible_mesh(&mesh) {
                continue;
            }
            let allow_vox = is_voxel_dag_mesh(&mesh);
            let hash = compute_paged_dag_hash(&mesh, allow_vox);
            if seen_hashes.insert(hash) {
                work.push((mesh, allow_vox));
            }
        }

        let scene_baked = AtomicU32::new(0);
        let scene_hits = AtomicU32::new(0);
        let scene_fol = AtomicU32::new(0);
        let scene_root_pages = std::sync::atomic::AtomicU64::new(0);
        let scene_stream_pages = std::sync::atomic::AtomicU64::new(0);

        engine.workers.parallel_for(work.len(), 1, |idx, _| {
            let (ref mesh, allow_vox) = work[idx];
            if let Some((hit, _fbytes, nr, ns, _depth)) =
                bake_and_write_paged_dag(mesh, allow_vox, &baked_dir)
            {
                if hit {
                    scene_hits.fetch_add(1, Ordering::Relaxed);
                } else {
                    scene_baked.fetch_add(1, Ordering::Relaxed);
                }
                if allow_vox {
                    scene_fol.fetch_add(1, Ordering::Relaxed);
                }
                scene_root_pages.fetch_add(nr as u64, Ordering::Relaxed);
                scene_stream_pages.fetch_add(ns as u64, Ordering::Relaxed);
            }
        });

        // Pre-bake `.vtex` v2 compressed tiled SVT / direct BC7/BC5 caches for all referenced textures!
        let mut tex_jobs: Vec<(std::sync::Arc<TextureAsset>, TextureUsage)> = Vec::new();
        let mut seen_tex_usage: HashSet<(u64, TextureUsage)> = HashSet::new();
        for (_, mat) in engine.assets.iter::<MaterialAsset>() {
            let slots: [(Option<_>, TextureUsage); 7] = [
                (mat.albedo_tex, TextureUsage::Color),
                (mat.uv_lut_tex, TextureUsage::LutPalette),
                (mat.normal_tex, TextureUsage::NormalMap),
                (mat.orm_tex, TextureUsage::LinearData),
                (mat.detail_tex_a, TextureUsage::Color),
                (mat.detail_tex_b, TextureUsage::Color),
                (mat.detail_tex_c, TextureUsage::Color),
            ];
            for (opt_h, usage) in slots {
                if let Some(th) = opt_h
                    && seen_tex_usage.insert((th.id.0, usage))
                    && let Some(tex) = engine.assets.get(th)
                {
                    tex_jobs.push((tex, usage));
                }
            }
        }
        let mut sv_baked = 0u32;
        let mut sv_hits = 0u32;
        for (tex, usage) in &tex_jobs {
            let (_, hit) = load_or_compress_texture(tex, *usage, true, Some(&vtex_dir));
            if hit {
                sv_hits += 1;
            } else {
                sv_baked += 1;
            }
        }
        total_vtex_baked += sv_baked;
        total_vtex_hits += sv_hits;

        let sb = scene_baked.load(Ordering::Relaxed);
        let sh = scene_hits.load(Ordering::Relaxed);
        let sf = scene_fol.load(Ordering::Relaxed);
        let srp = scene_root_pages.load(Ordering::Relaxed);
        let ssp = scene_stream_pages.load(Ordering::Relaxed);
        total_baked += sb;
        total_hits += sh;
        total_foliage_dags += sf;
        total_root_pages += srp;
        total_stream_pages += ssp;
        println!(
            "  [{:<34}] {:3} unique NDAG v10 ({:3} baked, {:3} hits) | {:2} SGGX | {:3} root + {:4} stream pgs | {:2} VTEX ({} baked, {} hits) in {:.2}s",
            scene.label(),
            work.len(),
            sb,
            sh,
            sf,
            srp,
            ssp,
            tex_jobs.len(),
            sv_baked,
            sv_hits,
            t_scene.elapsed().as_secs_f32(),
        );
    }

    let mut ndag_files = 0usize;
    let mut ndag_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&baked_dir) {
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && entry.path().extension().and_then(|e| e.to_str()) == Some("ndag")
            {
                ndag_files += 1;
                ndag_bytes += meta.len();
            }
        }
    }
    let mut vtex_files = 0usize;
    let mut vtex_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&vtex_dir) {
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && entry.path().extension().and_then(|e| e.to_str()) == Some("vtex")
            {
                vtex_files += 1;
                vtex_bytes += meta.len();
            }
        }
    }
    println!(
        "=== Offline Bake Complete in {:.2}s | NDAG v10 Fresh: {} Hits: {} | VTEX Fresh: {} Hits: {} | SGGX: {} | Pages: {} root + {} stream ===",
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
        "Disk Footprint  : {} .ndag v10 files ({:.2} MiB) + {} .vtex v2 files ({:.2} MiB)",
        ndag_files,
        ndag_bytes as f64 / (1024.0 * 1024.0),
        vtex_files,
        vtex_bytes as f64 / (1024.0 * 1024.0),
    );
    Ok(())
}
