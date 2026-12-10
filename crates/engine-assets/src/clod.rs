//! Binary `.clod` v2 parser directly compatible with `render_lab/assets/citadel/*.clod`
//! and companion `.pages`/`.index` 64 KiB virtual geometry archives.

use crate::types::MeshAsset;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"CLOD";
const VERSION: u32 = 2;
const FLAG_PLANT: u8 = 1 << 0;
const FLAG_PAGED: u8 = 1 << 2;

#[derive(Clone, Debug)]
pub struct ClodPlantBone {
    pub parent: Option<u16>,
    pub pivot: [f32; 3],
    pub bend: f32,
}

#[derive(Clone, Debug)]
pub struct ClodPlantData {
    pub bones: Vec<ClodPlantBone>,
    pub displacement_bound: f32,
    pub voxel_cell_size: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClodPagingMeta {
    pub unit_page_counts: Vec<u32>,
    pub group_local_unit: Vec<Option<u32>>,
    pub group_parents: Vec<Vec<u32>>,
}

#[derive(Clone, Debug)]
pub struct ClodStreams {
    pub gpu_clusters: u32,
    pub voxel_clusters: u32,
    pub brick_draws: u32,
    pub shadow_count: u32,
    pub shadow_elements: [u64; 2],
    pub level_widths: Vec<u32>,
    pub tree: Arc<[u8]>,
    pub groups: Arc<[u8]>,
    pub clusters: Arc<[u8]>,
    pub vertices: Arc<[u8]>,
    pub indices: Arc<[u8]>,
}

pub struct ClodArchive {
    pub mesh: MeshAsset,
    pub voxel_replacements: u32,
    pub meshlet_count: usize,
    pub dag_group_count: usize,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).context("truncated .clod stream")?;
        if end > self.buf.len() {
            bail!("truncated .clod stream at {} (need {n}, len {})", self.pos, self.buf.len());
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn pod_vec<T: bytemuck::Pod>(&mut self) -> Result<Vec<T>> {
        let count = self.u32()? as usize;
        let bytes = count
            .checked_mul(std::mem::size_of::<T>())
            .context(".clod pod_vec overflow")?;
        let raw = self.take(bytes)?;
        let mut out = vec![T::zeroed(); count];
        bytemuck::cast_slice_mut::<T, u8>(&mut out).copy_from_slice(raw);
        Ok(out)
    }
    fn arc_bytes(&mut self) -> Result<Arc<[u8]>> {
        let len = self.u32()? as usize;
        Ok(Arc::from(self.take(len)?))
    }
}

/// Load a pre-cooked `CLOD\x02` file from `assets/citadel/*.clod`, verifying its SHA-256 checksum
/// and decoding source mesh, plant wind/voxel data, Cluster LOD streams, and `.pages` paging metadata.
pub fn load_clod_v2(path: &Path) -> Result<ClodArchive> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    ensure!(bytes.len() >= 40, "file too small for .clod header");
    ensure!(&bytes[..4] == MAGIC, "invalid .clod magic in {}", path.display());
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    ensure!(version == VERSION, "unsupported .clod version {version}");
    let expected_hash: [u8; 32] = bytes[8..40].try_into().unwrap();
    let payload = &bytes[40..];
    ensure!(
        Sha256::digest(payload)[..] == expected_hash,
        "SHA-256 checksum mismatch in {}",
        path.display()
    );

    let mut r = Reader { buf: payload, pos: 0 };
    let flags = r.u8()?;
    let voxel_replacements = r.u32()?;
    let gpu_clusters = r.u32()?;
    let voxel_clusters = r.u32()?;
    let brick_draws = r.u32()?;

    let positions: Vec<[f32; 3]> = r.pod_vec()?;
    let normals: Vec<[f32; 3]> = r.pod_vec()?;
    let uvs: Vec<[f32; 2]> = r.pod_vec()?;
    let joints: Vec<[u16; 4]> = r.pod_vec()?;
    let weights: Vec<[f32; 4]> = r.pod_vec()?;
    let indices: Vec<u32> = r.pod_vec()?;

    let plant = if (flags & FLAG_PLANT) != 0 {
        let bone_count = r.u32()? as usize;
        let mut bones = Vec::with_capacity(bone_count);
        for _ in 0..bone_count {
            let pivot = [r.f32()?, r.f32()?, r.f32()?];
            let p = r.u16()?;
            let bend = r.f32()?;
            bones.push(ClodPlantBone {
                parent: (p != u16::MAX).then_some(p),
                pivot,
                bend,
            });
        }
        let displacement_bound = r.f32()?;
        let voxel_cell_size = match r.u8()? {
            0 => None,
            1 => Some(r.f32()?),
            other => bail!("invalid voxel_cell_size tag {other}"),
        };
        Some(ClodPlantData {
            bones,
            displacement_bound,
            voxel_cell_size,
        })
    } else {
        None
    };

    // Extract ONLY LOD0 finest leaf meshlets (`refined_group == u32::MAX`)!
    // `.clod` v2 concatenates all hierarchical LOD levels (`LOD0 + LOD1 + ... + LODn`) into `indices`;
    // rendering non-leaf coarse meshlets alongside leaf meshlets stacks up to 10 coplanar shells
    // directly on top of each other causing severe Z-fighting (especially on Corinthian Arches) and 2x GPU waste.
    let meshlet_count = r.u32()? as usize;
    let total_tris = indices.len() / 3;
    let mut lod0_indices: Vec<u32> = Vec::with_capacity(indices.len() / 2 + 64);
    for _ in 0..meshlet_count {
        let refined_group = r.u32()?;
        let tri_count = r.u32()? as usize;
        let raw_tris = r.take(tri_count * 4)?;
        if refined_group == u32::MAX {
            for chunk in raw_tris.chunks_exact(4) {
                let tri_idx = u32::from_le_bytes(chunk.try_into().unwrap()) as usize;
                if tri_idx < total_tris {
                    let base = tri_idx * 3;
                    lod0_indices.extend_from_slice(&indices[base..base + 3]);
                }
            }
        }
    }
    let final_indices = if !lod0_indices.is_empty() {
        lod0_indices
    } else {
        indices
    };

    let dag_group_count = r.u32()? as usize;
    for _ in 0..dag_group_count {
        let _center = [r.f32()?, r.f32()?, r.f32()?];
        let _radius = r.f32()?;
        let _error = r.f32()?;
        let ml_count = r.u32()? as usize;
        let _ = r.take(ml_count * 4)?;
    }

    let shadow_count = r.u32()?;
    let shadow_elements = [r.u64()?, r.u64()?];
    let level_widths: Vec<u32> = r.pod_vec()?;
    let tree = r.arc_bytes()?;
    let groups = r.arc_bytes()?;
    let clusters = r.arc_bytes()?;
    let vertices = r.arc_bytes()?;
    let stream_indices = r.arc_bytes()?;

    let paging_meta = if (flags & FLAG_PAGED) != 0 {
        let meta_bytes = r.arc_bytes()?;
        Some(serde_json::from_slice::<ClodPagingMeta>(&meta_bytes)?)
    } else {
        None
    };

    let pages_path = path.with_extension("pages");
    let pages_path = pages_path.is_file().then_some(pages_path);

    let mut flags = crate::types::MeshFlags::EXPLICIT_SET | crate::types::MeshFlags::DAG_ELIGIBLE;
    if plant.is_some() {
        flags = flags | crate::types::MeshFlags::FOLIAGE_VOXEL_DAG;
    }
    let mut mesh = MeshAsset {
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "clod_mesh".into()),
        positions,
        normals,
        uvs,
        joints,
        weights,
        indices: final_indices,
        bounds_center: [0.0; 3],
        bounds_radius: 0.0,
        flags,
        clod_streams: Some(ClodStreams {
            gpu_clusters,
            voxel_clusters,
            brick_draws,
            shadow_count,
            shadow_elements,
            level_widths,
            tree,
            groups,
            clusters,
            vertices,
            indices: stream_indices,
        }),
        clod_paging: paging_meta,
        pages_path,
        plant,
    };
    mesh.compute_bounds();

    Ok(ClodArchive {
        mesh,
        voxel_replacements,
        meshlet_count,
        dag_group_count,
    })
}
