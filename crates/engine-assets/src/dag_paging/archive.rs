//! `.ndag` v13 content hashing, serialization, and metadata-only disk loading.

use super::{
    FixupChunk, FixupChunkHeader, GpuPagedClusterGroup, MAX_CLUSTERS_PER_PAGE, NDAG_VERSION,
    NdagHeader, PageStreamingState, PagedClusterDag, PagedDagMetadata, ROOT_PAGE_BYTES,
    STREAMING_PAGE_BYTES, codec, decode_streaming_page_blob, pack_dag_into_pages,
};
use crate::crc32;
use crate::dag_bvh::{
    DAG_BINARY_MAGIC, GpuBvhNode, MAX_MESHLET_TRIS, MAX_MESHLET_VERTS, SIMPLIFICATION_REVISION,
    bake_mesh_dag_bvh,
};
use crate::types::MeshAsset;
use anyhow::{Context, Result};
use bytemuck::Pod;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

pub(super) fn read_pod_vec<T: Pod>(buf: &[u8], cur: &mut usize, count: u32) -> Option<Vec<T>> {
    let nbytes = (count as usize).checked_mul(std::mem::size_of::<T>())?;
    let end = cur.checked_add(nbytes)?;
    if end > buf.len() {
        return None;
    }
    let mut v = vec![T::zeroed(); count as usize];
    bytemuck::cast_slice_mut(&mut v).copy_from_slice(&buf[*cur..end]);
    *cur = end;
    Some(v)
}

/// Deterministic 64-bit FNV-1a fingerprint for `.ndag` v13 (includes normals + flags + skinning + voxel mode).
pub fn compute_paged_dag_hash(mesh: &MeshAsset, allow_voxels: bool) -> u64 {
    let mut h: u64 = engine_core::FNV1A_64_OFFSET;
    let mut mix = |bytes: &[u8]| {
        h = engine_core::fnv1a_64_extend(h, bytes);
    };
    mix(&DAG_BINARY_MAGIC);
    mix(&NDAG_VERSION.to_le_bytes());
    mix(&(MAX_MESHLET_VERTS as u32).to_le_bytes());
    mix(&(MAX_MESHLET_TRIS as u32).to_le_bytes());
    mix(b"sah-frontier-v2");
    mix(b"triangle-work-v1");
    mix(&SIMPLIFICATION_REVISION.to_le_bytes());
    mix(&[allow_voxels as u8]);
    if allow_voxels {
        // Only voxel pages store sampled material. A material edit cannot
        // invalidate an otherwise identical triangle-only cut.
        mix(&mesh.surface_key().to_le_bytes());
        mix(b"voxel-budget-v4");
    }
    if mesh.has_skin_stream() {
        // Old skin pages could order tied influences differently on each cold bake.
        mix(b"skin-influence-order-v1");
    }
    mix(&mesh.flags.0.to_le_bytes());
    mix(&(mesh.positions.len() as u64).to_le_bytes());
    mix(&(mesh.normals.len() as u64).to_le_bytes());
    mix(&(mesh.indices.len() as u64).to_le_bytes());
    mix(&(mesh.uvs.len() as u64).to_le_bytes());
    mix(&(mesh.joints.len() as u64).to_le_bytes());
    mix(&(mesh.weights.len() as u64).to_le_bytes());
    mix(bytemuck::cast_slice(&mesh.positions));
    mix(bytemuck::cast_slice(&mesh.normals));
    mix(bytemuck::cast_slice(&mesh.indices));
    mix(bytemuck::cast_slice(&mesh.uvs));
    mix(bytemuck::cast_slice(&mesh.joints));
    mix(bytemuck::cast_slice(&mesh.weights));
    h
}

/// Content-addressed `.ndag` v13 filename (`dag_<hash16>.ndag`).
pub fn paged_dag_cache_filename(hash: u64) -> String {
    format!("dag_{hash:016x}.ndag")
}

impl PagedClusterDag {
    /// Serialize into canonical split `.ndag` v13 bytes:
    /// `[NdagHeader (80B) | Metadata + Root Pages (covered by header_crc32) | Streaming Pages (per-page CRC32)]`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let hdr_sz = std::mem::size_of::<NdagHeader>();
        let mut out = vec![0; hdr_sz];
        out.extend_from_slice(bytemuck::cast_slice(&self.bvh_nodes));
        out.extend_from_slice(bytemuck::cast_slice(&self.groups));
        let start = out.len();
        let mut states = self.page_states.clone();
        let end = start + size_of_val(states.as_slice());
        out.resize(end, 0);
        out.extend_from_slice(bytemuck::cast_slice(&self.page_dependencies));

        // Patch offsets after encoding. Never hold a second compressed archive.
        assert_eq!(states.len(), self.pages.len());
        let mut metadata_end = out.len();
        let mut encoder = codec::Encoder::default();
        for (i, (st, (fixup, payload))) in states.iter_mut().zip(&self.pages).enumerate() {
            let offset = out.len();
            out.extend_from_slice(&fixup.to_bytes());
            st.fixup_size = (out.len() - offset) as u32;
            encoder.append(&mut out, payload);
            st.bulk_offset = offset as u64;
            st.bulk_size = (out.len() - offset) as u32;
            st.page_crc32 = crc32(&out[offset..]);
            if i < self.num_root_pages as usize {
                metadata_end = out.len();
            }
        }
        out[start..end].copy_from_slice(bytemuck::cast_slice(&states));
        let metadata_and_roots_bytes = (metadata_end - hdr_sz) as u64;
        let header_crc32 = crc32(&out[hdr_sz..metadata_end]);
        let mut flags = 0u32;
        if self.has_voxel_bricks {
            flags |= 1 << 0;
        }
        if self.has_skin_stream {
            flags |= 1 << 1;
        }
        let hdr = NdagHeader {
            magic: DAG_BINARY_MAGIC,
            version: NDAG_VERSION,
            bvh_depth: self.bvh_depth,
            lod_level_count: self.lod_level_count,
            root_group_start: self.root_group_start,
            root_group_count: self.root_group_count,
            root_max_error: self.root_max_error,
            voxel_cluster_count: self.voxel_cluster_count,
            flags,
            header_crc32,
            bvh_nodes_len: self.bvh_nodes.len() as u32,
            groups_len: self.groups.len() as u32,
            num_root_pages: self.num_root_pages,
            num_streaming_pages: self.num_streaming_pages,
            dependencies_len: self.page_dependencies.len() as u32,
            total_meshlets: self.total_meshlets,
            metadata_and_roots_bytes,
            cuts: self.cuts,
        };
        out[..hdr_sz].copy_from_slice(bytemuck::bytes_of(&hdr));

        out
    }

    /// Atomically persist `.ndag` v13 to `path` via temp file + rename.
    pub fn write_to_file(&self, path: &Path) -> Result<usize> {
        let raw = self.to_bytes();
        crate::cache::publish(path, |file| file.write_all(&raw))
            .with_context(|| format!("persist NDAG {}", path.display()))?;
        Ok(raw.len())
    }

    /// Convert an in-memory `PagedClusterDag` directly into `PagedDagMetadata` (with in-memory streaming blobs)
    /// for cache-less unit tests.
    pub fn into_in_memory_metadata(self) -> PagedDagMetadata {
        let nr = (self.num_root_pages as usize).min(self.pages.len());
        let mut iter = self.pages.into_iter();
        let root_pages: Vec<(FixupChunk, Vec<u8>)> = iter.by_ref().take(nr).collect();
        let streaming_blobs: Vec<Vec<u8>> = iter
            .map(|(fixup, payload)| {
                let fb = fixup.to_bytes();
                let mut blob = Vec::with_capacity(fb.len() + payload.len());
                blob.extend_from_slice(&fb);
                blob.extend_from_slice(&payload);
                blob
            })
            .collect();
        PagedDagMetadata {
            bvh_nodes: self.bvh_nodes,
            bvh_depth: self.bvh_depth,
            groups: self.groups,
            page_states: self.page_states,
            page_dependencies: self.page_dependencies,
            root_pages,
            num_root_pages: self.num_root_pages,
            num_streaming_pages: self.num_streaming_pages,
            lod_level_count: self.lod_level_count,
            root_group_start: self.root_group_start,
            root_group_count: self.root_group_count,
            root_max_error: self.root_max_error,
            voxel_cluster_count: self.voxel_cluster_count,
            total_meshlets: self.total_meshlets,
            has_voxel_bricks: self.has_voxel_bricks,
            cuts: self.cuts,
            has_skin_stream: self.has_skin_stream,
            file_path: None,
            in_memory_streaming_blobs: Some(streaming_blobs),
        }
    }
}

impl PagedDagMetadata {
    /// Open `.ndag` v13 on disk and read **ONLY** `NdagHeader` + BVH + Groups + PageStates +
    /// Dependencies + Root Pages (NEVER reads multi-megabyte Streaming Pages into RAM!).
    pub fn load_from_file(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len();
        let hdr_sz = std::mem::size_of::<NdagHeader>();
        if (file_len as usize) < hdr_sz {
            return None;
        }
        let mut hdr_bytes = [0u8; std::mem::size_of::<NdagHeader>()];
        file.read_exact(&mut hdr_bytes).ok()?;
        let hdr: NdagHeader = bytemuck::try_pod_read_unaligned(&hdr_bytes).ok()?;
        if hdr.magic != DAG_BINARY_MAGIC || hdr.version != NDAG_VERSION {
            return None;
        }
        let meta_len = hdr.metadata_and_roots_bytes as usize;
        if (hdr_sz as u64).checked_add(hdr.metadata_and_roots_bytes)? > file_len {
            return None;
        }
        let mut meta_buf = vec![0u8; meta_len];
        file.read_exact(&mut meta_buf).ok()?;
        if crc32(&meta_buf) != hdr.header_crc32 {
            return None;
        }

        let mut cur = 0usize;
        let total_pages = hdr.num_root_pages.checked_add(hdr.num_streaming_pages)?;
        let bvh_nodes = read_pod_vec::<GpuBvhNode>(&meta_buf, &mut cur, hdr.bvh_nodes_len)?;
        let groups = read_pod_vec::<GpuPagedClusterGroup>(&meta_buf, &mut cur, hdr.groups_len)?;
        let page_states = read_pod_vec::<PageStreamingState>(&meta_buf, &mut cur, total_pages)?;
        let page_dependencies = read_pod_vec::<u32>(&meta_buf, &mut cur, hdr.dependencies_len)?;

        // Check the directory before any compressed page can reserve IO
        // credit or an upload. All offsets are contiguous in the archive.
        let mut offset = (hdr_sz + cur) as u64;
        for (idx, st) in page_states.iter().enumerate() {
            let root = idx < hdr.num_root_pages as usize;
            let limit = if root {
                ROOT_PAGE_BYTES
            } else {
                STREAMING_PAGE_BYTES
            };
            let stored = st.bulk_size.checked_sub(st.fixup_size)?;
            let deps = st.deps_start as usize;
            if st.is_root() != root
                || st.bulk_offset != offset
                || st.fixup_size < size_of::<FixupChunkHeader>() as u32
                || stored == 0
                || stored > st.page_size
                || st.page_size as usize > limit
                || !(1..=MAX_CLUSTERS_PER_PAGE).contains(&st.cluster_count)
                || page_dependencies
                    .get(deps..deps + st.deps_count as usize)?
                    .iter()
                    .any(|&d| d as usize >= idx)
            {
                return None;
            }
            offset = offset.checked_add(st.bulk_size.into())?;
        }
        if offset != file_len {
            return None;
        }

        // Decode ONLY pinned Root Pages `[0..num_root_pages)` from `meta_buf`
        let mut root_pages = Vec::with_capacity(hdr.num_root_pages as usize);
        for st in page_states.get(..hdr.num_root_pages as usize)? {
            let end = cur.checked_add(st.bulk_size as usize)?;
            if end > meta_buf.len() {
                return None;
            }
            let blob = &meta_buf[cur..end];
            if crc32(blob) != st.page_crc32 {
                return None;
            }
            let decoded = decode_streaming_page_blob(blob, st.fixup_size, st.page_size)?;
            root_pages.push(decoded);
            cur = end;
        }
        if cur != meta_buf.len() {
            return None;
        }

        Some(Self {
            bvh_nodes,
            bvh_depth: hdr.bvh_depth,
            groups,
            page_states,
            page_dependencies,
            root_pages,
            num_root_pages: hdr.num_root_pages,
            num_streaming_pages: hdr.num_streaming_pages,
            lod_level_count: hdr.lod_level_count,
            root_group_start: hdr.root_group_start,
            root_group_count: hdr.root_group_count,
            root_max_error: hdr.root_max_error,
            voxel_cluster_count: hdr.voxel_cluster_count,
            total_meshlets: hdr.total_meshlets,
            has_voxel_bricks: (hdr.flags & 1) != 0,
            cuts: hdr.cuts,
            has_skin_stream: (hdr.flags & 2) != 0,
            file_path: Some(path.to_path_buf()),
            in_memory_streaming_blobs: None,
        })
    }
}

/// Canonical runtime loader: reads ONLY metadata + pinned Root Pages from `.ndag` v13 on disk
/// (zero multi-MiB streaming page read!), or bakes in memory and optionally publishes to the writable cache.
/// Returns `(PagedDagMetadata, cache_hit)`.
pub fn load_or_bake_paged_dag_metadata(
    mesh: &MeshAsset,
    allow_voxels: bool,
    dirs: &crate::ArchiveDirs,
) -> Option<(PagedDagMetadata, bool)> {
    let name = (!dirs.is_empty())
        .then(|| paged_dag_cache_filename(compute_paged_dag_hash(mesh, allow_voxels)));
    if let Some(name) = &name
        && let Some(meta) = dirs.load(name, PagedDagMetadata::load_from_file)
    {
        return Some((meta, true));
    }
    let dag = bake_mesh_dag_bvh(mesh, allow_voxels)?;
    let paged = pack_dag_into_pages(mesh, &dag);
    if let (Some(dir), Some(name)) = (&dirs.writable, name) {
        let path = dir.join(name);
        match paged.write_to_file(&path) {
            Ok(_) => {
                if let Some(meta) = PagedDagMetadata::load_from_file(&path) {
                    return Some((meta, false));
                }
                eprintln!(
                    "DAG verification failed for {}, keeping pages in memory",
                    path.display()
                );
            }
            Err(err) => eprintln!(
                "DAG cache {} unavailable, keeping pages in memory: {err}",
                path.display()
            ),
        }
    }
    Some((paged.into_in_memory_metadata(), false))
}
