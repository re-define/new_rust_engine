//! UE 5.7+ Paged Virtual Geometry (`NDAG` v13): Self-Contained 64 KiB Root / 128 KiB Streaming
//! Pages, `FFixupChunk` Residency Patching & Acyclic Topological Page Dependencies (`dag_paging.rs`).
//!
//! Directly modeled on UE 5.10 `NaniteEncodePageAssignment.cpp`, `NaniteEncodeFixup.cpp`,
//! `NaniteFixupChunk.h`, and `NaniteStreamingManager.cpp::ApplyFixups`:
//! 1. **Self-Contained Physical Pages (`GpuGeomPageHeader`, 64 B)**:
//!    Every 64 KiB Root Page and 128 KiB Streaming Page packs page-local `GpuMeshlet[]`,
//!    deduplicated 24 B `GpuVertex[]`, optional 8 B `GpuSkinVertex[]`, packed local triangles,
//!    48 B `GpuVoxelBrick[]`, 24 B `GpuVoxelCell[]`, and `bone_influences[]` at 16 B alignment.
//!    DAG meshes require ZERO per-mesh `vertex_buf`/`skin_buf`/`index_buf` full-asset VRAM!
//! 2. **Acyclic Coarse-to-Fine Page Assignment**:
//!    Root cut groups (`parent_error == INF`) pack into pinned 64 KiB Root Pages; finer non-root
//!    groups sort strictly by `(lod_level DESC, Morton3D)` into 128 KiB Streaming Pages,
//!    mathematically guaranteeing `page(parent_group) <= page(child_group)` for every DAG edge.
//! 3. **Watertight `FFixupChunk` Install / Uninstall**:
//!    - Every parent cluster whose child group lives on a strictly finer streaming page `p > parent_p`
//!      starts with `MESHLET_FLAG_STREAMING_LEAF` set and `child_page_idx = p` packed into
//!      `flags[31:16]`.
//!    - Installing page `p` writes `GpuPagedClusterGroup[g].resident_page_cluster` and clears
//!      `MESHLET_FLAG_STREAMING_LEAF` on every parent cluster in `FixupChunk.parent_fixups`.
//!    - Evicting page `p` resets `resident_page_cluster = PHYS_PAGE_INVALID` and restores
//!      `MESHLET_FLAG_STREAMING_LEAF` on parent clusters — zero holes, zero double-draws!
//! 4. **Metadata-Only Disk Open**:
//!    `.ndag` v13 places `[NdagHeader | BVH | Groups | PageStates | Deps | RootPages]` at the
//!    head of the file and appends Streaming Pages at exact `bulk_offset`s so startup reads ONLY
//!    metadata + Root Pages, while the IO executor streams individual 128 KiB pages on demand.

mod archive;
mod codec;
mod pack;
mod raster;
#[cfg(test)]
mod tests;

pub use archive::{
    compute_paged_dag_hash, load_or_bake_paged_dag_metadata, paged_dag_cache_filename,
};
pub use codec::decode_streaming_page_blob;
pub use pack::pack_dag_into_pages;

use crate::dag_bvh::GpuBvhNode;
use bytemuck::{Pod, Zeroable};
use std::path::PathBuf;

/// Pinned Root Geometry Page size (`64 KiB`).
pub const ROOT_PAGE_BYTES: usize = 64 * 1024;
/// On-demand Streaming Geometry Page size (`128 KiB`).
pub const STREAMING_PAGE_BYTES: usize = 128 * 1024;
/// Maximum clusters inside any single physical geometry page (`9`-bit local index `0..511`).
pub const MAX_CLUSTERS_PER_PAGE: u32 = 512;
pub const CLUSTER_INDEX_BITS: u32 = 9;
pub const CLUSTER_INDEX_MASK: u32 = (1 << CLUSTER_INDEX_BITS) - 1;

/// High bit of packed `phys_page_cluster` indicating Root Pool (`64 KiB` stride) vs Streaming Pool (`128 KiB`).
pub const PHYS_PAGE_ROOT_BIT: u32 = 1 << 31;
/// Sentinel indicating a cluster group's page is NOT currently resident in VRAM.
pub const PHYS_PAGE_INVALID: u32 = 0xFFFF_FFFF;

/// Dynamic streaming-cut leaf flag patched by `FFixupChunk::ApplyFixups` (matches UE `NANITE_CLUSTER_FLAG_STREAMING_LEAF`).
pub const MESHLET_FLAG_STREAMING_LEAF: u32 = 1 << 1;
/// Sentinel stored in `GpuMeshlet.flags[31:16]` when a cluster has no finer streaming child page.
pub const CHILD_PAGE_NONE: u32 = 0xFFFF;

/// `GpuGeomPageHeader.page_flags` bit definitions.
pub const PAGE_FLAG_HAS_SKIN: u32 = 1 << 0;
pub const PAGE_FLAG_HAS_VOXELS: u32 = 1 << 1;
pub const PAGE_FLAG_IS_ROOT: u32 = 1 << 2;

/// `GroupFixup.flags` runtime installed bit.
pub const FIXUP_FLAG_INSTALLED: u32 = 1 << 0;

/// Canonical `NDAG` v13 archive version (64 B cache-line `GpuBvhNode`/`GpuMeshlet` + 32 B `GpuVoxelBrick`).
pub const NDAG_VERSION: u32 = 13;
const FIXUP_MAGIC: u32 = 0x4658_5550; // "FXUP"

#[inline]
pub const fn pack_page_cluster(is_root: bool, phys_page_slot: u32, local_cluster: u32) -> u32 {
    let root_bit = if is_root { PHYS_PAGE_ROOT_BIT } else { 0 };
    root_bit
        | ((phys_page_slot & 0x003F_FFFF) << CLUSTER_INDEX_BITS)
        | (local_cluster & CLUSTER_INDEX_MASK)
}

#[inline]
pub const fn pack_group_count_and_page(cluster_count: u32, resource_page_idx: u32) -> u32 {
    (cluster_count & 0xFFFF) | ((resource_page_idx & 0xFFFF) << 16)
}

#[inline]
pub const fn unpack_group_count_and_page(v: u32) -> (u32, u32) {
    (v & 0xFFFF, v >> 16)
}

#[inline]
pub const fn pack_meshlet_flags(base_flags: u32, child_resource_page_idx: u32) -> u32 {
    (base_flags & 0xFFFF) | ((child_resource_page_idx & 0xFFFF) << 16)
}

/// 64-byte per-asset Paged Cluster DAG BDA descriptor (`NDAG` v13), matching `GpuClusterAsset`
/// in `shaders/core/common.slang`. All cluster payloads live in the shared 64 KiB Root / 128 KiB
/// Streaming Physical Geometry Page Pools (`GpuOnly`) — zero per-asset cluster/vertex/index VRAM!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuClusterAsset {
    pub bvh_bda: u64,
    pub groups_bda: u64,
    pub bvh_node_count: u32,
    pub group_count: u32,
    pub meshlet_count: u32,
    pub bvh_depth: u32,
    pub voxel_cluster_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
    pub runtime_asset_id: u32,
    pub num_root_pages: u32,
    pub num_streaming_pages: u32,
    /// bit 0: HAS_VOXEL_BRICKS, bit 1: HAS_SKIN_STREAM
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GpuClusterAsset>() == 64);

/// 64-byte self-contained header at byte offset 0 of every 64 KiB Root / 128 KiB Streaming Geometry Page.
/// Matches `GpuGeomPageHeader` in `shaders/core/common.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuGeomPageHeader {
    pub cluster_count: u32,
    pub meshlets_off: u32,
    pub vertices_off: u32,
    pub skin_verts_off: u32,
    pub triangles_off: u32,
    pub bricks_off: u32,
    pub cells_off: u32,
    pub bone_inf_off: u32,
    pub payload_bytes: u32,
    pub page_flags: u32,
    pub runtime_asset_id: u32,
    pub resource_page_idx: u32,
    pub _pad: [u32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuGeomPageHeader>() == 64);

/// Slim 32-byte Paged GPU Cluster Group (`NDAG` v13) matching `GpuClusterGroup` in `shaders/core/common.slang`.
/// `resident_page_cluster` is patched atomically by `FFixupChunk` on page install / eviction!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuPagedClusterGroup {
    pub bounds_sphere: [f32; 4],
    pub geometric_error: f32,
    pub parent_error: f32,
    /// Packed `(is_root << 31) | (phys_page_slot << 9) | first_local_cluster`, or `PHYS_PAGE_INVALID`.
    pub resident_page_cluster: u32,
    /// Low 16b: `cluster_count`, High 16b: logical `resource_page_idx`.
    pub count_and_page: u32,
}
const _: () = assert!(std::mem::size_of::<GpuPagedClusterGroup>() == 32);

/// 40-byte per-page streaming metadata (UE 5.10 `FPageStreamingState` equivalent).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct PageStreamingState {
    /// Absolute byte offset in the `.ndag` v13 file for `[FixupChunk || stored payload]`.
    pub bulk_offset: u64,
    /// Disk and IO budget. A shorter payload encodes one independent LZ4 block.
    pub bulk_size: u32,
    /// Serialized `FixupChunk` byte length at start of the bulk slice.
    pub fixup_size: u32,
    /// Raw GPU page payload bytes (`<= ROOT_PAGE_BYTES` or `<= STREAMING_PAGE_BYTES`).
    pub page_size: u32,
    /// Start offset into `PagedDagMetadata::page_dependencies`.
    pub deps_start: u32,
    /// Count of parent dependency pages (`dep_page < this_page`).
    pub deps_count: u16,
    /// Finest (minimum) DAG LOD level contained on this page (`0` = LOD 0, used by LRU priority).
    pub lod_level: u8,
    /// Bit 0: `1` = Root Page, `0` = Streaming Page.
    pub flags: u8,
    /// IEEE 802.3 CRC32 over the exact on-disk `[FixupChunk || stored payload]` slice.
    pub page_crc32: u32,
    /// Number of `GpuMeshlet` records inside this page.
    pub cluster_count: u32,
    pub _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<PageStreamingState>() == 40);

impl PageStreamingState {
    #[inline]
    pub const fn is_root(&self) -> bool {
        (self.flags & 1) != 0
    }
}

/// 32-byte group-level residency fixup record (`FFixupChunk::FGroupFixup`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GroupFixup {
    pub group_idx: u32,
    pub first_part: u32,
    pub num_parts: u32,
    pub first_parent: u32,
    pub num_parents: u32,
    pub dep_start: u32,
    pub dep_count: u32,
    /// Runtime state bitmask (`FIXUP_FLAG_INSTALLED`).
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GroupFixup>() == 32);

/// 16-byte group-part location record (`FFixupChunk::FPartFixup`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct PartFixup {
    pub group_idx: u32,
    pub page_idx: u32,
    pub first_local_cluster: u32,
    pub cluster_count: u32,
}
const _: () = assert!(std::mem::size_of::<PartFixup>() == 16);

/// 16-byte parent-cluster leaf-bit toggle record (`FFixupChunk::FParentFixup`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct ParentFixup {
    pub parent_group_idx: u32,
    pub parent_page_idx: u32,
    pub parent_local_cluster: u32,
    pub child_page_idx: u32,
}
const _: () = assert!(std::mem::size_of::<ParentFixup>() == 16);

#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub(super) struct FixupChunkHeader {
    magic: u32,
    num_group_fixups: u32,
    num_part_fixups: u32,
    num_parent_fixups: u32,
}
const _: () = assert!(std::mem::size_of::<FixupChunkHeader>() == 16);

/// Per-page `FFixupChunk` executed on CPU during page install and eviction to maintain
/// strictly watertight DAG LOD cuts with zero holes and zero double-draws.
#[derive(Clone, Debug, Default)]
pub struct FixupChunk {
    pub group_fixups: Vec<GroupFixup>,
    pub part_fixups: Vec<PartFixup>,
    pub parent_fixups: Vec<ParentFixup>,
}

impl FixupChunk {
    pub fn to_bytes(&self) -> Vec<u8> {
        let hdr = FixupChunkHeader {
            magic: FIXUP_MAGIC,
            num_group_fixups: self.group_fixups.len() as u32,
            num_part_fixups: self.part_fixups.len() as u32,
            num_parent_fixups: self.parent_fixups.len() as u32,
        };
        let total = std::mem::size_of::<FixupChunkHeader>()
            + self.group_fixups.len() * std::mem::size_of::<GroupFixup>()
            + self.part_fixups.len() * std::mem::size_of::<PartFixup>()
            + self.parent_fixups.len() * std::mem::size_of::<ParentFixup>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(bytemuck::bytes_of(&hdr));
        out.extend_from_slice(bytemuck::cast_slice(&self.group_fixups));
        out.extend_from_slice(bytemuck::cast_slice(&self.part_fixups));
        out.extend_from_slice(bytemuck::cast_slice(&self.parent_fixups));
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let hsz = std::mem::size_of::<FixupChunkHeader>();
        if bytes.len() < hsz {
            return None;
        }
        let hdr: FixupChunkHeader = bytemuck::try_pod_read_unaligned(&bytes[..hsz]).ok()?;
        if hdr.magic != FIXUP_MAGIC {
            return None;
        }
        let mut cur = hsz;
        let group_fixups =
            archive::read_pod_vec::<GroupFixup>(bytes, &mut cur, hdr.num_group_fixups)?;
        let part_fixups = archive::read_pod_vec::<PartFixup>(bytes, &mut cur, hdr.num_part_fixups)?;
        let parent_fixups =
            archive::read_pod_vec::<ParentFixup>(bytes, &mut cur, hdr.num_parent_fixups)?;
        if cur != bytes.len() {
            return None;
        }
        Some(Self {
            group_fixups,
            part_fixups,
            parent_fixups,
        })
    }
}

/// 80-byte binary file header for `.ndag` v13 paged virtual geometry archives.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct NdagHeader {
    pub magic: [u8; 4],
    pub version: u32,
    pub bvh_depth: u32,
    pub lod_level_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
    pub voxel_cluster_count: u32,
    pub flags: u32,
    pub header_crc32: u32,
    pub bvh_nodes_len: u32,
    pub groups_len: u32,
    pub num_root_pages: u32,
    pub num_streaming_pages: u32,
    pub dependencies_len: u32,
    pub total_meshlets: u32,
    /// Byte length of the entire resident metadata + root pages section immediately following this header.
    pub metadata_and_roots_bytes: u64,
    pub cuts: crate::dag_bvh::CutStats,
}
const _: () = assert!(std::mem::size_of::<NdagHeader>() == 80);

/// Complete in-memory baked `NDAG` v13 archive (used during offline baking or cache-less tests).
#[derive(Clone, Debug)]
pub struct PagedClusterDag {
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub bvh_depth: u32,
    pub groups: Vec<GpuPagedClusterGroup>,
    pub page_states: Vec<PageStreamingState>,
    pub page_dependencies: Vec<u32>,
    /// All pages `[0..num_root_pages + num_streaming_pages)`: `(FixupChunk, raw_gpu_page_bytes)`.
    pub pages: Vec<(FixupChunk, Vec<u8>)>,
    pub num_root_pages: u32,
    pub num_streaming_pages: u32,
    pub lod_level_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
    pub voxel_cluster_count: u32,
    pub total_meshlets: u32,
    pub has_voxel_bricks: bool,
    pub cuts: crate::dag_bvh::CutStats,
    pub has_skin_stream: bool,
}

/// Lightweight runtime descriptor loaded at startup: holds ONLY BVH + Groups + PageStates +
/// pinned Root Pages + disk path. Streaming page bytes stay strictly on disk for the IO executor!
#[derive(Clone, Debug)]
pub struct PagedDagMetadata {
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub bvh_depth: u32,
    pub groups: Vec<GpuPagedClusterGroup>,
    pub page_states: Vec<PageStreamingState>,
    pub page_dependencies: Vec<u32>,
    /// Only Root Pages `[0..num_root_pages)` are resident in CPU/GPU at load time.
    pub root_pages: Vec<(FixupChunk, Vec<u8>)>,
    pub num_root_pages: u32,
    pub num_streaming_pages: u32,
    pub lod_level_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
    pub voxel_cluster_count: u32,
    pub total_meshlets: u32,
    pub has_voxel_bricks: bool,
    pub cuts: crate::dag_bvh::CutStats,
    pub has_skin_stream: bool,
    /// Backing `.ndag` v13 path on disk consumed by the IO executor for streaming pages.
    pub file_path: Option<PathBuf>,
    /// Fallback in-memory streaming blobs `[fixup || payload]` ONLY when `file_path` is `None` (tests).
    pub in_memory_streaming_blobs: Option<Vec<Vec<u8>>>,
}

/// Unpacked triangle buffers extracted directly from `.ndag` page payloads (used by vendor-agnostic
/// KHR ray-tracing fallback so static meshes can release cold CPU geometry on all GPU vendors).
#[derive(Clone, Debug, Default)]
pub struct UnpackedPageTriangles {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
}

/// Unpack every non-voxel triangle cluster in one raw 64 KiB `RootPage` or 128 KiB `StreamingPage`
/// payload and append its vertices and triangles into `out`.
pub fn append_page_triangles(payload: &[u8], out: &mut UnpackedPageTriangles) -> bool {
    let hdr_sz = std::mem::size_of::<GpuGeomPageHeader>();
    if payload.len() < hdr_sz {
        return false;
    }
    let hdr: GpuGeomPageHeader = bytemuck::pod_read_unaligned(&payload[..hdr_sz]);
    let cluster_count = hdr.cluster_count as usize;
    let m_off = hdr.meshlets_off as usize;
    let m_sz = std::mem::size_of::<crate::dag_bvh::GpuMeshlet>();
    let Some(m_end) = m_off.checked_add(cluster_count * m_sz) else {
        return false;
    };
    if m_end > payload.len() {
        return false;
    }
    let v_off = hdr.vertices_off as usize;
    let t_off = hdr.triangles_off as usize;
    let v_sz = std::mem::size_of::<crate::types::GpuVertex>();
    if v_off == 0 || t_off == 0 || v_off >= payload.len() || t_off >= payload.len() {
        return false;
    }
    let mut added = false;
    for chunk in payload[m_off..m_end].chunks_exact(m_sz) {
        let m: crate::dag_bvh::GpuMeshlet = bytemuck::pod_read_unaligned(chunk);
        if (m.flags & crate::dag_bvh::MESHLET_FLAG_VOXEL_BRICKS) != 0 {
            continue;
        }
        let vc = m.vertex_count() as usize;
        let tc = m.triangle_count() as usize;
        if vc == 0 || tc == 0 {
            continue;
        }
        let vs = v_off + m.vertex_offset() as usize * v_sz;
        let ve = vs + vc * v_sz;
        let ts = t_off + m.triangle_offset() as usize * 4;
        let te = ts + tc * 4;
        if ve > payload.len() || te > payload.len() {
            continue;
        }
        let base_v = out.positions.len() as u32;
        out.positions.reserve(vc);
        out.normals.reserve(vc);
        out.uvs.reserve(vc);
        for vchunk in payload[vs..ve].chunks_exact(v_sz) {
            let gv: crate::types::GpuVertex = bytemuck::pod_read_unaligned(vchunk);
            out.positions.push(gv.pos);
            out.normals
                .push(crate::types::unpack_oct_normal_snorm16x2(gv.oct_normal));
            out.uvs.push(gv.uv);
        }
        out.indices.reserve(tc * 3);
        for tchunk in payload[ts..te].chunks_exact(4) {
            let packed = u32::from_le_bytes(tchunk.try_into().unwrap());
            let i0 = packed & 0xFF;
            let i1 = (packed >> 8) & 0xFF;
            let i2 = (packed >> 16) & 0xFF;
            if (i0 as usize) < vc && (i1 as usize) < vc && (i2 as usize) < vc {
                out.indices
                    .extend_from_slice(&[base_v + i0, base_v + i1, base_v + i2]);
            }
        }
        added = true;
    }
    added
}
