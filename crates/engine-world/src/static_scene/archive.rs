//! Cooked static render catalog. Keep transforms and coverage resident so the
//! original cut can be drawn even when a cold aggregate is still on disk.
//! Unique merged meshes are independently addressed, checked and prewarmed.
use super::*;
use anyhow::Context;
use engine_assets::crc32;
use engine_jobs::io::{IoLane, IoPool, IoRequest, IoTicket};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

mod streaming;
#[cfg(test)]
mod tests;
pub use streaming::{prepare, prepare_for_bake};
const MAGIC: [u8; 8] = *b"NREHLOD\0";
const VERSION: u32 = 5;
const HEADER: u64 = 24;
const MAX_CHUNK: u64 = 8 * 1024 * 1024;
const MAX_DIRECTORY: u64 = 512 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Copy)]
struct Chunk {
    offset: u64,
    len: u32,
    crc: u32,
}
#[derive(Serialize, Deserialize)]
struct Directory {
    leaf_m: f32,
    nodes: Vec<RepresentationNode>,
    pages: Vec<Arc<StaticPage>>,
    signatures: BTreeMap<AssetId, u32>,
    chunks: BTreeMap<AssetId, Chunk>,
}
#[derive(Serialize, Deserialize)]
struct Geometry {
    flags: MeshFlags,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}
fn exact<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let (value, rest) = postcard::take_from_bytes(bytes)?;
    ensure!(
        rest.is_empty(),
        "unexpected trailing data in render archive"
    );
    Ok(value)
}
impl Chunk {
    fn decode(self, id: AssetId, bytes: &[u8]) -> Result<MeshAsset> {
        ensure!(
            bytes.len() == self.len as usize && crc32(bytes) == self.crc,
            "HLOD payload checksum mismatch for {id:?}"
        );
        let g: Geometry = exact(bytes)?;
        let n = g.positions.len();
        ensure!(
            g.flags.contains(MeshFlags::PROXY_HLOD)
                && g.normals.len() == n
                && g.uvs.len() == n
                && !g.indices.is_empty()
                && g.indices.len().is_multiple_of(3)
                && g.indices.len() <= 3 * super::aggregate::MAX_MERGED_TRIANGLES
                && g.indices.iter().all(|&i| (i as usize) < n)
                && g.positions
                    .iter()
                    .chain(&g.normals)
                    .flatten()
                    .chain(g.uvs.iter().flatten())
                    .all(|v| v.is_finite()),
            "invalid indexed HLOD mesh {id:?}"
        );
        let mut mesh = MeshAsset {
            name: format!("hlod/{:016x}", id.0),
            flags: g.flags | MeshFlags::DAG_ELIGIBLE,
            positions: g.positions,
            normals: g.normals,
            uvs: g.uvs,
            indices: g.indices,
            joints: Vec::new(),
            weights: Vec::new(),
            bake_surface: None,
            bounds_center: [0.; 3],
            bounds_radius: 0.,
        };
        mesh.compute_bounds();
        Ok(mesh)
    }
    fn read(self, f: &mut File) -> Result<Vec<u8>> {
        f.seek(SeekFrom::Start(self.offset))?;
        let mut payload = vec![0; self.len as usize];
        f.read_exact(&mut payload)?;
        ensure!(
            crc32(&payload) == self.crc,
            "HLOD checksum mismatch at {}",
            self.offset
        );
        Ok(payload)
    }
}

/// Logical CPU residency of the currently installed cooked HLOD catalog.
#[derive(Clone, Copy, Default, Debug)]
pub struct ArchiveStats {
    pub decoded_bytes: u64,
    pub resident_meshes: usize,
    pub pending_meshes: usize,
    pub over_budget_bytes: u64,
    pub loads: u64,
    pub evictions: u64,
    pub page_changes: u64,
}

struct Resident {
    lease: Arc<engine_assets::StreamedMeshLease>,
    bytes: u64,
    idle_since: Option<u64>,
}

pub(super) struct Archive {
    path: Arc<PathBuf>,
    generation: u64,
    lane: IoLane,
    chunks: HashMap<AssetId, Chunk>,
    by_mesh: HashMap<AssetId, Vec<u32>>,
    resident: HashMap<AssetId, Resident>,
    demand: BTreeMap<AssetId, bool>,
    idle: BTreeSet<(u64, AssetId)>,
    stats: ArchiveStats,
    settled_cut: Option<u64>,
    pending: HashMap<AssetId, IoTicket<MeshAsset>>,
}

impl StaticScene {
    pub(crate) fn bind_index(&mut self, index: &mut RepresentationIndex) -> Result<()> {
        ensure!(
            self.pages.len() == index.page_count(),
            "representation directory length mismatch"
        );
        if let Some(archive) = &mut self.archive {
            archive.settled_cut = None;
            index.apply_archive_deltas(archive.by_mesh.iter().flat_map(|(mesh, ids)| {
                let cold = !archive.resident.contains_key(mesh);
                ids.iter().map(move |&id| (id, cold))
            }));
        }
        Ok(())
    }
}

fn signature(assets: &AssetRegistry, id: AssetId) -> u32 {
    let mut hashes = Vec::new();
    if let Some(m) = assets.get(AssetHandle::<MeshAsset>::new(id)) {
        hashes.extend([
            m.flags.0,
            crc32(&m.surface_key().to_le_bytes()),
            crc32(bytemuck::cast_slice(&m.positions)),
            crc32(bytemuck::cast_slice(&m.indices)),
            crc32(bytemuck::cast_slice(&m.normals)),
            crc32(bytemuck::cast_slice(&m.uvs)),
            crc32(bytemuck::cast_slice(&m.joints)),
            crc32(bytemuck::cast_slice(&m.weights)),
            crc32(bytemuck::bytes_of(&m.bounds_center)),
            m.bounds_radius.to_bits(),
            0u32,
        ]);
    }
    if let Some(mat) = assets.get(AssetHandle::<MaterialAsset>::new(id)) {
        hashes.push(crc32(
            &engine_assets::BakeSurface::new(&mat, assets)
                .key()
                .to_le_bytes(),
        ));
    }
    crc32(bytemuck::cast_slice(&hashes))
}

pub fn cook(world: &World, assets: &AssetRegistry, path: &Path) -> Result<bool> {
    let (Some(scene), Some(index)) = (
        world.resource::<StaticScene>(),
        world.representation_index(),
    ) else {
        return Ok(false);
    };
    let mut file = BufWriter::new(File::create_new(path)?);
    file.write_all(&[0; HEADER as usize])?;
    let mut source = scene
        .archive
        .as_ref()
        .map(|a| File::open(a.path.as_ref()))
        .transpose()?;
    let mut chunks = BTreeMap::new();
    let mut offset = HEADER;
    for page in scene.pages.iter().filter(|p| p.is_aggregate()) {
        let id = page.mesh;
        if chunks.contains_key(&id) {
            continue;
        }
        let bytes = if let Some(chunk) = scene
            .archive
            .as_ref()
            .filter(|a| a.cold(page))
            .and_then(|a| a.chunks.get(&id))
        {
            chunk.read(source.as_mut().unwrap())?
        } else {
            let m = assets
                .get(AssetHandle::<MeshAsset>::new(id))
                .context("missing HLOD mesh during cook")?;
            postcard::to_stdvec(&Geometry {
                flags: m.flags,
                positions: m.positions.clone(),
                normals: m.normals.clone(),
                uvs: m.uvs.clone(),
                indices: m.indices.clone(),
            })?
        };
        ensure!(
            bytes.len() as u64 <= MAX_CHUNK,
            "HLOD mesh exceeds per-job IO budget"
        );
        chunks.insert(
            id,
            Chunk {
                offset,
                len: bytes.len() as u32,
                crc: crc32(&bytes),
            },
        );
        file.write_all(&bytes)?;
        offset += bytes.len() as u64;
    }
    let directory = Directory {
        leaf_m: scene.leaf_m,
        nodes: index.nodes().to_vec(),
        pages: scene.pages.to_vec(),
        signatures: scene
            .dependencies
            .iter()
            .map(|&id| (id, signature(assets, id)))
            .collect(),
        chunks,
    };
    let bytes = postcard::to_stdvec(&directory)?;
    ensure!(
        bytes.len() as u64 <= MAX_DIRECTORY,
        "render directory exceeds maximum size"
    );
    file.write_all(&bytes)?;
    file.rewind()?;
    file.write_all(&MAGIC)?;
    file.write_all(&VERSION.to_le_bytes())?;
    file.write_all(&offset.to_le_bytes())?;
    file.write_all(&crc32(&bytes).to_le_bytes())?;
    file.flush()?;
    Ok(true)
}

pub fn install(
    world: &mut World,
    assets: &AssetRegistry,
    io: &IoPool,
    path: PathBuf,
) -> Result<()> {
    let cfg = world
        .config()
        .representation
        .context("render archive requires a representation grid")?;
    let mut file =
        File::open(&path).with_context(|| format!("open render catalog {}", path.display()))?;
    let size = file.metadata()?.len();
    let mut h = [0; HEADER as usize];
    file.read_exact(&mut h)?;
    ensure!(
        h[..8] == MAGIC && h[8..12] == VERSION.to_le_bytes(),
        "unsupported static render catalog"
    );
    let offset = u64::from_le_bytes(h[12..20].try_into()?);
    let crc = u32::from_le_bytes(h[20..].try_into()?);
    ensure!(
        offset >= HEADER && offset < size && size - offset <= MAX_DIRECTORY,
        "invalid render directory offset"
    );
    let bytes = Chunk {
        offset,
        len: (size - offset) as u32,
        crc,
    }
    .read(&mut file)?;
    let dir: Directory = exact(&bytes)?;
    ensure!(
        dir.leaf_m == cfg.leaf_m,
        "render grid changed, re-cook the package"
    );
    let index = RepresentationIndex::new(cfg, dir.nodes, dir.pages.len().try_into()?)?;
    validate(index.nodes(), &dir.pages, &dir.chunks, offset)?;
    let dependencies = dir
        .pages
        .iter()
        .filter(|p| !p.is_aggregate())
        .flat_map(|p| [p.mesh, p.material])
        .collect::<HashSet<_>>();
    let stale = dependencies
        .iter()
        .any(|&id| dir.signatures.get(&id).copied() != Some(signature(assets, id)));
    let mut by_mesh = HashMap::<AssetId, Vec<u32>>::with_capacity(dir.chunks.len());
    for page in dir.pages.iter().filter(|page| page.is_aggregate()) {
        by_mesh.entry(page.mesh).or_default().push(page.id);
    }
    ensure!(
        by_mesh.len() == dir.chunks.len(),
        "unreferenced HLOD payload"
    );
    let scene = StaticScene {
        leaf_m: dir.leaf_m,
        dependencies,
        mesh_cursor: assets.cursor_now_of::<MeshAsset>(),
        material_cursor: assets.cursor_now_of::<MaterialAsset>(),
        has_wind: dir.pages.iter().any(|p| p.wind),
        pages: dir.pages.into(),
        archive: Some(Archive {
            path: Arc::new(path),
            generation: u64::from(crc),
            lane: io.lane("RenderHlod", 32, 32 * 1024 * 1024),
            chunks: dir.chunks.into_iter().collect(),
            by_mesh,
            resident: HashMap::new(),
            demand: BTreeMap::new(),
            idle: BTreeSet::new(),
            stats: ArchiveStats::default(),
            settled_cut: None,
            pending: HashMap::new(),
        }),
    };
    if stale {
        let mut sources = build::Sources::default();
        sources.retain_pages(&scene, assets)?;
        return sources.publish(world, cfg, assets);
    }
    world.install_static_scene(scene, index)
}

fn validate(
    nodes: &[RepresentationNode],
    pages: &[Arc<StaticPage>],
    chunks: &BTreeMap<AssetId, Chunk>,
    end: u64,
) -> Result<()> {
    for c in chunks.values() {
        ensure!(
            c.offset >= HEADER
                && c.offset <= end
                && c.len > 0
                && u64::from(c.len) <= MAX_CHUNK.min(end - c.offset),
            "render mesh span outside file"
        );
    }
    for (id, p) in pages.iter().enumerate() {
        ensure!(
            id == p.id as usize
                && !p.rows.is_empty()
                && p.origin.is_finite()
                && p.center.is_finite()
                && p.radius.is_finite()
                && p.radius >= 0.
                && p.max_scale.is_finite()
                && p.max_scale > 0.
                && p.mesh.is_valid()
                && if p.is_aggregate() {
                    p.original_rows as usize >= p.rows.len()
                        && p.policy.mode != GeometryMode::Traditional
                } else {
                    p.original_rows as usize == p.rows.len()
                }
                && p.is_aggregate() == chunks.contains_key(&p.mesh)
                && p.rows.iter().all(|r| r.bounds[3] >= 0.
                    && r.radius_floor.is_finite()
                    && r.bounds
                        .iter()
                        .chain(r.model.iter().flatten())
                        .all(|v| v.is_finite())
                    && (r.wind_offset == u32::MAX
                        || (p.wind
                            && (r.wind_offset as usize).is_multiple_of(FOLIAGE_BONE_COUNT)
                            && (r.wind_offset as usize)
                                < engine_assets::FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT))),
            "invalid render page {id}"
        );
    }
    let mut leaves = Vec::<Vec<u32>>::with_capacity(nodes.len());
    for n in nodes {
        let original = if n.children.is_empty() {
            n.original.clone().collect::<Vec<_>>()
        } else {
            n.children
                .iter()
                .flat_map(|&i| std::mem::take(&mut leaves[i as usize]))
                .collect()
        };
        ensure!(
            original
                .iter()
                .all(|&i| !pages[i as usize].is_aggregate()
                    && pages[i as usize].horizon == n.horizon),
            "invalid original render coverage"
        );
        // Each currently supported aggregate is one inseparable page.
        ensure!(n.aggregate.len() <= 1, "unsupported split render aggregate");
        for i in n.aggregate.clone() {
            let p = &pages[i as usize];
            ensure!(
                p.sources.as_ref() == original
                    && !p.wind
                    && p.horizon == n.horizon
                    && p.original_rows as usize
                        == original
                            .iter()
                            .map(|&i| pages[i as usize].rows.len())
                            .sum::<usize>(),
                "incomplete render coverage for aggregate {i}"
            );
        }
        leaves.push(original);
    }
    Ok(())
}
