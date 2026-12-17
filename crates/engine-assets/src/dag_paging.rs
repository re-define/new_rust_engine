//! UE 5.7+ Paged Virtual Geometry (`NDAG` v12): Self-Contained 64 KiB Root / 128 KiB Streaming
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
//!    `.ndag` v12 places `[NdagHeader | BVH | Groups | PageStates | Deps | RootPages]` at the
//!    head of the file and appends Streaming Pages at exact `bulk_offset`s so startup reads ONLY
//!    metadata + Root Pages, while the IO executor streams individual 128 KiB pages on demand.

mod codec;
mod raster;
pub use codec::decode_streaming_page_blob;

use crate::crc32;
use crate::dag_bvh::{
    BakedClusterDag, DAG_BINARY_MAGIC, GpuBvhNode, GpuMeshlet, GpuVoxelBrick, GpuVoxelCell,
    MESHLET_FLAG_VOXEL_BRICKS, bake_mesh_dag_bvh, morton3d,
};
use crate::types::{GpuSkinVertex, GpuVertex, MeshAsset, pack_skin_vertex};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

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

/// Canonical `NDAG` v12 archive version.
pub const NDAG_VERSION: u32 = 12;
const FIXUP_MAGIC: u32 = 0x4658_5550; // "FXUP"

#[inline]
pub const fn pack_page_cluster(is_root: bool, phys_page_slot: u32, local_cluster: u32) -> u32 {
    ((is_root as u32) << 31)
        | ((phys_page_slot & 0x003F_FFFF) << CLUSTER_INDEX_BITS)
        | (local_cluster & CLUSTER_INDEX_MASK)
}

#[inline]
pub const fn unpack_page_cluster(packed: u32) -> (bool, u32, u32) {
    (
        (packed & PHYS_PAGE_ROOT_BIT) != 0,
        (packed >> CLUSTER_INDEX_BITS) & 0x003F_FFFF,
        packed & CLUSTER_INDEX_MASK,
    )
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

#[inline]
pub const fn align_up_usize(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

/// 64-byte per-asset Paged Cluster DAG BDA descriptor (`NDAG` v12), matching `GpuClusterAsset`
/// in `shaders/common.slang`. All cluster payloads live in the shared 64 KiB Root / 128 KiB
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
/// Matches `GpuGeomPageHeader` in `shaders/common.slang`.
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

/// Slim 32-byte Paged GPU Cluster Group (`NDAG` v12) matching `GpuClusterGroup` in `shaders/common.slang`.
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
    /// Absolute byte offset in the `.ndag` v12 file for `[FixupChunk || stored payload]`.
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
struct FixupChunkHeader {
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
        fn read_slice<T: Pod>(buf: &[u8], cur: &mut usize, count: u32) -> Option<Vec<T>> {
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
        let group_fixups = read_slice::<GroupFixup>(bytes, &mut cur, hdr.num_group_fixups)?;
        let part_fixups = read_slice::<PartFixup>(bytes, &mut cur, hdr.num_part_fixups)?;
        let parent_fixups = read_slice::<ParentFixup>(bytes, &mut cur, hdr.num_parent_fixups)?;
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

/// 80-byte binary file header for `.ndag` v12 paged virtual geometry archives.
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

/// Complete in-memory baked `NDAG` v12 archive (used during offline baking or cache-less tests).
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
    /// Backing `.ndag` v12 path on disk consumed by the IO executor for streaming pages.
    pub file_path: Option<PathBuf>,
    /// Fallback in-memory streaming blobs `[fixup || payload]` ONLY when `file_path` is `None` (tests).
    pub in_memory_streaming_blobs: Option<Vec<Vec<u8>>>,
}

struct GroupMetrics {
    cluster_count: u32,
    tri_verts: usize,
    tri_indices: usize,
    voxel_bricks: usize,
    voxel_cells: usize,
    bone_infs: usize,
}

fn measure_group(dag: &BakedClusterDag, g_idx: usize) -> GroupMetrics {
    let g = dag.groups[g_idx];
    let mut m = GroupMetrics {
        cluster_count: g.cluster_count,
        tri_verts: 0,
        tri_indices: 0,
        voxel_bricks: 0,
        voxel_cells: 0,
        bone_infs: 0,
    };
    let s = g.first_cluster as usize;
    let e = (s + g.cluster_count as usize).min(dag.meshlets.len());
    for cl in &dag.meshlets[s..e] {
        if (cl.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0 {
            m.voxel_bricks += cl.vertex_count as usize;
            m.voxel_cells += cl.triangle_count as usize;
        } else {
            m.tri_verts += cl.vertex_count as usize;
            m.tri_indices += cl.triangle_count as usize;
        }
        m.bone_infs += cl.bone_influence_count as usize;
    }
    m
}

const fn compute_page_bytes(
    clusters: usize,
    tri_verts: usize,
    tri_indices: usize,
    voxel_bricks: usize,
    voxel_cells: usize,
    bone_infs: usize,
    has_skin: bool,
) -> usize {
    let mut cur = std::mem::size_of::<GpuGeomPageHeader>();
    cur = align_up_usize(cur, 16) + clusters * std::mem::size_of::<GpuMeshlet>();
    if tri_verts > 0 {
        cur = align_up_usize(cur, 16) + tri_verts * std::mem::size_of::<GpuVertex>();
        if has_skin {
            cur = align_up_usize(cur, 16) + tri_verts * std::mem::size_of::<GpuSkinVertex>();
        }
    }
    if tri_indices > 0 {
        cur = align_up_usize(cur, 16) + tri_indices * std::mem::size_of::<u32>();
    }
    if voxel_bricks > 0 {
        cur = align_up_usize(cur, 16) + voxel_bricks * std::mem::size_of::<GpuVoxelBrick>();
    }
    if voxel_cells > 0 {
        cur = align_up_usize(cur, 16) + voxel_cells * std::mem::size_of::<GpuVoxelCell>();
    }
    if bone_infs > 0 {
        cur = align_up_usize(cur, 16) + bone_infs * std::mem::size_of::<u32>();
    }
    align_up_usize(cur, 16)
}

// Groups are installed atomically. A retained cut may reach the root without
// any reduction, so even the largest legal group must fit the smaller page.
const _: () = {
    use crate::dag_bvh::{
        MAX_BRICKS_PER_VOXEL_CLUSTER, MAX_CLUSTER_BONE_INFLUENCES, MAX_MESHLET_TRIS,
        MAX_MESHLET_VERTS, MAX_VOXEL_CELLS, MAX_VOXEL_GROUP, triangle_group_limit,
    };
    const fn triangle_bytes(skin: bool) -> usize {
        let n = triangle_group_limit(skin);
        compute_page_bytes(
            n,
            n * MAX_MESHLET_VERTS,
            n * MAX_MESHLET_TRIS,
            0,
            0,
            if skin {
                n * MAX_CLUSTER_BONE_INFLUENCES
            } else {
                0
            },
            skin,
        )
    }
    assert!(triangle_bytes(false) <= ROOT_PAGE_BYTES);
    assert!(triangle_bytes(true) <= ROOT_PAGE_BYTES);
    assert!(
        compute_page_bytes(
            MAX_VOXEL_GROUP,
            0,
            0,
            MAX_VOXEL_GROUP * MAX_BRICKS_PER_VOXEL_CLUSTER,
            MAX_VOXEL_GROUP * MAX_VOXEL_CELLS,
            MAX_VOXEL_GROUP * MAX_CLUSTER_BONE_INFLUENCES,
            true
        ) <= ROOT_PAGE_BYTES
    );
    assert!(ROOT_PAGE_BYTES <= STREAMING_PAGE_BYTES);
};

struct PageBuilderAcc {
    groups: Vec<usize>,
    clusters: usize,
    tri_verts: usize,
    tri_indices: usize,
    voxel_bricks: usize,
    voxel_cells: usize,
    bone_infs: usize,
}

impl PageBuilderAcc {
    fn new() -> Self {
        Self {
            groups: Vec::new(),
            clusters: 0,
            tri_verts: 0,
            tri_indices: 0,
            voxel_bricks: 0,
            voxel_cells: 0,
            bone_infs: 0,
        }
    }

    fn can_fit(&self, gm: &GroupMetrics, has_skin: bool, max_bytes: usize) -> bool {
        if self.clusters + (gm.cluster_count as usize) > MAX_CLUSTERS_PER_PAGE as usize {
            return false;
        }
        let next_bytes = compute_page_bytes(
            self.clusters + gm.cluster_count as usize,
            self.tri_verts + gm.tri_verts,
            self.tri_indices + gm.tri_indices,
            self.voxel_bricks + gm.voxel_bricks,
            self.voxel_cells + gm.voxel_cells,
            self.bone_infs + gm.bone_infs,
            has_skin,
        );
        next_bytes <= max_bytes
    }

    fn push(&mut self, g_idx: usize, gm: &GroupMetrics) {
        self.groups.push(g_idx);
        self.clusters += gm.cluster_count as usize;
        self.tri_verts += gm.tri_verts;
        self.tri_indices += gm.tri_indices;
        self.voxel_bricks += gm.voxel_bricks;
        self.voxel_cells += gm.voxel_cells;
        self.bone_infs += gm.bone_infs;
    }
}

/// Pack a baked Unified Tri+Voxel `BakedClusterDag` + `MeshAsset` vertices into self-contained
/// 64 KiB Root Pages + 128 KiB Streaming Pages with exact acyclic `FFixupChunk` dependency tables.
pub fn pack_dag_into_pages(mesh: &MeshAsset, dag: &BakedClusterDag) -> PagedClusterDag {
    let has_skin = mesh.has_skin_stream();
    let num_groups = dag.groups.len();

    let metrics: Vec<GroupMetrics> = (0..num_groups).map(|g| measure_group(dag, g)).collect();

    // Check if the ENTIRE asset fits inside a single 64 KiB Root Page (zero streaming overhead for small props!)
    let mut whole_acc = PageBuilderAcc::new();
    let mut fits_single_root = true;
    for (g_idx, gm) in metrics.iter().enumerate() {
        if whole_acc.can_fit(gm, has_skin, ROOT_PAGE_BYTES) {
            whole_acc.push(g_idx, gm);
        } else {
            fits_single_root = false;
            break;
        }
    }

    let mut page_group_lists: Vec<(bool /* is_root */, Vec<usize>)> = Vec::new();
    if fits_single_root && !whole_acc.groups.is_empty() {
        page_group_lists.push((true, whole_acc.groups));
    } else {
        // 1. Pack all Root Groups `[root_group_start..num_groups)` into pinned 64 KiB Root Page(s).
        let root_start = (dag.root_group_start as usize).min(num_groups);
        let mut cur_root = PageBuilderAcc::new();
        for (g_idx, gm) in metrics.iter().enumerate().take(num_groups).skip(root_start) {
            if !cur_root.groups.is_empty() && !cur_root.can_fit(gm, has_skin, ROOT_PAGE_BYTES) {
                page_group_lists.push((true, std::mem::take(&mut cur_root.groups)));
                cur_root = PageBuilderAcc::new();
            }
            cur_root.push(g_idx, gm);
        }
        if !cur_root.groups.is_empty() {
            page_group_lists.push((true, cur_root.groups));
        }

        // 2. Sort all Non-Root Groups `[0..root_start)` strictly coarse-to-fine:
        //    `(lod_level DESC, Morton3D ASC)` -> mathematically guarantees acyclic `parent_page <= child_page`!
        let mut bmin = Vec3::splat(f32::INFINITY);
        let mut bmax = Vec3::splat(f32::NEG_INFINITY);
        for g in &dag.groups[..root_start] {
            let c = Vec3::new(g.bounds_sphere[0], g.bounds_sphere[1], g.bounds_sphere[2]);
            bmin = bmin.min(c);
            bmax = bmax.max(c);
        }
        let inv_ext = Vec3::ONE / (bmax - bmin).max(Vec3::splat(1e-4));

        let mut stream_groups: Vec<(u32, u32, usize)> = (0..root_start)
            .map(|g_idx| {
                let lod = dag.group_lod_levels.get(g_idx).copied().unwrap_or(0);
                let bs = dag.groups[g_idx].bounds_sphere;
                let mc = morton3d(Vec3::new(bs[0], bs[1], bs[2]), bmin, inv_ext);
                (lod, mc, g_idx)
            })
            .collect();
        stream_groups.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let mut cur_stream = PageBuilderAcc::new();
        for (_, _, g_idx) in stream_groups {
            let gm = &metrics[g_idx];
            if !cur_stream.groups.is_empty()
                && !cur_stream.can_fit(gm, has_skin, STREAMING_PAGE_BYTES)
            {
                page_group_lists.push((false, std::mem::take(&mut cur_stream.groups)));
                cur_stream = PageBuilderAcc::new();
            }
            cur_stream.push(g_idx, gm);
        }
        if !cur_stream.groups.is_empty() {
            page_group_lists.push((false, cur_stream.groups));
        }
    }

    let num_pages = page_group_lists.len();
    let num_root_pages = page_group_lists.iter().filter(|(r, _)| *r).count() as u32;
    let num_streaming_pages = (num_pages as u32).saturating_sub(num_root_pages);
    assert!(
        num_pages < CHILD_PAGE_NONE as usize,
        "NDAG v12 asset exceeded 65,534 pages ({num_pages})"
    );

    // Map every group -> `(resource_page_idx, first_local_cluster)`
    let mut group_page = vec![0u32; num_groups];
    let mut group_first_local = vec![0u32; num_groups];
    for (p_idx, (_, glist)) in page_group_lists.iter().enumerate() {
        let mut local_cursor = 0u32;
        for &g_idx in glist {
            group_page[g_idx] = p_idx as u32;
            group_first_local[g_idx] = local_cursor;
            local_cursor += dag.groups[g_idx].cluster_count;
        }
    }

    // Build exact DAG parent-cluster -> child-group inverse mapping for `ParentFixup`!
    let mut group_parents: Vec<Vec<(u32, u32, u32)>> = vec![Vec::new(); num_groups];
    for (orig_cid, &child_g) in dag.cluster_child_group.iter().enumerate() {
        if child_g == u32::MAX || (child_g as usize) >= num_groups {
            continue;
        }
        let parent_g = dag.meshlets[orig_cid].group_idx as usize;
        if parent_g >= num_groups {
            continue;
        }
        let parent_page = group_page[parent_g];
        let local_in_grp = (orig_cid as u32) - dag.groups[parent_g].first_cluster;
        let parent_local = group_first_local[parent_g] + local_in_grp;
        debug_assert!(
            parent_page <= group_page[child_g as usize],
            "DAG page ordering violated: parent page {parent_page} > child page {}",
            group_page[child_g as usize]
        );
        group_parents[child_g as usize].push((parent_g as u32, parent_page, parent_local));
    }

    // Pre-pack mesh vertices once for fast slice copies into pages
    let packed_verts: Vec<GpuVertex> = (0..mesh.positions.len())
        .map(|i| mesh.packed_vertex(i))
        .chain(dag.generated_vertices.iter().copied())
        .collect();
    let packed_skins: Vec<GpuSkinVertex> = if has_skin {
        (0..mesh.positions.len())
            .map(|i| pack_skin_vertex(mesh.joints[i], mesh.weights[i]))
            .chain(dag.generated_skins.iter().copied())
            .collect()
    } else {
        Vec::new()
    };

    // Emit each self-contained GPU page payload + `FixupChunk` + `PageStreamingState`
    let mut pages_out: Vec<(FixupChunk, Vec<u8>)> = Vec::with_capacity(num_pages);
    let mut page_states: Vec<PageStreamingState> = Vec::with_capacity(num_pages);
    let mut page_dependencies: Vec<u32> = Vec::new();

    for (p_idx, (is_root, glist)) in page_group_lists.iter().enumerate() {
        let p_u32 = p_idx as u32;
        let max_bytes = if *is_root {
            ROOT_PAGE_BYTES
        } else {
            STREAMING_PAGE_BYTES
        };

        let mut p_meshlets: Vec<GpuMeshlet> = Vec::new();
        let mut p_verts: Vec<GpuVertex> = Vec::new();
        let mut p_skins: Vec<GpuSkinVertex> = Vec::new();
        let mut p_tris: Vec<u32> = Vec::new();
        let mut p_bricks: Vec<GpuVoxelBrick> = Vec::new();
        let mut p_cells: Vec<GpuVoxelCell> = Vec::new();
        let mut p_bone_infs: Vec<u32> = Vec::new();
        let mut page_has_voxels = false;
        let mut min_lod = u8::MAX;

        let mut fixup = FixupChunk::default();
        let mut page_dep_set: BTreeSet<u32> = BTreeSet::new();

        for &g_idx in glist {
            let g = dag.groups[g_idx];
            let g_lod = dag
                .group_lod_levels
                .get(g_idx)
                .copied()
                .unwrap_or(0)
                .min(255) as u8;
            min_lod = min_lod.min(g_lod);
            let first_local = p_meshlets.len() as u32;

            let s = g.first_cluster as usize;
            let e = (s + g.cluster_count as usize).min(dag.meshlets.len());
            for orig_cid in s..e {
                let src = dag.meshlets[orig_cid];
                let bi_off = p_bone_infs.len() as u32;
                let bi_cnt = src.bone_influence_count;
                if bi_cnt > 0 {
                    let bs = src.bone_influence_offset as usize;
                    let be = (bs + bi_cnt as usize).min(dag.cluster_bone_influences.len());
                    p_bone_infs.extend_from_slice(&dag.cluster_bone_influences[bs..be]);
                }

                // Determine initial `MESHLET_FLAG_STREAMING_LEAF` + `child_page_idx`!
                let child_g = dag
                    .cluster_child_group
                    .get(orig_cid)
                    .copied()
                    .unwrap_or(u32::MAX);
                let mut base_flags = src.flags & 0xFFFF & !MESHLET_FLAG_STREAMING_LEAF;
                let mut child_page_tag = CHILD_PAGE_NONE;
                if child_g != u32::MAX && (child_g as usize) < num_groups {
                    let cp = group_page[child_g as usize];
                    if cp > p_u32 {
                        // Child lives on a strictly finer page -> starts as streaming leaf until `cp` installs!
                        base_flags |= MESHLET_FLAG_STREAMING_LEAF;
                        child_page_tag = cp;
                    }
                }
                let final_flags = pack_meshlet_flags(base_flags, child_page_tag);

                if (src.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0 {
                    page_has_voxels = true;
                    let dst_brick_off = p_bricks.len() as u32;
                    let dst_cell_base = p_cells.len() as u32;
                    let bs = src.vertex_offset as usize;
                    let be = (bs + src.vertex_count as usize).min(dag.voxel_bricks.len());
                    for mut br in dag.voxel_bricks[bs..be].iter().copied() {
                        let new_cell_off = p_cells.len() as u32;
                        let cs = br.cell_offset as usize;
                        let ce = (cs + br.cell_count as usize).min(dag.voxel_cells.len());
                        p_cells.extend_from_slice(&dag.voxel_cells[cs..ce]);
                        br.cell_offset = new_cell_off;
                        p_bricks.push(br);
                    }
                    let dst_brick_cnt = p_bricks.len() as u32 - dst_brick_off;
                    let dst_cell_cnt = p_cells.len() as u32 - dst_cell_base;
                    p_meshlets.push(GpuMeshlet {
                        vertex_offset: dst_brick_off,
                        vertex_count: dst_brick_cnt,
                        triangle_offset: dst_cell_base,
                        triangle_count: dst_cell_cnt,
                        flags: final_flags,
                        bone_influence_offset: bi_off,
                        bone_influence_count: bi_cnt,
                        ..src
                    });
                } else {
                    let dst_v_off = p_verts.len() as u32;
                    let vs = src.vertex_offset as usize;
                    let ve = (vs + src.vertex_count as usize).min(dag.meshlet_vertices.len());
                    for &gvi in &dag.meshlet_vertices[vs..ve] {
                        let gi = gvi as usize;
                        p_verts.push(packed_verts[gi]);
                        if has_skin {
                            p_skins.push(packed_skins[gi]);
                        }
                    }
                    let dst_t_off = p_tris.len() as u32;
                    let ts = src.triangle_offset as usize;
                    let te = (ts + src.triangle_count as usize).min(dag.meshlet_triangles.len());
                    p_tris.extend_from_slice(&dag.meshlet_triangles[ts..te]);

                    p_meshlets.push(GpuMeshlet {
                        vertex_offset: dst_v_off,
                        vertex_count: p_verts.len() as u32 - dst_v_off,
                        triangle_offset: dst_t_off,
                        triangle_count: p_tris.len() as u32 - dst_t_off,
                        flags: (final_flags & 0xffff0003)
                            | raster::triangle_work(
                                &p_verts[dst_v_off as usize..],
                                &dag.meshlet_triangles[ts..te],
                                src.bounds_sphere[3],
                            ),
                        bone_influence_offset: bi_off,
                        bone_influence_count: bi_cnt,
                        ..src
                    });
                }
            }

            let cluster_cnt = p_meshlets.len() as u32 - first_local;
            let first_part = fixup.part_fixups.len() as u32;
            fixup.part_fixups.push(PartFixup {
                group_idx: g_idx as u32,
                page_idx: p_u32,
                first_local_cluster: first_local,
                cluster_count: cluster_cnt,
            });

            let first_parent = fixup.parent_fixups.len() as u32;
            let mut grp_dep_set: BTreeSet<u32> = BTreeSet::new();
            for &(pg, pp, pl) in &group_parents[g_idx] {
                if pp < p_u32 {
                    grp_dep_set.insert(pp);
                    page_dep_set.insert(pp);
                    fixup.parent_fixups.push(ParentFixup {
                        parent_group_idx: pg,
                        parent_page_idx: pp,
                        parent_local_cluster: pl,
                        child_page_idx: p_u32,
                    });
                }
            }
            let num_parents = fixup.parent_fixups.len() as u32 - first_parent;

            // Group-level dependencies stored inside `page_dependencies`
            let grp_dep_start = page_dependencies.len() as u32;
            let grp_dep_count = grp_dep_set.len() as u32;
            for dp in grp_dep_set {
                page_dependencies.push(dp);
            }
            fixup.group_fixups.push(GroupFixup {
                group_idx: g_idx as u32,
                first_part,
                num_parts: 1,
                first_parent,
                num_parents,
                dep_start: grp_dep_start,
                dep_count: grp_dep_count,
                flags: 0,
            });
        }

        // Assemble 16-byte aligned self-contained GPU page payload
        let mut payload = Vec::with_capacity(max_bytes.min(32768));
        payload.resize(std::mem::size_of::<GpuGeomPageHeader>(), 0);

        let mut append_aligned = |slice: &[u8]| -> u32 {
            if slice.is_empty() {
                return 0;
            }
            let off = align_up_usize(payload.len(), 16);
            payload.resize(off, 0);
            payload.extend_from_slice(slice);
            off as u32
        };

        let meshlets_off = append_aligned(bytemuck::cast_slice(&p_meshlets));
        let vertices_off = append_aligned(bytemuck::cast_slice(&p_verts));
        let skin_verts_off = if has_skin && !p_skins.is_empty() {
            append_aligned(bytemuck::cast_slice(&p_skins))
        } else {
            0
        };
        let triangles_off = append_aligned(bytemuck::cast_slice(&p_tris));
        let bricks_off = append_aligned(bytemuck::cast_slice(&p_bricks));
        let cells_off = append_aligned(bytemuck::cast_slice(&p_cells));
        let bone_inf_off = append_aligned(bytemuck::cast_slice(&p_bone_infs));
        let final_len = align_up_usize(payload.len(), 16);
        payload.resize(final_len, 0);

        debug_assert!(
            payload.len() <= max_bytes,
            "NDAG v12 page {} exceeded budget: {} > {}",
            p_idx,
            payload.len(),
            max_bytes
        );

        let mut pflags = 0u32;
        if skin_verts_off != 0 {
            pflags |= PAGE_FLAG_HAS_SKIN;
        }
        if page_has_voxels {
            pflags |= PAGE_FLAG_HAS_VOXELS;
        }
        if *is_root {
            pflags |= PAGE_FLAG_IS_ROOT;
        }
        let page_hdr = GpuGeomPageHeader {
            cluster_count: p_meshlets.len() as u32,
            meshlets_off,
            vertices_off,
            skin_verts_off,
            triangles_off,
            bricks_off,
            cells_off,
            bone_inf_off,
            payload_bytes: payload.len() as u32,
            page_flags: pflags,
            runtime_asset_id: 0,
            resource_page_idx: p_u32,
            _pad: [0; 4],
        };
        payload[..std::mem::size_of::<GpuGeomPageHeader>()]
            .copy_from_slice(bytemuck::bytes_of(&page_hdr));

        // Page-level deduplicated parent dependency slice
        let deps_start = page_dependencies.len() as u32;
        let deps_count = page_dep_set.len() as u16;
        for dp in page_dep_set {
            page_dependencies.push(dp);
        }

        let fixup_bytes = fixup.to_bytes();
        let mut digest = crc32fast::Hasher::new();
        digest.update(&fixup_bytes);
        digest.update(&payload);

        page_states.push(PageStreamingState {
            bulk_offset: 0, // populated during serialization
            bulk_size: (fixup_bytes.len() + payload.len()) as u32,
            fixup_size: fixup_bytes.len() as u32,
            page_size: payload.len() as u32,
            deps_start,
            deps_count,
            lod_level: if min_lod == u8::MAX { 0 } else { min_lod },
            flags: if *is_root { 1 } else { 0 },
            page_crc32: digest.finalize(),
            cluster_count: p_meshlets.len() as u32,
            _pad0: 0,
        });
        pages_out.push((fixup, payload));
    }

    // Build initial `GpuPagedClusterGroup[]` (all start `PHYS_PAGE_INVALID` until `FixupChunk` installs them!)
    let paged_groups: Vec<GpuPagedClusterGroup> = dag
        .groups
        .iter()
        .enumerate()
        .map(|(gi, g)| GpuPagedClusterGroup {
            bounds_sphere: g.bounds_sphere,
            geometric_error: g.geometric_error,
            parent_error: g.parent_error,
            resident_page_cluster: PHYS_PAGE_INVALID,
            count_and_page: pack_group_count_and_page(g.cluster_count, group_page[gi]),
        })
        .collect();

    PagedClusterDag {
        bvh_nodes: dag.bvh_nodes.clone(),
        bvh_depth: dag.bvh_depth,
        groups: paged_groups,
        page_states,
        page_dependencies,
        pages: pages_out,
        num_root_pages,
        num_streaming_pages,
        lod_level_count: dag.lod_level_count,
        root_group_start: dag.root_group_start,
        root_group_count: dag.root_group_count,
        root_max_error: dag.root_max_error,
        voxel_cluster_count: dag.voxel_cluster_count,
        total_meshlets: dag.meshlets.len() as u32,
        has_voxel_bricks: dag.has_voxel_bricks,
        cuts: dag.cuts,
        has_skin_stream: has_skin,
    }
}

/// Deterministic 64-bit FNV-1a fingerprint for `.ndag` v12 (includes normals + flags + skinning + voxel mode).
pub fn compute_paged_dag_hash(mesh: &MeshAsset, allow_voxels: bool) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&DAG_BINARY_MAGIC);
    mix(&NDAG_VERSION.to_le_bytes());
    mix(&(super::MAX_MESHLET_VERTS as u32).to_le_bytes());
    mix(&(super::MAX_MESHLET_TRIS as u32).to_le_bytes());
    mix(b"sah-frontier-v2");
    mix(b"triangle-work-v1");
    mix(&crate::dag_bvh::SIMPLIFICATION_REVISION.to_le_bytes());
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

/// Content-addressed `.ndag` v12 filename (`dag_<hash16>.ndag`).
pub fn paged_dag_cache_filename(hash: u64) -> String {
    format!("dag_{hash:016x}.ndag")
}

impl PagedClusterDag {
    /// Serialize into canonical split `.ndag` v12 bytes:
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

    /// Atomically persist `.ndag` v12 to `path` via temp file + rename.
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
    /// Open `.ndag` v12 on disk and read **ONLY** `NdagHeader` + BVH + Groups + PageStates +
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
        fn read_vec<T: Pod>(buf: &[u8], cur: &mut usize, count: u32) -> Option<Vec<T>> {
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

        let total_pages = hdr.num_root_pages.checked_add(hdr.num_streaming_pages)?;
        let bvh_nodes = read_vec::<GpuBvhNode>(&meta_buf, &mut cur, hdr.bvh_nodes_len)?;
        let groups = read_vec::<GpuPagedClusterGroup>(&meta_buf, &mut cur, hdr.groups_len)?;
        let page_states = read_vec::<PageStreamingState>(&meta_buf, &mut cur, total_pages)?;
        let page_dependencies = read_vec::<u32>(&meta_buf, &mut cur, hdr.dependencies_len)?;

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

/// Canonical runtime loader: reads ONLY metadata + pinned Root Pages from `.ndag` v12 on disk
/// (zero multi-MiB streaming page read!), or bakes & writes `.ndag` v12 on cache miss.
/// Returns `(PagedDagMetadata, cache_hit)`.
pub fn load_or_bake_paged_dag_metadata(
    mesh: &MeshAsset,
    allow_voxels: bool,
    cache_dir: Option<&Path>,
) -> Option<(PagedDagMetadata, bool)> {
    let hash = compute_paged_dag_hash(mesh, allow_voxels);
    if let Some(dir) = cache_dir {
        let path = dir.join(paged_dag_cache_filename(hash));
        if let Some(meta) = PagedDagMetadata::load_from_file(&path) {
            return Some((meta, true));
        }
        let dag = bake_mesh_dag_bvh(mesh, allow_voxels)?;
        let paged = pack_dag_into_pages(mesh, &dag);
        if paged.write_to_file(&path).is_ok()
            && let Some(meta) = PagedDagMetadata::load_from_file(&path)
        {
            return Some((meta, false));
        }
        return Some((paged.into_in_memory_metadata(), false));
    }
    let dag = bake_mesh_dag_bvh(mesh, allow_voxels)?;
    let paged = pack_dag_into_pages(mesh, &dag);
    Some((paged.into_in_memory_metadata(), false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;
    use std::io::Seek;

    #[test]
    fn generated_vertices_keep_their_skin_and_attributes_in_every_page() {
        let mut mesh = primitives::uv_sphere(40, 32);
        let n = mesh.positions.len();
        mesh.joints = vec![[5, 2, 7, 0]; n];
        mesh.weights = vec![[0.5, 0.3, 0.2, 0.]; n];
        let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
        assert!(!dag.generated_vertices.is_empty());
        assert_eq!(dag.generated_vertices.len(), dag.generated_skins.len());
        assert_eq!(mesh.positions.len(), n);

        fn item<T: Pod>(bytes: &[u8], offset: u32, index: usize) -> &T {
            let stride = std::mem::size_of::<T>();
            let start = offset as usize + stride * index;
            bytemuck::from_bytes(&bytes[start..start + stride])
        }

        let paged = pack_dag_into_pages(&mesh, &dag);
        assert!(paged.has_skin_stream);
        let mut generated = 0;
        for (fixup, bytes) in &paged.pages {
            let h = item::<GpuGeomPageHeader>(bytes, 0, 0);
            for part in &fixup.part_fixups {
                let group = dag.groups[part.group_idx as usize];
                for i in 0..part.cluster_count {
                    let source = dag.meshlets[(group.first_cluster + i) as usize];
                    let local = item::<GpuMeshlet>(
                        bytes,
                        h.meshlets_off,
                        (part.first_local_cluster + i) as usize,
                    );
                    assert_eq!(source.vertex_count, local.vertex_count);
                    for j in 0..source.vertex_count {
                        let gi = dag.meshlet_vertices[(source.vertex_offset + j) as usize] as usize;
                        let dst = (local.vertex_offset + j) as usize;
                        let vertex = item::<GpuVertex>(bytes, h.vertices_off, dst);
                        let skin = item::<GpuSkinVertex>(bytes, h.skin_verts_off, dst);
                        let expected = if gi < n {
                            mesh.packed_vertex(gi)
                        } else {
                            generated += 1;
                            dag.generated_vertices[gi - n]
                        };
                        assert_eq!(bytemuck::bytes_of(vertex), bytemuck::bytes_of(&expected));
                        let expected_skin = pack_skin_vertex(mesh.joints[0], mesh.weights[0]);
                        assert_eq!(bytemuck::bytes_of(skin), bytemuck::bytes_of(&expected_skin));
                    }
                }
            }
        }
        assert!(generated > 0);
    }

    /// Helper: simulate CPU `FFixupChunk` install/uninstall and formally verify that EVERY single
    /// DAG path from root cut -> LOD 0 leaves hits EXACTLY ONE active leaf cluster (100% watertight!).
    #[test]
    fn paged_ndag_v12_fixup_chunk_and_watertight_residency_invariants() {
        // High-density skinned voxel-fallback sphere guaranteed to span multiple 128 KiB streaming pages
        let mut sphere = primitives::uv_sphere(64, 48);
        sphere.flags |=
            crate::types::MeshFlags::DAG_ELIGIBLE | crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK;
        crate::foliage::skin_foliage_mesh(&mut sphere);

        let dag = bake_mesh_dag_bvh(&sphere, true).expect("bake DAG");
        let paged = pack_dag_into_pages(&sphere, &dag);

        assert!(paged.num_root_pages >= 1);
        assert!(
            paged.num_streaming_pages >= 2,
            "expected multi-page streaming DAG, got {} root + {} streaming",
            paged.num_root_pages,
            paged.num_streaming_pages
        );

        let total_pages = (paged.num_root_pages + paged.num_streaming_pages) as usize;
        assert_eq!(paged.pages.len(), total_pages);
        assert_eq!(paged.page_states.len(), total_pages);

        // 1. Verify strict size bounds & acyclic topological page dependencies (`dep < p`)
        for (p_idx, (st, (_, payload))) in
            paged.page_states.iter().zip(paged.pages.iter()).enumerate()
        {
            let limit = if st.is_root() {
                ROOT_PAGE_BYTES
            } else {
                STREAMING_PAGE_BYTES
            };
            assert!(
                payload.len() <= limit,
                "page {p_idx} exceeded limit {} > {limit}",
                payload.len()
            );
            assert!(st.cluster_count <= MAX_CLUSTERS_PER_PAGE);
            let deps = &paged.page_dependencies
                [st.deps_start as usize..(st.deps_start as usize + st.deps_count as usize)];
            for &dep in deps {
                assert!(
                    (dep as usize) < p_idx,
                    "cyclic or non-topological page dependency: page {p_idx} depends on {dep}"
                );
            }
        }

        // 2. Write `.ndag` v12 to disk and verify metadata-only open + targeted seek read.
        let tmp_path = std::env::temp_dir().join("new_rust_engine_ndag_v12_test.ndag");
        let _ = std::fs::remove_file(&tmp_path);
        let file_bytes = paged.write_to_file(&tmp_path).expect("write NDAG v12");
        assert!(file_bytes > ROOT_PAGE_BYTES);

        let meta = PagedDagMetadata::load_from_file(&tmp_path).expect("load metadata+roots");
        assert!(meta.file_path.is_some());
        assert!(meta.in_memory_streaming_blobs.is_none());
        assert_eq!(meta.num_root_pages, paged.num_root_pages);
        assert_eq!(meta.num_streaming_pages, paged.num_streaming_pages);
        assert_eq!(meta.root_pages.len(), paged.num_root_pages as usize);

        // Read every streaming page independently via byte-range seek
        let mut f = File::open(&tmp_path).unwrap();
        let mut all_pages: Vec<(FixupChunk, Vec<u8>)> = meta.root_pages.clone();
        for p_idx in (meta.num_root_pages as usize)..total_pages {
            let st = meta.page_states[p_idx];
            f.seek(std::io::SeekFrom::Start(st.bulk_offset)).unwrap();
            let mut raw = vec![0u8; st.bulk_size as usize];
            f.read_exact(&mut raw).unwrap();
            assert_eq!(crc32(&raw), st.page_crc32);
            let dec = decode_streaming_page_blob(&raw, st.fixup_size, st.page_size)
                .expect("decode streaming page");
            let hdr: GpuGeomPageHeader =
                *bytemuck::from_bytes(&dec.1[..std::mem::size_of::<GpuGeomPageHeader>()]);
            assert_eq!(hdr.cluster_count, st.cluster_count);
            assert_eq!(hdr.resource_page_idx, p_idx as u32);
            all_pages.push(dec);
        }
        let _ = std::fs::remove_file(&tmp_path);

        assert!(
            meta.page_states
                .iter()
                .any(|s| s.bulk_size < s.fixup_size + s.page_size)
        );
        for ((a, b), (c, d)) in all_pages.iter().zip(&paged.pages) {
            assert_eq!(a.to_bytes(), c.to_bytes());
            assert_eq!(b, d, "disk codec changed resident geometry");
        }
        // 3. Formally simulate FFixupChunk Install (coarse->fine) AND Uninstall (fine->coarse)!
        // At EVERY step, check that the active cut at `cut_thresh = 0.0` (demanding max detail)
        // selects a 100% consistent set of clusters:
        // - Every resident non-streaming-leaf parent has its exact child group RESIDENT!
        // - Every resident streaming-leaf parent has its exact child group UNINSTALLED!
        let mut group_resident = vec![false; meta.groups.len()];
        let mut page_resident = vec![false; total_pages];
        let mut page_cluster_flags: Vec<Vec<u32>> = all_pages
            .iter()
            .map(|(_, payload)| {
                let hdr: GpuGeomPageHeader =
                    *bytemuck::from_bytes(&payload[..std::mem::size_of::<GpuGeomPageHeader>()]);
                let m_off = hdr.meshlets_off as usize;
                let m_sz = std::mem::size_of::<GpuMeshlet>();
                (0..hdr.cluster_count as usize)
                    .map(|c| {
                        let m: GpuMeshlet = *bytemuck::from_bytes(
                            &payload[m_off + c * m_sz..m_off + (c + 1) * m_sz],
                        );
                        m.flags
                    })
                    .collect()
            })
            .collect();

        let assert_watertight_state = |page_res: &[bool],
                                       grp_res: &[bool],
                                       p_flags: &[Vec<u32>]| {
            // Root groups must ALWAYS be resident
            for (g, &resident) in grp_res
                .iter()
                .enumerate()
                .skip(meta.root_group_start as usize)
            {
                assert!(resident, "root group {g} must always be resident");
            }
            // For every installed page `p` and every cluster `c` on `p`,
            // if it has a child page `cp > p`, `STREAMING_LEAF` MUST equal `!page_res[cp]`!
            for p in 0..total_pages {
                if !page_res[p] {
                    continue;
                }
                for (c, &fl) in p_flags[p].iter().enumerate() {
                    let cp = fl >> 16;
                    let is_leaf = (fl & MESHLET_FLAG_STREAMING_LEAF) != 0;
                    if cp != CHILD_PAGE_NONE {
                        assert_eq!(
                            is_leaf, !page_res[cp as usize],
                            "watertightness violated on page {p} cluster {c}: child page {cp} resident={} but STREAMING_LEAF={is_leaf}",
                            page_res[cp as usize]
                        );
                    } else {
                        assert!(
                            !is_leaf,
                            "non-streaming cluster on page {p} cluster {c} unexpectedly marked STREAMING_LEAF"
                        );
                    }
                }
            }
        };

        let apply_page = |p: usize,
                          install: bool,
                          page_res: &mut [bool],
                          grp_res: &mut [bool],
                          p_flags: &mut [Vec<u32>]| {
            page_res[p] = install;
            let fx = &all_pages[p].0;
            for gf in &fx.group_fixups {
                grp_res[gf.group_idx as usize] = install;
                for pf in &fx.parent_fixups
                    [gf.first_parent as usize..(gf.first_parent + gf.num_parents) as usize]
                {
                    assert!(
                        page_res[pf.parent_page_idx as usize],
                        "parent page {} must be resident during fixup of page {p}",
                        pf.parent_page_idx
                    );
                    let f =
                        &mut p_flags[pf.parent_page_idx as usize][pf.parent_local_cluster as usize];
                    if install {
                        *f &= !MESHLET_FLAG_STREAMING_LEAF;
                    } else {
                        *f |= MESHLET_FLAG_STREAMING_LEAF;
                    }
                }
            }
        };

        // Install Root Pages first
        for rp in 0..(meta.num_root_pages as usize) {
            apply_page(
                rp,
                true,
                &mut page_resident,
                &mut group_resident,
                &mut page_cluster_flags,
            );
        }
        assert_watertight_state(&page_resident, &group_resident, &page_cluster_flags);

        // Incrementally install EVERY Streaming Page coarse-to-fine, asserting watertightness at EVERY step!
        for sp in (meta.num_root_pages as usize)..total_pages {
            apply_page(
                sp,
                true,
                &mut page_resident,
                &mut group_resident,
                &mut page_cluster_flags,
            );
            assert_watertight_state(&page_resident, &group_resident, &page_cluster_flags);
        }
        // When all pages are installed, ZERO clusters have STREAMING_LEAF set!
        for flags in &page_cluster_flags {
            for &fl in flags {
                assert_eq!(fl & MESHLET_FLAG_STREAMING_LEAF, 0);
            }
        }

        // Incrementally evict EVERY Streaming Page fine-to-coarse, asserting watertightness at EVERY step!
        for sp in ((meta.num_root_pages as usize)..total_pages).rev() {
            apply_page(
                sp,
                false,
                &mut page_resident,
                &mut group_resident,
                &mut page_cluster_flags,
            );
            assert_watertight_state(&page_resident, &group_resident, &page_cluster_flags);
        }
    }
}
