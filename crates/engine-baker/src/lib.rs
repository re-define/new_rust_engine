//! Headless offline Unified SGGX Cluster DAG (`.ndag`) and compressed Sparse Virtual
//! Texture (`.vtex`) baker with zero UI or video dependencies.

use anyhow::{Context, Result};
use engine_assets::{
    AssetRegistry, MaterialAsset, MeshAsset, TextureAsset, TextureUsage, bake_texture,
    compute_paged_dag_hash, is_dag_eligible_mesh, is_voxel_dag_mesh,
    load_or_bake_paged_dag_metadata, unpack_group_count_and_page,
};
use engine_jobs::{JobPriority, WorkerPool};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Summary produced by baking all eligible meshes and material textures in one [`AssetRegistry`].
#[derive(Clone, Debug, Default)]
pub struct BakeSceneReport {
    pub unique_dags: usize,
    pub baked_dags: u32,
    pub hit_dags: u32,
    pub voxel_dags: u32,
    pub root_pages: u64,
    pub stream_pages: u64,
    pub vtex_total: usize,
    pub vtex_baked: u32,
    pub vtex_hits: u32,
    pub csv_rows: Vec<String>,
}

/// Stateful cross-scene offline baker sharing `.ndag` content-hash and `.vtex` `(asset_id, usage)`
/// deduplication sets across multiple scene registries so shared assets/textures bake at most once.
pub struct OfflineBaker {
    baked_dir: PathBuf,
    vtex_dir: PathBuf,
    seen_hashes: HashSet<u64>,
    seen_tex_usage: HashSet<(u64, TextureUsage)>,
    csv_rows: Vec<String>,
    pub total_baked: u32,
    pub total_hits: u32,
    pub total_voxel_dags: u32,
    pub total_root_pages: u64,
    pub total_stream_pages: u64,
    pub total_vtex_baked: u32,
    pub total_vtex_hits: u32,
}

impl OfflineBaker {
    pub fn new(baked_dir: PathBuf, vtex_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&baked_dir)?;
        std::fs::create_dir_all(&vtex_dir)?;
        Ok(Self {
            baked_dir,
            vtex_dir,
            seen_hashes: HashSet::new(),
            seen_tex_usage: HashSet::new(),
            csv_rows: Vec::new(),
            total_baked: 0,
            total_hits: 0,
            total_voxel_dags: 0,
            total_root_pages: 0,
            total_stream_pages: 0,
            total_vtex_baked: 0,
            total_vtex_hits: 0,
        })
    }

    pub fn bake_registry(
        &mut self,
        assets: &AssetRegistry,
        workers: &WorkerPool,
    ) -> Result<BakeSceneReport> {
        let report = bake_assets_for_registry_inner(
            assets,
            workers,
            &self.baked_dir,
            &self.vtex_dir,
            &mut self.seen_hashes,
            &mut self.seen_tex_usage,
        )?;
        self.total_baked += report.baked_dags;
        self.total_hits += report.hit_dags;
        self.total_voxel_dags += report.voxel_dags;
        self.total_root_pages += report.root_pages;
        self.total_stream_pages += report.stream_pages;
        self.total_vtex_baked += report.vtex_baked;
        self.total_vtex_hits += report.vtex_hits;
        self.csv_rows.extend(report.csv_rows.iter().cloned());
        Ok(report)
    }

    pub fn finish_inventory(&mut self) -> Result<PathBuf> {
        write_mesh_cost_inventory(&self.baked_dir, &mut self.csv_rows)
    }
}

/// Deduplicate all DAG-eligible meshes in `assets` against `seen_hashes`, bake canonical
/// CRC32-verified `.ndag` caches in parallel on `workers`, and bake all referenced material
/// textures into `.vtex` archives.
pub fn bake_assets_for_registry(
    assets: &AssetRegistry,
    workers: &WorkerPool,
    baked_dir: &Path,
    vtex_dir: &Path,
    seen_hashes: &mut HashSet<u64>,
) -> Result<BakeSceneReport> {
    let mut seen_tex_usage = HashSet::new();
    bake_assets_for_registry_inner(
        assets,
        workers,
        baked_dir,
        vtex_dir,
        seen_hashes,
        &mut seen_tex_usage,
    )
}

fn bake_assets_for_registry_inner(
    assets: &AssetRegistry,
    workers: &WorkerPool,
    baked_dir: &Path,
    vtex_dir: &Path,
    seen_hashes: &mut HashSet<u64>,
    seen_tex_usage: &mut HashSet<(u64, TextureUsage)>,
) -> Result<BakeSceneReport> {
    std::fs::create_dir_all(baked_dir)?;
    std::fs::create_dir_all(vtex_dir)?;

    let mut report = BakeSceneReport::default();
    let mut work: Vec<(Arc<MeshAsset>, bool)> = Vec::new();
    // Identical geometry may have several material/mesh names. Choose the
    // same representative for the inventory regardless of hash table order.
    let mut meshes = assets.iter::<MeshAsset>();
    meshes.sort_unstable_by(|(_, a), (_, b)| a.name.cmp(&b.name));
    for (_, mesh) in meshes {
        if !is_dag_eligible_mesh(&mesh) {
            continue;
        }
        let allow_vox = is_voxel_dag_mesh(&mesh);
        let hash = compute_paged_dag_hash(&mesh, allow_vox);
        if seen_hashes.insert(hash) {
            work.push((mesh, allow_vox));
        }
    }

    report.unique_dags = work.len();
    let results: Vec<_> = (0..work.len()).map(|_| OnceLock::new()).collect();
    workers.parallel_for_with_priority(JobPriority::Background, work.len(), 1, |idx, _| {
        let (ref mesh, allow_vox) = work[idx];
        results[idx].get_or_init(|| bake_mesh(mesh, allow_vox, baked_dir));
    });

    for result in results {
        let cost = result.into_inner().context("missing worker result")??;
        report.baked_dags += u32::from(!cost.hit);
        report.hit_dags += u32::from(cost.hit);
        report.voxel_dags += u32::from(cost.voxel);
        report.root_pages += u64::from(cost.roots);
        report.stream_pages += u64::from(cost.streams);
        report.csv_rows.push(cost.row);
    }

    // Pre-bake the material texture set with its declared usage in parallel on `workers`.
    let mut tex_jobs: Vec<(Arc<TextureAsset>, TextureUsage)> = Vec::new();
    for (_, mat) in assets.iter::<MaterialAsset>() {
        for (opt_h, usage) in mat.texture_slots() {
            if let Some(th) = opt_h
                && seen_tex_usage.insert((th.id.0, usage))
                && let Some(tex) = assets.get(th)
            {
                tex_jobs.push((tex, usage));
            }
        }
    }
    report.vtex_total = tex_jobs.len();
    let tex_results: Vec<_> = (0..tex_jobs.len()).map(|_| OnceLock::new()).collect();
    workers.parallel_for_with_priority(JobPriority::Background, tex_jobs.len(), 1, |idx, _| {
        let (ref tex, usage) = tex_jobs[idx];
        tex_results[idx].get_or_init(|| bake_texture(tex, usage, true, vtex_dir));
    });
    for result in tex_results {
        let hit = result.into_inner().context("missing vtex worker result")??;
        if hit {
            report.vtex_hits += 1;
        } else {
            report.vtex_baked += 1;
        }
    }

    Ok(report)
}

/// Write a sorted `mesh_costs.csv` inventory file into `baked_dir` and return its path.
pub fn write_mesh_cost_inventory(baked_dir: &Path, reports: &mut [String]) -> Result<PathBuf> {
    reports.sort_unstable();
    let index = baked_dir.join("mesh_costs.csv");
    let mut table = String::from(
        "mesh,archive,triangles,lod_levels,bvh_depth,root_clusters,stored_clusters,voxel_clusters,root_pages,stream_pages,file_bytes,triangle_parents,voxel_parents,voxel_rejections,retained_cuts,root_disk_bytes,stream_disk_bytes,decoded_page_bytes\n",
    );
    for row in reports.iter() {
        writeln!(&mut table, "{row}")?;
    }
    std::fs::write(&index, table)?;
    Ok(index)
}

/// Count regular files with extension `ext` in `dir` and return `(file_count, total_bytes)`.
pub fn count_cached_ext(dir: &Path, ext: &str) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
                && entry.path().extension().and_then(|e| e.to_str()) == Some(ext)
            {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    (files, bytes)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_sorting_and_extension_counting_work() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a.ndag"), b"12345")?;
        std::fs::write(dir.path().join("b.ndag"), b"678")?;
        std::fs::write(dir.path().join("ignore.txt"), b"hello")?;
        assert_eq!(count_cached_ext(dir.path(), "ndag"), (2, 8));

        let mut rows = vec!["\"b\",b.ndag,1".to_owned(), "\"a\",a.ndag,2".to_owned()];
        let csv_path = write_mesh_cost_inventory(dir.path(), &mut rows)?;
        let content = std::fs::read_to_string(csv_path)?;
        let lines: Vec<_> = content.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[1].starts_with("\"a\""));
        assert!(lines[2].starts_with("\"b\""));
        Ok(())
    }

    #[test]
    fn bake_assets_includes_eighth_displacement_texture_slot_in_parallel() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let baked_dir = dir.path().join("baked");
        let vtex_dir = dir.path().join("vtex");
        let assets = AssetRegistry::new();
        let albedo = assets.insert_named(
            "albedo",
            TextureAsset::new("albedo", 4, 4, true, vec![200u8; 4 * 4 * 4]),
        );
        let disp = assets.insert_named(
            "disp",
            TextureAsset::new("disp", 4, 4, false, vec![128u8; 4 * 4 * 4]),
        );
        let mat = MaterialAsset {
            albedo_tex: Some(albedo),
            displacement_tex: Some(disp),
            ..Default::default()
        };
        assets.insert_named("test_mat", mat);

        let workers = WorkerPool::new("baker-test", 2);
        let mut seen = HashSet::new();
        let rep1 = bake_assets_for_registry(&assets, &workers, &baked_dir, &vtex_dir, &mut seen)?;
        assert_eq!(rep1.vtex_total, 2, "must bake both albedo and displacement_tex");
        assert_eq!(rep1.vtex_baked, 2);
        assert_eq!(rep1.vtex_hits, 0);

        let rep2 = bake_assets_for_registry(&assets, &workers, &baked_dir, &vtex_dir, &mut seen)?;
        assert_eq!(rep2.vtex_total, 2);
        assert_eq!(rep2.vtex_baked, 0);
        assert_eq!(rep2.vtex_hits, 2);
        Ok(())
    }
}
