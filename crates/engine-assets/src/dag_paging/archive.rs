//! `.ndag` v13 content hashing, serialization, and metadata-only disk loading.

use super::{
    CHILD_PAGE_NONE, FixupChunk, FixupChunkHeader, GpuGeomPageHeader, GpuPagedClusterGroup,
    GroupFixup, MAX_CLUSTERS_PER_PAGE, NDAG_VERSION, NdagHeader, PAGE_FLAG_IS_ROOT,
    PHYS_PAGE_INVALID, PageStreamingState, PagedClusterDag, PagedDagMetadata, ParentFixup,
    PartFixup, ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES, codec, decode_streaming_page_blob,
    pack_dag_into_pages, unpack_group_count_and_page,
};
use crate::crc32;
use crate::dag_bvh::{
    DAG_BINARY_MAGIC, GpuBvhNode, GpuMeshlet, MAX_BVH_FANOUT, MAX_MESHLET_TRIS, MAX_MESHLET_VERTS,
    SIMPLIFICATION_REVISION, bake_mesh_dag_bvh,
};
use crate::types::MeshAsset;
use anyhow::{Context, Result};
use bytemuck::Pod;
use crc32fast::Hasher;
use std::fs::File;
use std::io::{BufReader, Read, Write};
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

// The v13 CRC covers the directory and pinned pages, not the header itself.
// Bound every table by the packer's topology before using any count to allocate.
impl NdagHeader {
    fn directory_end(&self, file_len: u64) -> Option<u64> {
        let pages = self.num_root_pages.checked_add(self.num_streaming_pages)?;
        if self.magic != DAG_BINARY_MAGIC
            || self.version != NDAG_VERSION
            || self.num_root_pages == 0
            || pages >= CHILD_PAGE_NONE
            || self.num_root_pages > self.root_group_count
            || self.root_group_start.checked_add(self.root_group_count)? != self.groups_len
            || !(pages..=self.total_meshlets).contains(&self.groups_len)
            || self.total_meshlets > pages * MAX_CLUSTERS_PER_PAGE
            || self.voxel_cluster_count > self.total_meshlets
            // BVH8 has one leaf per group and no unary interior nodes.
            || !(self.groups_len..2 * self.groups_len).contains(&self.bvh_nodes_len)
            // A parent cluster targets one group, recorded at group and page level.
            || self.dependencies_len > 2 * self.total_meshlets
        {
            return None;
        }
        let bytes = u64::from(self.bvh_nodes_len) * size_of::<GpuBvhNode>() as u64
            + u64::from(self.groups_len) * size_of::<GpuPagedClusterGroup>() as u64
            + u64::from(pages) * size_of::<PageStreamingState>() as u64
            + u64::from(self.dependencies_len) * size_of::<u32>() as u64;
        // Pinned roots never patch a parent on another page.
        let root_limit = ROOT_PAGE_BYTES
            + size_of::<FixupChunkHeader>()
            + MAX_CLUSTERS_PER_PAGE as usize * (size_of::<GroupFixup>() + size_of::<PartFixup>());
        let root_bytes = self.metadata_and_roots_bytes.checked_sub(bytes)?;
        let header = size_of::<Self>() as u64;
        ((1..=u64::from(self.num_root_pages) * root_limit as u64).contains(&root_bytes)
            && header.checked_add(self.metadata_and_roots_bytes)? <= file_len)
            .then_some(header + bytes)
    }
}

fn read_table<T: Pod>(input: &mut impl Read, count: u32, crc: &mut Hasher) -> Option<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(count as usize).ok()?;
    out.resize(count as usize, T::zeroed());
    let bytes = bytemuck::cast_slice_mut(&mut out);
    input.read_exact(bytes).ok()?;
    crc.update(bytes);
    Some(out)
}

fn valid_bvh(hdr: &NdagHeader, nodes: &[GpuBvhNode]) -> bool {
    let mut depth = 0;
    let mut leaves = 0;
    for (i, node) in nodes.iter().enumerate() {
        let start = node.first_child_or_group as usize;
        let count = node.child_count() as usize;
        depth = depth.max(node.level() + 1);
        if count == 0 {
            leaves += 1;
            if start >= hdr.groups_len as usize {
                return false;
            }
        } else {
            let Some(children) = nodes.get(start..).and_then(|tail| tail.get(..count)) else {
                return false;
            };
            if count > MAX_BVH_FANOUT
                || start <= i
                || children.iter().any(|n| n.level() != node.level() + 1)
            {
                return false;
            }
        }
    }
    leaves == hdr.groups_len && depth == hdr.bvh_depth && nodes[0].level() == 0
}

// Check every physical page's I/O and upload budget before reading even the
// first root. A single-root archive may also contain non-root groups.
fn validate_directory(
    hdr: &NdagHeader,
    groups: &[GpuPagedClusterGroup],
    states: &[PageStreamingState],
    dependencies: &[u32],
    mut offset: u64,
    file_len: u64,
) -> Option<()> {
    let mut counts = vec![(0u32, 0u32); states.len()];
    for (i, group) in groups.iter().enumerate() {
        let (clusters, page) = unpack_group_count_and_page(group.count_and_page);
        let root = i >= hdr.root_group_start as usize;
        let (n, sum) = counts.get_mut(page as usize)?;
        *n += 1;
        *sum = sum.checked_add(clusters)?;
        if clusters == 0
            || *sum > MAX_CLUSTERS_PER_PAGE
            || group.resident_page_cluster != PHYS_PAGE_INVALID
            || group.parent_error.is_infinite() != root
            || (root && page >= hdr.num_root_pages)
        {
            return None;
        }
    }
    let mut total = 0;
    let mut deps_end = 0;
    for (idx, (st, (n, clusters))) in states.iter().zip(counts).enumerate() {
        let root = idx < hdr.num_root_pages as usize;
        let limit = if root {
            ROOT_PAGE_BYTES
        } else {
            STREAMING_PAGE_BYTES
        };
        let minimum = size_of::<GpuGeomPageHeader>() + clusters as usize * size_of::<GpuMeshlet>();
        let stored = st.bulk_size.checked_sub(st.fixup_size)?;
        // Every v13 group has one part. Only clusters on strictly earlier
        // dependency pages can contribute additional parent fixups.
        let base = size_of::<FixupChunkHeader>()
            + n as usize * (size_of::<GroupFixup>() + size_of::<PartFixup>());
        let parent_bytes = (st.fixup_size as usize).checked_sub(base)?;
        let parents = parent_bytes / size_of::<ParentFixup>();
        let start = st.deps_start as usize;
        let per_group = dependencies.get(deps_end..start)?;
        deps_end = start.checked_add(st.deps_count as usize)?;
        let deps = dependencies.get(start..deps_end)?;
        let available_parents = deps.iter().try_fold(0usize, |sum, &d| {
            Some(sum + states[..idx].get(d as usize)?.cluster_count as usize)
        })?;
        if st.is_root() != root
            || st.bulk_offset != offset
            || clusters == 0
            || st.cluster_count != clusters
            || !(minimum..=limit).contains(&(st.page_size as usize))
            || !st.page_size.is_multiple_of(16)
            || stored == 0
            || stored > st.page_size
            || !parent_bytes.is_multiple_of(size_of::<ParentFixup>())
            || (root && parents != 0)
            || !(deps.len()..=parents).contains(&per_group.len())
            || parents > available_parents
            || deps.windows(2).any(|w| w[0] >= w[1])
            || per_group.iter().any(|d| deps.binary_search(d).is_err())
        {
            return None;
        }
        total += clusters;
        offset = offset.checked_add(st.bulk_size.into())?;
        if idx + 1 == hdr.num_root_pages as usize
            && offset != size_of::<NdagHeader>() as u64 + hdr.metadata_and_roots_bytes
        {
            return None;
        }
    }
    (offset == file_len && total == hdr.total_meshlets && deps_end == dependencies.len())
        .then_some(())
}

fn validate_root(
    index: usize,
    state: &PageStreamingState,
    groups: &[GpuPagedClusterGroup],
    fixup: &FixupChunk,
    bytes: &[u8],
) -> Option<()> {
    let page: GpuGeomPageHeader =
        bytemuck::try_pod_read_unaligned(bytes.get(..size_of::<GpuGeomPageHeader>())?).ok()?;
    if page.resource_page_idx as usize != index
        || page.cluster_count != state.cluster_count
        || page.page_flags & PAGE_FLAG_IS_ROOT == 0
        || !fixup.parent_fixups.is_empty()
        || fixup.group_fixups.len() != fixup.part_fixups.len()
        || fixup
            .part_fixups
            .windows(2)
            .any(|p| p[0].group_idx >= p[1].group_idx)
    {
        return None;
    }
    let mut local = 0;
    for (i, (g, part)) in fixup
        .group_fixups
        .iter()
        .zip(&fixup.part_fixups)
        .enumerate()
    {
        let group = groups.get(g.group_idx as usize)?;
        if g.first_part as usize != i
            || g.num_parts != 1
            || g.num_parents != 0
            || g.dep_count != 0
            || g.flags != 0
            || g.group_idx != part.group_idx
            || part.page_idx as usize != index
            || part.first_local_cluster != local
            || unpack_group_count_and_page(group.count_and_page)
                != (part.cluster_count, part.page_idx)
        {
            return None;
        }
        local += part.cluster_count;
    }
    (local == page.cluster_count).then_some(())
}

impl PagedDagMetadata {
    /// Read the directory into its final typed tables and reuse a single buffer
    /// for stored root pages. The bounded reader cannot prefetch a streaming page.
    pub fn load_from_file(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len();
        let mut hdr = NdagHeader::default();
        file.read_exact(bytemuck::bytes_of_mut(&mut hdr)).ok()?;
        let directory_end = hdr.directory_end(file_len)?;
        let mut input = BufReader::with_capacity(
            hdr.metadata_and_roots_bytes.min(8192) as usize,
            file.take(hdr.metadata_and_roots_bytes),
        );
        let mut crc = Hasher::new();
        let total_pages = hdr.num_root_pages + hdr.num_streaming_pages;
        let bvh_nodes = read_table(&mut input, hdr.bvh_nodes_len, &mut crc)?;
        if !valid_bvh(&hdr, &bvh_nodes) {
            return None;
        }
        let groups = read_table(&mut input, hdr.groups_len, &mut crc)?;
        let page_states = read_table(&mut input, total_pages, &mut crc)?;
        let page_dependencies = read_table(&mut input, hdr.dependencies_len, &mut crc)?;
        validate_directory(
            &hdr,
            &groups,
            &page_states,
            &page_dependencies,
            directory_end,
            file_len,
        )?;

        let mut root_pages = Vec::with_capacity(hdr.num_root_pages as usize);
        let mut blob = Vec::new();
        for (idx, st) in page_states[..hdr.num_root_pages as usize]
            .iter()
            .enumerate()
        {
            blob.resize(st.bulk_size as usize, 0);
            input.read_exact(&mut blob).ok()?;
            if crc32(&blob) != st.page_crc32 {
                return None;
            }
            crc.update(&blob);
            let (fixup, bytes) = decode_streaming_page_blob(&blob, st.fixup_size, st.page_size)?;
            validate_root(idx, st, &groups, &fixup, &bytes)?;
            root_pages.push((fixup, bytes));
        }
        if crc.finalize() != hdr.header_crc32 {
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

/// A borrowed mesh revision and its exact archive key. Callers can deduplicate
/// candidates before loading without ever supplying a key for a different mesh.
pub struct MeshBake<'a> {
    mesh: &'a MeshAsset,
    allow_voxels: bool,
    key: u64,
}

impl<'a> MeshBake<'a> {
    pub fn new(mesh: &'a MeshAsset, allow_voxels: bool) -> Self {
        Self {
            mesh,
            allow_voxels,
            key: compute_paged_dag_hash(mesh, allow_voxels),
        }
    }

    pub fn mesh(&self) -> &'a MeshAsset {
        self.mesh
    }

    pub fn key(&self) -> u64 {
        self.key
    }

    /// Load a validated archive or publish the new pages to the writable cache.
    pub fn load_or_bake(&self, dirs: &crate::ArchiveDirs) -> Option<(PagedDagMetadata, bool)> {
        let name = paged_dag_cache_filename(self.key);
        if let Some(meta) = dirs.load(&name, PagedDagMetadata::load_from_file) {
            return Some((meta, true));
        }
        let paged = bake_pages(self.mesh, self.allow_voxels)?;
        if let Some(dir) = &dirs.writable {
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
}

fn bake_pages(mesh: &MeshAsset, allow_voxels: bool) -> Option<PagedClusterDag> {
    let dag = bake_mesh_dag_bvh(mesh, allow_voxels)?;
    Some(pack_dag_into_pages(mesh, &dag))
}

/// Interactive loader for metadata and pinned roots. Cacheless builds skip hashing.
pub fn load_or_bake_paged_dag_metadata(
    mesh: &MeshAsset,
    allow_voxels: bool,
    dirs: &crate::ArchiveDirs,
) -> Option<(PagedDagMetadata, bool)> {
    if dirs.is_empty() {
        return Some((
            bake_pages(mesh, allow_voxels)?.into_in_memory_metadata(),
            false,
        ));
    }
    MeshBake::new(mesh, allow_voxels).load_or_bake(dirs)
}
