//! Headless offline Unified SGGX Cluster DAG (`.ndag`) and compressed Sparse Virtual
//! Texture (`.vtex`) baker with zero UI or video dependencies.

use anyhow::{Context, Result};
use engine_assets::dag_paging::MeshBake;
use engine_assets::{
    ArchiveDirs, AssetRegistry, MaterialAsset, MeshAsset, PageStreamingState, TextureBake, crc32,
    is_dag_eligible_mesh, is_voxel_dag_mesh, unpack_group_count_and_page,
};
use engine_jobs::{JobPriority, WorkerPool};
use std::collections::HashSet;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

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

/// Stateful cross-scene offline baker sharing archive content-key
/// deduplication sets across multiple scene registries so shared assets/textures bake at most once.
pub struct OfflineBaker {
    baked_dir: PathBuf,
    vtex_dir: PathBuf,
    seen_dags: HashSet<u64>,
    seen_vtex: HashSet<u128>,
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
            seen_dags: HashSet::new(),
            seen_vtex: HashSet::new(),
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
        let mut textures = texture_jobs(assets, workers)?;
        let mut pending_vtex = HashSet::new();
        textures
            .retain(|job| !self.seen_vtex.contains(&job.key()) && pending_vtex.insert(job.key()));

        let mut meshes = assets.iter::<MeshAsset>();
        meshes.retain(|(_, mesh)| is_dag_eligible_mesh(mesh));
        // Ordered worker results preserve the lexicographically first alias.
        meshes.sort_unstable_by(|(id_a, a), (id_b, b)| {
            a.name.cmp(&b.name).then_with(|| id_a.id.cmp(&id_b.id))
        });
        let mut work = {
            let mut candidates: Vec<_> = meshes.iter().map(|(_, mesh)| mesh.as_ref()).collect();
            workers.try_map_mut_with_priority(
                JobPriority::Background,
                &mut candidates,
                |&mut mesh, _| Ok::<_, anyhow::Error>(MeshBake::new(mesh, is_voxel_dag_mesh(mesh))),
            )?
        };
        let mut pending_dags = HashSet::new();
        work.retain(|job| !self.seen_dags.contains(&job.key()) && pending_dags.insert(job.key()));

        let dirs = ArchiveDirs::cache(&self.baked_dir);
        let costs =
            workers.try_map_mut_with_priority(JobPriority::Background, &mut work, |job, _| {
                bake_mesh(job, &dirs)
            })?;
        let hits = workers.try_map_mut_with_priority(
            JobPriority::Background,
            &mut textures,
            |job, _| job.bake(&self.vtex_dir),
        )?;
        let mut report = BakeSceneReport {
            unique_dags: costs.len(),
            vtex_total: hits.len(),
            csv_rows: Vec::with_capacity(costs.len()),
            ..Default::default()
        };
        for cost in costs {
            report.baked_dags += u32::from(!cost.hit);
            report.hit_dags += u32::from(cost.hit);
            report.voxel_dags += u32::from(cost.voxel);
            report.root_pages += u64::from(cost.roots);
            report.stream_pages += u64::from(cost.streams);
            report.csv_rows.push(cost.row);
        }
        for hit in hits {
            report.vtex_baked += u32::from(!hit);
            report.vtex_hits += u32::from(hit);
        }

        // A failed batch may have written some valid files. Leave the in-memory
        // index untouched so retrying will audit those files as cache hits.
        self.seen_dags.extend(pending_dags);
        self.seen_vtex.extend(pending_vtex);
        self.total_baked += report.baked_dags;
        self.total_hits += report.hit_dags;
        self.total_voxel_dags += report.voxel_dags;
        self.total_root_pages += report.root_pages;
        self.total_stream_pages += report.stream_pages;
        self.total_vtex_baked += report.vtex_baked;
        self.total_vtex_hits += report.vtex_hits;
        self.csv_rows.extend_from_slice(&report.csv_rows);
        Ok(report)
    }

    pub fn finish_inventory(&mut self) -> Result<PathBuf> {
        write_mesh_cost_inventory(&self.baked_dir, &mut self.csv_rows)
    }
}

/// Deduplicate bindings within the registry before hashing the texture data.
/// IDs are stable names and cannot identify content shared across registries.
fn texture_jobs(assets: &AssetRegistry, workers: &WorkerPool) -> Result<Vec<TextureBake>> {
    let mut seen = HashSet::new();
    let mut bindings = Vec::new();
    let mut materials = assets.iter::<MaterialAsset>();
    materials.sort_unstable_by_key(|(handle, _)| handle.id);
    for (_, mat) in materials {
        for (handle, usage) in mat.texture_slots() {
            if let Some(handle) = handle
                && seen.insert((handle, usage))
            {
                bindings.push((handle, usage));
            }
        }
    }
    workers.try_map_mut_with_priority(
        JobPriority::Background,
        &mut bindings,
        |(handle, usage), _| {
            let texture = assets
                .get(*handle)
                .with_context(|| format!("missing texture {:?} for {usage:?}", handle.id))?;
            Ok(TextureBake::new(texture, *usage, true))
        },
    )
}

/// Write a sorted `mesh_costs.csv` inventory file into `baked_dir` and return its path.
pub fn write_mesh_cost_inventory(baked_dir: &Path, reports: &mut [String]) -> Result<PathBuf> {
    reports.sort_unstable();
    let index = baked_dir.join("mesh_costs.csv");
    let mut table = BufWriter::new(std::fs::File::create(&index)?);
    table.write_all(
        b"mesh,archive,triangles,lod_levels,bvh_depth,root_clusters,stored_clusters,voxel_clusters,root_pages,stream_pages,file_bytes,triangle_parents,voxel_parents,voxel_rejections,retained_cuts,root_disk_bytes,stream_disk_bytes,decoded_page_bytes\n",
    )?;
    for row in reports.iter() {
        writeln!(&mut table, "{row}")?;
    }
    table.flush()?;
    Ok(index)
}

/// Best-effort CLI footprint statistics. Report incomplete scans explicitly.
/// The success of each individual bake is validated before this summary.
pub fn count_cached_ext(dir: &Path, ext: &str) -> (usize, u64) {
    let mut files = 0;
    let mut bytes = 0;
    let scan = (|| -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().extension().is_some_and(|e| e == ext) {
                let meta = entry.metadata()?;
                if meta.is_file() {
                    files += 1;
                    bytes += meta.len();
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = scan {
        eprintln!("incomplete .{ext} inventory in {}: {error}", dir.display());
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
fn bake_mesh(job: &MeshBake<'_>, dirs: &ArchiveDirs) -> Result<MeshCost> {
    let mesh = job.mesh();
    let dir = dirs
        .writable
        .as_deref()
        .context("missing offline DAG directory")?;
    let (dag, hit) = job
        .load_or_bake(dirs)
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
    audit_streaming_pages(file, &dag.page_states[roots as usize..])
        .with_context(|| format!("checking streaming pages of {}", file.display()))?;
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

/// The interactive loader verifies the directory and pinned root pages only.
/// The validated directory guarantees that remaining blobs are contiguous.
fn audit_streaming_pages(path: &Path, pages: &[PageStreamingState]) -> Result<()> {
    let Some(first) = pages.first() else {
        return Ok(());
    };
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(first.bulk_offset))?;
    let mut blob = Vec::new();
    for page in pages {
        blob.resize(page.bulk_size as usize, 0);
        file.read_exact(&mut blob)?;
        anyhow::ensure!(
            crc32(&blob) == page.page_crc32,
            "streaming page checksum mismatch at byte {}",
            page.bulk_offset
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
