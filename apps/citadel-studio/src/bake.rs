use crate::packages::StudioScene;
use anyhow::{Context, Result};
use engine_assets::{
    MaterialAsset, MeshAsset, TextureAsset, TextureUsage, compute_paged_dag_hash,
    is_dag_eligible_mesh, is_voxel_dag_mesh, load_or_bake_paged_dag_metadata,
    load_or_compress_texture, unpack_group_count_and_page,
};
use engine_render_core::cluster_templates::ClusterTemplate;
use engine_runtime::{EngineConfig, EngineRuntime};
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

/// Offline Unified Tri+SGGX Voxel Cluster DAG Baker (`--bake-dags`):
/// Builds the selected packages, deduplicates all DAG-eligible `MeshAsset`s
/// by content hash, and bakes canonical CRC32-verified `.ndag` caches in parallel into `assets/baked_dag/`.
pub(super) fn run_bake_dags(assets_root: &Path, scenes: Vec<StudioScene>) -> Result<()> {
    use std::collections::HashSet;
    use std::sync::OnceLock;
    let mut reports = Vec::new();

    let t_all = Instant::now();
    let baked_dir = assets_root.join("baked_dag");
    let vtex_dir = assets_root.join("baked_vtex");
    std::fs::create_dir_all(&baked_dir)?;
    std::fs::create_dir_all(&vtex_dir)?;
    println!("=== NewRustEngine Offline Unified SGGX DAG + Compressed SVT (.vtex) Baker ===");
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
        let mut joint_parts = 0;
        let mut work: Vec<(std::sync::Arc<MeshAsset>, bool)> = Vec::new();
        // Identical geometry may have several material/mesh names. Choose the
        // same representative for the inventory regardless of hash table order.
        let mut meshes = engine.assets.iter::<MeshAsset>();
        meshes.sort_unstable_by(|(_, a), (_, b)| a.name.cmp(&b.name));
        for (_, mesh) in meshes {
            if !mesh.indices.is_empty() {
                ClusterTemplate::load(&mesh, Some(&baked_dir))?;
                if let Some(parts) = ClusterTemplate::rigid_parts(&mesh, Some(&baked_dir))? {
                    joint_parts += parts.len();
                }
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

        if joint_parts != 0 {
            println!("MegaGeometry  {joint_parts} joint-local templates");
        }
        let results: Vec<_> = (0..work.len()).map(|_| OnceLock::new()).collect();
        engine.workers.parallel_for(work.len(), 1, |idx, _| {
            let (ref mesh, allow_vox) = work[idx];
            results[idx].get_or_init(|| bake_mesh(mesh, allow_vox, &baked_dir));
        });
        let (mut sb, mut sh, mut sf, mut srp, mut ssp) = (0, 0, 0, 0, 0);
        for result in results {
            let cost = result.into_inner().context("missing worker result")??;
            sb += u32::from(!cost.hit);
            sh += u32::from(cost.hit);
            sf += u32::from(cost.voxel);
            srp += u64::from(cost.roots);
            ssp += u64::from(cost.streams);
            reports.push(cost.row);
        }

        // Pre-bake the material texture set with its declared usage.
        let mut tex_jobs: Vec<(std::sync::Arc<TextureAsset>, TextureUsage)> = Vec::new();
        let mut seen_tex_usage: HashSet<(u64, TextureUsage)> = HashSet::new();
        for (_, mat) in engine.assets.iter::<MaterialAsset>() {
            let slots: [(Option<_>, TextureUsage); 7] = [
                (mat.albedo_tex, mat.albedo_usage()),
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
            let (_, hit) = load_or_compress_texture(tex, *usage, true, Some(&vtex_dir))?;
            if hit {
                sv_hits += 1;
            } else {
                sv_baked += 1;
            }
        }
        total_vtex_baked += sv_baked;
        total_vtex_hits += sv_hits;

        total_baked += sb;
        total_hits += sh;
        total_foliage_dags += sf;
        total_root_pages += srp;
        total_stream_pages += ssp;
        println!(
            "  [{:<34}] {:3} unique NDAG v12 ({:3} baked, {:3} hits) | {:2} SGGX | {:3} root + {:4} stream pgs | {:2} VTEX ({} baked, {} hits) in {:.2}s",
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

    reports.sort_unstable();
    let index = baked_dir.join("mesh_costs.csv");
    let mut table = String::from(
        "mesh,archive,triangles,lod_levels,bvh_depth,root_clusters,stored_clusters,voxel_clusters,root_pages,stream_pages,file_bytes,triangle_parents,voxel_parents,voxel_rejections,retained_cuts,root_disk_bytes,stream_disk_bytes,decoded_page_bytes\n",
    );
    for row in reports {
        writeln!(&mut table, "{row}")?;
    }
    std::fs::write(&index, table)?;
    println!("Mesh inventory  {}", index.display());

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
        ndag_bytes as f64 / (1024.0 * 1024.0),
        vtex_files,
        vtex_bytes as f64 / (1024.0 * 1024.0),
    );
    Ok(())
}

struct MeshCost {
    hit: bool,
    voxel: bool,
    roots: u32,
    streams: u32,
    row: String,
}

/// Inspect the exact paged cut that the runtime loads. In-memory fallback is fine
/// for interactive use but must never turn a failed offline bake into a success.
fn bake_mesh(mesh: &MeshAsset, voxels: bool, dir: &Path) -> Result<MeshCost> {
    let (dag, hit) = load_or_bake_paged_dag_metadata(mesh, voxels, Some(dir))
        .with_context(|| format!("invalid cluster geometry for {}", mesh.name))?;
    let file = dag.file_path.as_ref().with_context(|| {
        format!(
            "could not persist and verify {} in {}",
            mesh.name,
            dir.display()
        )
    })?;
    let name = file
        .file_name()
        .context("missing archive filename")?
        .to_string_lossy();
    let start = dag.root_group_start as usize;
    let roots = dag.num_root_pages;
    let streams = dag.num_streaming_pages;
    let root_clusters: u64 = dag
        .groups
        .get(start..start + dag.root_group_count as usize)
        .context("invalid root group span")?
        .iter()
        .map(|g| u64::from(unpack_group_count_and_page(g.count_and_page).0))
        .sum();
    let (mut root_disk, mut stream_disk, mut decoded) = (0u64, 0u64, 0u64);
    for page in &dag.page_states {
        if page.is_root() {
            root_disk += u64::from(page.bulk_size);
        } else {
            stream_disk += u64::from(page.bulk_size);
        }
        decoded += u64::from(page.page_size) + u64::from(page.fixup_size);
    }
    let row = format!(
        "\"{}\",{name},{},{},{},{root_clusters},{},{},{roots},{streams},{},{},{},{},{},{root_disk},{stream_disk},{decoded}",
        mesh.name.replace('"', "\"\""),
        mesh.indices.len() / 3,
        dag.lod_level_count,
        dag.bvh_depth,
        dag.total_meshlets,
        dag.voxel_cluster_count,
        file.metadata()?.len(),
        dag.cuts.triangles,
        dag.cuts.voxels,
        dag.cuts.voxel_rejections,
        dag.cuts.retained
    );
    Ok(MeshCost {
        hit,
        voxel: dag.has_voxel_bricks,
        roots,
        streams,
        row,
    })
}
