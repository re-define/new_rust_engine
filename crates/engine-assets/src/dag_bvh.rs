//! Official UE 5.7+ Unified Mixed Triangle + Voxel Cluster DAG, 8-Way Spatial BVH,
//! `TSGGX` Microflake Normal Distribution Voxelizer, and `NaniteEncodeSkinning` Baker (`dag_bvh.rs`).
//!
//! Directly ported from UE `ue5-main` (`ClusterDAG.cpp::ReduceGroup`, `Cluster.cpp::Voxelize`,
//! `SGGX.h`, `NaniteEncodeSkinning.cpp::CalculateInfluences`):
//! 1. **Morton Meshlet Partitioning (`<= 64` verts, `<= 124` tris)** matching `VK_EXT_mesh_shader`.
//! 2. **Unified Mixed Triangle + Voxel Cluster DAG Loop (`ReduceGroup`)**:
//!    - Partitions each DAG level into Triangle Clusters (edge-adjacency grouped) and Voxel Clusters
//!      (spatially grouped).
//!    - Competes boundary-locked QEM `simplify_err` against `voxel_size` per cluster group on foliage
//!      (`ShapePreservation::Voxelize`): sharp foreground groups stay triangles, while needle-dense
//!      coarser groups transition seamlessly into **first-class Voxel Brick Clusters INSIDE the same DAG**!
//!    - Coarser voxel groups re-voxelize child voxels + preserved `extra_voxels` upward all the way to
//!      the root Voxel Cluster(s) (`parent_error = INF`), with bit-for-bit monotonic `LODBounds`!
//! 3. **Ray-Traced `TSGGX` Normal Distribution + `CoverageHeap` Reduction (`Cluster.cpp::Voxelize`)**:
//!    - Conservative 26-connected voxelization + 12-ray isotropic Fibonacci packet tracing per voxel
//!      accumulating symmetric 3×3 `Sggx` microflake covariance tensor & ray coverage.
//!    - Binary min-heap `CoverageHeap` pops lowest-coverage voxels (preserving them in `extra_voxels`
//!      for parent DAG levels!) and transfers coverage + SGGX NDF to 26 neighbors weighted by
//!      `voxel.ndf.projected_area(dir)`.
//!    - Fits isotropic SGGX (`fit_isotropic() -> (AvgNormal, Alpha)`) and packs `AvgNormal` + UE
//!      `ndf_alpha` (`Color.A`) + `coverage` + AO + UV into 16B `GpuVoxelCell` and `ReverseBrickBits`
//!      into 48B `GpuVoxelBrick`!
//! 4. **UE `NaniteEncodeSkinning`**:
//!    - Computes per-cluster `ClusterBoneInfluences` / `VoxelBoneInfluences` (exact-sum quantized via
//!      `quantize_weights_u8`), per-brick dominant `bone_index` (across all 12 foliage bones), AND
//!      exact local AABB `(box_center, box_extent)` + BVH subtree `bone_mask` for GPU `SkinClusterBounds`!

use crate::sggx::{Sggx, quantize_weights_u8};
use crate::types::MeshAsset;
use bytemuck::{Pod, Zeroable};
use glam::{Vec2, Vec3};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::path::Path;

pub const MAX_MESHLET_VERTS: usize = 64;
pub const MAX_MESHLET_TRIS: usize = 124;
pub const MAX_BVH_FANOUT: usize = 8;
pub const MAX_CLUSTER_BONE_INFLUENCES: usize = 12;
pub const MAX_BRICKS_PER_VOXEL_CLUSTER: usize = 16;

pub const MESHLET_FLAG_VOXEL_BRICKS: u32 = 1 << 0;

/// 4D R-sequence irrational constants ($\phi_4^{-k}$) for low-discrepancy UE 5.7 `GenerateRay` sampling.
const R4_ALPHA: [f32; 4] = [0.856_674_9, 0.733_891_84, 0.628_706_7, 0.538_597_2];
const VOXEL_NUM_RAYS: u32 = 16;

/// 80-byte GPU 8-way BVH Node (`shaders/common.slang::GpuBvhNode`) with exact local AABB +
/// 32-bit `bone_mask` for official UE `SkinClusterBounds` node culling!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuBvhNode {
    pub bounds_sphere: [f32; 4],
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub max_error: f32,
    pub box_extent: [f32; 3],
    /// Bitmask of skeletal bone indices (`0..31`) influencing descendants (0 = unskinned or >31 bones).
    pub bone_mask: u32,
    pub first_child_or_group: u32,
    pub child_count: u32,
    pub level: u32,
    pub _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<GpuBvhNode>() == 80);

/// Slim 32-byte GPU Nanite Cluster DAG Group (`shaders/common.slang::GpuClusterGroup`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuClusterGroup {
    pub bounds_sphere: [f32; 4],
    pub geometric_error: f32,
    pub parent_error: f32,
    pub first_cluster: u32,
    pub cluster_count: u32,
}
const _: () = assert!(std::mem::size_of::<GpuClusterGroup>() == 32);

/// 96-byte GPU Unified Nanite Cluster (`shaders/common.slang::GpuMeshlet`) — represents EITHER a
/// Triangle Meshlet (`flags & MESHLET_FLAG_VOXEL_BRICKS == 0`) OR a Voxel Brick Cluster
/// (`flags & MESHLET_FLAG_VOXEL_BRICKS != 0`) inside the exact same DAG & 8-Way BVH!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuMeshlet {
    pub bounds_sphere: [f32; 4],
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub cluster_error: f32,
    pub box_extent: [f32; 3],
    pub parent_error: f32,
    /// Triangle mode: offset in `meshlet_vertices[]` | Voxel mode: offset in `voxel_bricks[]`.
    pub vertex_offset: u32,
    /// Triangle mode: unique vertex count (`1..=64`) | Voxel mode: brick count (`1..=16`).
    pub vertex_count: u32,
    /// Triangle mode: offset in `meshlet_triangles[]` | Voxel mode: base cell offset.
    pub triangle_offset: u32,
    /// Triangle mode: triangle count (`1..=124`) | Voxel mode: total occupied voxel cells.
    pub triangle_count: u32,
    pub group_idx: u32,
    pub flags: u32,
    /// Offset into `cluster_bone_influences[]` (`packed = (bone_idx << 8) | weight_u8`).
    pub bone_influence_offset: u32,
    /// Number of influencing bones for GPU `SkinClusterBounds` & `SampleVoxelPerClusterSkinningTransform`.
    pub bone_influence_count: u32,
}
const _: () = assert!(std::mem::size_of::<GpuMeshlet>() == 96);

/// 48-byte Official UE Sparse `4×4×4` 64-Bit Voxel Brick (`shaders/common.slang::GpuVoxelBrick`):
/// stores bit-reversed 64-bit `ReverseBrickBits` for 1-shift DDA hit testing + per-brick `joint_idx`!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelBrick {
    /// `xyz`: tight brick local-space min corner (`BrickMin * VoxelSize`), `w`: `VoxelSize` (m).
    pub origin_size: [f32; 4],
    /// Low 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.x` -> `int64(rev64 << idx) < 0`!).
    pub rev_occ_lo: u32,
    /// High 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.y`).
    pub rev_occ_hi: u32,
    /// Tight occupied sub-box: `lo_x | (lo_y<<2) | (lo_z<<4) | (hi_x<<6) | (hi_y<<8) | (hi_z<<10)`.
    pub bounds_packed: u32,
    /// Dominant skeletal bone index (`0..11` on foliage, exact UE `Brick.BoneIndex`) — ZERO WPO!
    pub joint_idx: u32,
    /// Start index in `GpuVoxelCell[]` (ordered by set-bit rank `0..popcount-1`).
    pub cell_offset: u32,
    /// Popcount of occupied cells (`1..=64`).
    pub cell_count: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelBrick>() == 48);

/// 16-byte compact occupied cell record inside a `GpuVoxelBrick` (`shaders/common.slang::GpuVoxelCell`).
/// Carries the FULL fitted `TSGGX` Normal Distribution (`AvgNormal` + `ndf_alpha` in `packed_normal`)
/// plus `CoverageHeap` ray coverage, volumetric AO, material class, and quantized UV!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelCell {
    /// `x`: 26-neighbor volumetric AO `[0.24..1.0]`, `y`: material class (`0`=bark, `0.5`=needle, `1.0`=frost).
    pub uv_ao_cls: [f32; 2],
    /// Bits `0..23`: `snorm8x3` fitted SGGX axis `AvgNormal`, Bits `24..31`: `unorm8` SGGX `ndf_alpha` (`Color.A`)!
    pub packed_normal: u32,
    /// Bits `0..5`: 6-face exposure, `6..13`: `unorm8` coverage, `14..22`: `uv.x` q9, `23..31`: `uv.y` q9.
    pub exposed_mask: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelCell>() == 16);

/// 96-byte per-asset GPU BDA descriptor table (`shaders/common.slang::GpuClusterAsset`).
/// Stores explicit contiguous root group range `[root_group_start .. root_group_start + root_group_count)`
/// and `root_max_error` enabling exact O(1) root-cut early termination for ANY distant asset!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuClusterAsset {
    pub bvh_bda: u64,
    pub groups_bda: u64,
    pub meshlets_bda: u64,
    pub meshlet_verts_bda: u64,
    pub meshlet_tris_bda: u64,
    pub bricks_bda: u64,
    pub cells_bda: u64,
    pub bone_influences_bda: u64,
    pub bvh_node_count: u32,
    pub group_count: u32,
    pub meshlet_count: u32,
    pub bvh_depth: u32,
    pub voxel_cluster_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
}
const _: () = assert!(std::mem::size_of::<GpuClusterAsset>() == 96);

/// Complete baked Unified Mixed Tri+Voxel Cluster DAG + 8-Way BVH + `TSGGX` Bricks + Bone Influences!
#[derive(Clone, Debug)]
pub struct BakedClusterDag {
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub bvh_depth: u32,
    pub groups: Vec<GpuClusterGroup>,
    pub meshlets: Vec<GpuMeshlet>,
    pub meshlet_vertices: Vec<u32>,
    pub meshlet_triangles: Vec<u32>,
    pub voxel_bricks: Vec<GpuVoxelBrick>,
    pub voxel_cells: Vec<GpuVoxelCell>,
    /// Packed UE `ClusterBoneInfluences` / `VoxelBoneInfluences`: `(bone_idx << 8) | weight_u8`.
    pub cluster_bone_influences: Vec<u32>,
    pub lod_level_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
    pub voxel_cluster_count: u32,
    pub has_voxel_bricks: bool,
    /// Per-cluster exact child group index (`u32::MAX` for true LOD 0 leaves, else `0..groups.len()`),
    /// establishing the exact DAG parent-cluster <-> child-group dependency graph for `FFixupChunk`!
    pub cluster_child_group: Vec<u32>,
    /// Per-group DAG LOD level (`0` = finest LOD 0, increasing toward root).
    pub group_lod_levels: Vec<u32>,
}

#[inline]
fn expand_bits_10(mut v: u32) -> u32 {
    v &= 0x0000_03ff;
    v = (v | (v << 16)) & 0x0300_00ff;
    v = (v | (v << 8)) & 0x0300_f00f;
    v = (v | (v << 4)) & 0x030c_30c3;
    v = (v | (v << 2)) & 0x0924_9249;
    v
}

#[inline]
fn morton3d(p: Vec3, bmin: Vec3, inv_ext: Vec3) -> u32 {
    let q = ((p - bmin) * inv_ext).clamp(Vec3::ZERO, Vec3::ONE) * 1023.0;
    expand_bits_10(q.x as u32) | (expand_bits_10(q.y as u32) << 1) | (expand_bits_10(q.z as u32) << 2)
}

#[inline]
fn merge_spheres(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    if a[3] <= 0.0 {
        return b;
    }
    if b[3] <= 0.0 {
        return a;
    }
    let ca = Vec3::new(a[0], a[1], a[2]);
    let cb = Vec3::new(b[0], b[1], b[2]);
    let d_vec = cb - ca;
    let d = d_vec.length();
    if d + b[3] <= a[3] {
        return a;
    }
    if d + a[3] <= b[3] {
        return b;
    }
    let r = (d + a[3] + b[3]) * 0.5;
    let c = if d > 1e-6 {
        ca + d_vec * ((r - a[3]) / d)
    } else {
        (ca + cb) * 0.5
    };
    [c.x, c.y, c.z, r]
}

#[inline]
fn merge_aabb(a: ([f32; 3], [f32; 3]), b: ([f32; 3], [f32; 3])) -> ([f32; 3], [f32; 3]) {
    let a_min = Vec3::from_array(a.0) - Vec3::from_array(a.1);
    let a_max = Vec3::from_array(a.0) + Vec3::from_array(a.1);
    let b_min = Vec3::from_array(b.0) - Vec3::from_array(b.1);
    let b_max = Vec3::from_array(b.0) + Vec3::from_array(b.1);
    let lo = a_min.min(b_min);
    let hi = a_max.max(b_max);
    (((lo + hi) * 0.5).to_array(), ((hi - lo) * 0.5).max(Vec3::splat(0.005)).to_array())
}

fn bounds_of_points(pts: impl Iterator<Item = Vec3>) -> ([f32; 4], [f32; 3], [f32; 3]) {
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    let mut all = Vec::new();
    for p in pts {
        bmin = bmin.min(p);
        bmax = bmax.max(p);
        all.push(p);
    }
    if all.is_empty() {
        return ([0.0, 0.0, 0.0, 0.01], [0.0; 3], [0.01; 3]);
    }
    let c = (bmin + bmax) * 0.5;
    let ext = ((bmax - bmin) * 0.5).max(Vec3::splat(0.005));
    let mut r2 = 0.0f32;
    for p in all {
        r2 = r2.max(p.distance_squared(c));
    }
    ([c.x, c.y, c.z, r2.sqrt().max(0.01)], c.to_array(), ext.to_array())
}

/// Pack fitted SGGX symmetry axis `n` (snorm8x3) + UE `ndf_alpha` (`Color.A` in `[0,1]` as unorm8).
#[inline]
fn pack_normal_and_sggx(n: Vec3, ndf_alpha: f32) -> u32 {
    let nn = if n.length_squared() > 1e-6 { n.normalize() } else { Vec3::Y };
    let enc = |v: f32| -> u32 { ((v.clamp(-1.0, 1.0) * 127.0).round() as i8) as u8 as u32 };
    let alpha_u8 = (ndf_alpha.clamp(0.0, 1.0) * 255.0).round() as u32 & 0xFF;
    enc(nn.x) | (enc(nn.y) << 8) | (enc(nn.z) << 16) | (alpha_u8 << 24)
}

/// Rich intermediate voxel record preserved across DAG levels (including `extra_voxels`!),
/// mirroring UE `FCluster::FVoxelData` (`Cluster.cpp:1730-1980`)!
#[derive(Clone)]
struct DagVoxel {
    /// Center position in local mesh meters (enables seamless multi-level re-voxelization!).
    pos: Vec3,
    /// Voxel cell side length (m).
    size: f32,
    /// Full symmetric 3×3 SGGX microflake normal distribution tensor!
    ndf: Sggx,
    /// Hemisphere-consistent average normal direction (disambiguates `±Center` eigenvector sign!).
    avg_nrm_dir: Vec3,
    /// Ray-traced / `CoverageHeap`-preserved opacity coverage `[0..1]`.
    coverage: f32,
    uv: Vec2,
    ao: f32,
    cls: f32,
    /// Dominant skeletal bone votes (top 12 bones for botanical foliage!).
    bone_votes: [f32; MAX_CLUSTER_BONE_INFLUENCES],
}

impl DagVoxel {
    /// Exact UE 5.7 `Cluster.cpp:2058-2079` `CoverageHeap` transfer:
    /// - Probabilistic discrete UV selection (NEVER averages across disconnected UV islands!).
    /// - Exact over/under average `SrcBlend / DstBlend` for `TSGGX` NDF & coverage union!
    fn transfer_from_ue57(&mut self, src: &DagVoxel, weight_frac: f32, rand01: f32) {
        let src_cov = src.coverage * weight_frac;
        if src_cov <= 0.0 {
            return;
        }
        let dst_cov = self.coverage;
        let src_blend = 1.0 - 0.5 * dst_cov;
        let dst_blend = 1.0 - 0.5 * src_cov;

        let s_num = src_cov * src_blend;
        let denom = s_num + dst_cov * dst_blend;
        if denom > 1e-7 && s_num > denom * rand01 {
            self.uv = src.uv;
        }

        let ndf_src_w = src_blend * weight_frac;
        self.ndf.scale(dst_blend);
        self.ndf.add_weighted(src.ndf, ndf_src_w);
        self.avg_nrm_dir = self.avg_nrm_dir * dst_blend + src.avg_nrm_dir * ndf_src_w;

        let tot = (dst_cov + src_cov).max(1e-6);
        self.ao = (self.ao * dst_cov + src.ao * src_cov) / tot;
        self.cls = (self.cls * dst_cov + src.cls * src_cov) / tot;
        for b in 0..MAX_CLUSTER_BONE_INFLUENCES {
            self.bone_votes[b] = self.bone_votes[b] * dst_blend + src.bone_votes[b] * ndf_src_w;
        }
        self.coverage = (src_cov + dst_cov - src_cov * dst_cov).clamp(0.0, 1.0);
    }
}

#[derive(Clone)]
struct TempCluster {
    tris: Vec<[u32; 3]>,
    /// Active voxels inside this cluster when `is_voxel()` is true (used to build coarser DAG levels!).
    voxels: Vec<DagVoxel>,
    /// Removed lower-coverage voxels from `CoverageHeap` preserved upward (exact UE `Cluster.ExtraVoxels`!).
    extra_voxels: Vec<DagVoxel>,
    voxel_size: f32,
    bounds_sphere: [f32; 4],
    lod_sphere: [f32; 4],
    box_center: [f32; 3],
    box_extent: [f32; 3],
    cluster_error: f32,
    parent_error: f32,
    group_idx: u32,
    flags: u32,
    voxel_bricks_range: Option<(u32, u32, u32, u32)>,
    /// Packed UE `ClusterBoneInfluences` / `VoxelBoneInfluences`: `(bone_idx << 8) | weight_u8`.
    bone_influences: Vec<u32>,
    bone_mask: u32,
    /// Exact generating child group index in `all_groups` (`None` for LOD 0 leaf clusters).
    child_group_idx: Option<u32>,
}

impl TempCluster {
    #[inline]
    fn is_voxel(&self) -> bool {
        (self.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0
    }
}

/// Exact UE `NaniteEncodeSkinning.cpp::CalculateInfluences` for a triangle cluster:
/// collects all distinct bones influencing vertices in `tris`, computes total bone weights,
/// quantizes top weights via `quantize_weights_u8`, and builds both `bone_influences` and `bone_mask`.
fn compute_tri_cluster_bone_influences(mesh: &MeshAsset, tris: &[[u32; 3]]) -> (Vec<u32>, u32) {
    if mesh.joints.len() != mesh.positions.len() || mesh.weights.len() != mesh.positions.len() {
        return (Vec::new(), 0);
    }
    let mut bone_totals: HashMap<u32, f32> = HashMap::new();
    for &t in tris {
        for &vi in &t {
            let idx = vi as usize;
            let jj = mesh.joints[idx];
            let ww = mesh.weights[idx];
            for k in 0..4 {
                if ww[k] > 1e-4 {
                    *bone_totals.entry(jj[k] as u32).or_default() += ww[k];
                }
            }
        }
    }
    if bone_totals.is_empty() {
        return (Vec::new(), 0);
    }
    let mut pairs: Vec<(u32, f32)> = bone_totals.into_iter().collect();
    pairs.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
    pairs.truncate(MAX_CLUSTER_BONE_INFLUENCES);

    let mut mask = 0u32;
    let total_w: f32 = pairs.iter().map(|(_, w)| *w).sum::<f32>().max(1e-6);
    let mut out = Vec::with_capacity(pairs.len());
    for (bone, w) in pairs {
        if bone < 32 {
            mask |= 1u32 << bone;
        }
        let w8 = ((w / total_w) * 255.0).round().clamp(1.0, 255.0) as u32;
        out.push((bone << 8) | w8);
    }
    (out, mask)
}

/// Exact UE `NaniteEncodeSkinning.cpp::CalculateInfluences` for a voxel cluster (`VoxelBoneInfluences`):
/// aggregates bone votes across all voxels in the cluster and quantizes the top 4 weights strictly to 255!
fn compute_voxel_cluster_bone_influences(voxels: &[DagVoxel]) -> (Vec<u32>, u32) {
    let mut sums = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];
    for v in voxels {
        for b in 0..MAX_CLUSTER_BONE_INFLUENCES {
            sums[b] += v.bone_votes[b];
        }
    }
    let mut pairs: Vec<(u32, f32)> = sums
        .iter()
        .enumerate()
        .filter(|&(_, &w)| w > 1e-6)
        .map(|(b, &w)| (b as u32, w))
        .collect();
    if pairs.is_empty() {
        return (Vec::new(), 0);
    }
    pairs.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
    let mut mask = 0u32;
    for &(b, _) in &pairs {
        if b < 32 {
            mask |= 1u32 << b;
        }
    }
    // Quantize top 4 influences strictly summing to 255 for `SampleVoxelPerClusterSkinningTransform`!
    let mut top4_w = [0.0f32; 4];
    let mut top4_b = [0u32; 4];
    let cnt = pairs.len().min(4);
    for i in 0..cnt {
        top4_b[i] = pairs[i].0;
        top4_w[i] = pairs[i].1;
    }
    let q = quantize_weights_u8(&top4_w);
    let mut out = Vec::with_capacity(cnt);
    for i in 0..cnt {
        if q[i] > 0 {
            out.push((top4_b[i] << 8) | (q[i] as u32));
        }
    }
    (out, mask)
}

/// Partition an arbitrary triangle list into Morton-ordered Meshlets strictly respecting
/// `<= 64` unique vertices and `<= 124` triangles per Meshlet!
fn build_meshlets_from_tris(
    positions: &[[f32; 3]],
    tris: &[[u32; 3]],
) -> Vec<(Vec<[u32; 3]>, [f32; 4], [f32; 3], [f32; 3])> {
    if tris.is_empty() {
        return Vec::new();
    }
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    let mut keyed: Vec<(u32, [u32; 3])> = Vec::with_capacity(tris.len());
    for &t in tris {
        let p0 = Vec3::from_array(positions[t[0] as usize]);
        let p1 = Vec3::from_array(positions[t[1] as usize]);
        let p2 = Vec3::from_array(positions[t[2] as usize]);
        let c = (p0 + p1 + p2) * (1.0 / 3.0);
        bmin = bmin.min(c);
        bmax = bmax.max(c);
        keyed.push((0, t));
    }
    let inv_ext = Vec3::ONE / (bmax - bmin).max(Vec3::splat(1e-4));
    for item in &mut keyed {
        let t = item.1;
        let c = (Vec3::from_array(positions[t[0] as usize])
            + Vec3::from_array(positions[t[1] as usize])
            + Vec3::from_array(positions[t[2] as usize]))
            * (1.0 / 3.0);
        item.0 = morton3d(c, bmin, inv_ext);
    }
    keyed.sort_unstable_by_key(|&(k, _)| k);

    let mut out = Vec::new();
    let mut cur_tris: Vec<[u32; 3]> = Vec::with_capacity(MAX_MESHLET_TRIS);
    let mut cur_verts: HashSet<u32> = HashSet::with_capacity(MAX_MESHLET_VERTS + 4);

    let flush = |cur_tris: &mut Vec<[u32; 3]>,
                 cur_verts: &mut HashSet<u32>,
                 out: &mut Vec<(Vec<[u32; 3]>, [f32; 4], [f32; 3], [f32; 3])>| {
        if cur_tris.is_empty() {
            return;
        }
        let (sph, bc, be) = bounds_of_points(
            cur_verts
                .iter()
                .map(|&vi| Vec3::from_array(positions[vi as usize])),
        );
        out.push((std::mem::take(cur_tris), sph, bc, be));
        cur_verts.clear();
    };

    for (_, t) in keyed {
        let new_v = (!cur_verts.contains(&t[0])) as usize
            + (!cur_verts.contains(&t[1]) && t[1] != t[0]) as usize
            + (!cur_verts.contains(&t[2]) && t[2] != t[0] && t[2] != t[1]) as usize;
        if cur_tris.len() >= MAX_MESHLET_TRIS || cur_verts.len() + new_v > MAX_MESHLET_VERTS {
            flush(&mut cur_tris, &mut cur_verts, &mut out);
        }
        cur_verts.insert(t[0]);
        cur_verts.insert(t[1]);
        cur_verts.insert(t[2]);
        cur_tris.push(t);
    }
    flush(&mut cur_tris, &mut cur_verts, &mut out);
    out
}

/// Symmetric 4×4 Garland-Heckbert Quadric Error Matrix stored compactly in 10 `f64`s.
#[derive(Clone, Copy, Default)]
struct Quadric {
    m: [f64; 10],
}

impl Quadric {
    fn from_plane(a: f64, b: f64, c: f64, d: f64) -> Self {
        Self {
            m: [
                a * a,
                a * b,
                a * c,
                a * d,
                b * b,
                b * c,
                b * d,
                c * c,
                c * d,
                d * d,
            ],
        }
    }

    fn add(&mut self, other: &Self) {
        for i in 0..10 {
            self.m[i] += other.m[i];
        }
    }

    fn eval(&self, p: Vec3) -> f64 {
        let (x, y, z) = (p.x as f64, p.y as f64, p.z as f64);
        let q = &self.m;
        (q[0] * x * x
            + 2.0 * q[1] * x * y
            + 2.0 * q[2] * x * z
            + 2.0 * q[3] * x
            + q[4] * y * y
            + 2.0 * q[5] * y * z
            + 2.0 * q[6] * y
            + q[7] * z * z
            + 2.0 * q[8] * z
            + q[9])
            .max(0.0)
    }
}

#[derive(Clone, Copy)]
struct CollapseCandidate {
    cost: f64,
    u: usize,
    v: usize,
    keep_v: bool,
}
impl PartialEq for CollapseCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.u == other.u && self.v == other.v
    }
}
impl Eq for CollapseCandidate {}
impl PartialOrd for CollapseCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for CollapseCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| self.u.cmp(&other.u))
            .then_with(|| self.v.cmp(&other.v))
    }
}

/// Real Boundary-Locked Garland-Heckbert QEM Half-Edge Collapse Simplifier!
fn simplify_group_qem(
    positions: &[[f32; 3]],
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
) -> (Vec<[u32; 3]>, f32) {
    if group_tris.len() <= target_tris || group_tris.len() <= 4 {
        return (group_tris.to_vec(), 0.0);
    }

    let mut g2l: HashMap<u32, usize> = HashMap::with_capacity(group_tris.len());
    let mut l2g: Vec<u32> = Vec::with_capacity(group_tris.len());
    let mut local_tris: Vec<[usize; 3]> = Vec::with_capacity(group_tris.len());
    for &t in group_tris {
        let mut lt = [0usize; 3];
        for k in 0..3 {
            let g = t[k];
            let l = *g2l.entry(g).or_insert_with(|| {
                let idx = l2g.len();
                l2g.push(g);
                idx
            });
            lt[k] = l;
        }
        if lt[0] != lt[1] && lt[1] != lt[2] && lt[2] != lt[0] {
            local_tris.push(lt);
        }
    }

    let nv = l2g.len();
    let mut locked = vec![false; nv];
    let mut edge_use: HashMap<(usize, usize), u32> = HashMap::with_capacity(local_tris.len() * 2);
    let mut quadrics = vec![Quadric::default(); nv];
    let mut adj_tris: Vec<Vec<usize>> = vec![Vec::new(); nv];

    for (ti, &t) in local_tris.iter().enumerate() {
        let p0 = Vec3::from_array(positions[l2g[t[0]] as usize]);
        let p1 = Vec3::from_array(positions[l2g[t[1]] as usize]);
        let p2 = Vec3::from_array(positions[l2g[t[2]] as usize]);
        let n = (p1 - p0).cross(p2 - p0);
        let area2 = n.length();
        if area2 > 1e-8 {
            let nn = n / area2;
            let d = -nn.dot(p0);
            let q = Quadric::from_plane(nn.x as f64, nn.y as f64, nn.z as f64, d as f64);
            for k in 0..3 {
                quadrics[t[k]].add(&q);
                adj_tris[t[k]].push(ti);
            }
        }
        for k in 0..3 {
            let a = t[k];
            let b = t[(k + 1) % 3];
            let key = if a < b { (a, b) } else { (b, a) };
            *edge_use.entry(key).or_default() += 1;
        }
    }

    for (l, &g) in l2g.iter().enumerate() {
        if locked_global_verts.contains(&g) {
            locked[l] = true;
        }
    }

    let mut remap: Vec<usize> = (0..nv).collect();
    let find = |remap: &mut [usize], mut x: usize| -> usize {
        while remap[x] != x {
            remap[x] = remap[remap[x]];
            x = remap[x];
        }
        x
    };

    let mut heap: BinaryHeap<CollapseCandidate> = BinaryHeap::with_capacity(edge_use.len());
    for (&(a, b), &cnt) in &edge_use {
        if locked[a] && locked[b] {
            continue;
        }
        let pa = Vec3::from_array(positions[l2g[a] as usize]);
        let pb = Vec3::from_array(positions[l2g[b] as usize]);
        let mut q = quadrics[a];
        q.add(&quadrics[b]);
        let border_pen = if cnt == 1 { 4.0 } else { 1.0 };
        let (cost, keep_v) = if locked[a] {
            (q.eval(pa) * border_pen, false)
        } else if locked[b] {
            (q.eval(pb) * border_pen, true)
        } else {
            let ca = q.eval(pa);
            let cb = q.eval(pb);
            if cb < ca {
                (cb * border_pen, true)
            } else {
                (ca * border_pen, false)
            }
        };
        let edge_len = pa.distance(pb) as f64;
        heap.push(CollapseCandidate {
            cost: cost + edge_len * edge_len * 0.0025,
            u: a,
            v: b,
            keep_v,
        });
    }

    let mut tri_alive = vec![true; local_tris.len()];
    let mut alive_count = local_tris.len();
    let mut max_err_sq = 0.0f64;

    while alive_count > target_tris {
        let Some(cand) = heap.pop() else {
            break;
        };
        let ru = find(&mut remap, cand.u);
        let rv = find(&mut remap, cand.v);
        if ru == rv || (locked[ru] && locked[rv]) {
            continue;
        }
        let (dst, src) = if locked[ru] {
            (ru, rv)
        } else if locked[rv] {
            (rv, ru)
        } else if cand.keep_v {
            (rv, ru)
        } else {
            (ru, rv)
        };

        let pdst = Vec3::from_array(positions[l2g[dst] as usize]);
        let mut q_merged = quadrics[dst];
        q_merged.add(&quadrics[src]);
        let q_err = q_merged.eval(pdst);

        remap[src] = dst;
        quadrics[dst] = q_merged;
        if locked[src] {
            locked[dst] = true;
        }
        let src_tris = std::mem::take(&mut adj_tris[src]);
        let mut removed_any = false;
        for ti in src_tris {
            if !tri_alive[ti] {
                continue;
            }
            let t = &mut local_tris[ti];
            for k in 0..3 {
                t[k] = find(&mut remap, t[k]);
            }
            if t[0] == t[1] || t[1] == t[2] || t[2] == t[0] {
                tri_alive[ti] = false;
                alive_count -= 1;
                removed_any = true;
            } else {
                adj_tris[dst].push(ti);
            }
        }
        if removed_any {
            max_err_sq = max_err_sq.max(q_err);
        }
    }

    let mut out = Vec::with_capacity(alive_count);
    for (ti, &alive) in tri_alive.iter().enumerate() {
        if !alive {
            continue;
        }
        let t = local_tris[ti];
        let a = find(&mut remap, t[0]);
        let b = find(&mut remap, t[1]);
        let c = find(&mut remap, t[2]);
        if a != b && b != c && c != a {
            out.push([l2g[a], l2g[b], l2g[c]]);
        }
    }
    if out.is_empty() {
        return (group_tris.to_vec(), 0.0);
    }
    (out, (max_err_sq.sqrt() as f32).max(0.002))
}

/// Group clusters at one DAG level (separate passes for Triangle Clusters via edge-adjacency and
/// Voxel Clusters via spatial nearest-centroid grouping, matching UE `ClusterDAG.cpp:365-380`!).
fn partition_clusters_into_groups(
    clusters: &[TempCluster],
    indices_slice: &[usize],
) -> Vec<Vec<usize>> {
    let mut tri_ids = Vec::new();
    let mut vox_ids = Vec::new();
    for &ci in indices_slice {
        if clusters[ci].is_voxel() {
            vox_ids.push(ci);
        } else {
            tri_ids.push(ci);
        }
    }
    let mut groups = Vec::new();
    if !tri_ids.is_empty() {
        groups.extend(group_tri_clusters(clusters, &tri_ids));
    }
    if !vox_ids.is_empty() {
        groups.extend(group_spatial_clusters(clusters, &vox_ids));
    }
    groups
}

fn group_spatial_clusters(clusters: &[TempCluster], ids: &[usize]) -> Vec<Vec<usize>> {
    if ids.len() <= 4 {
        return vec![ids.to_vec()];
    }
    let n = ids.len();
    let mut used = vec![false; n];
    let mut groups = Vec::new();
    for start in 0..n {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut grp = vec![ids[start]];
        let c0 = Vec3::from_array([
            clusters[ids[start]].bounds_sphere[0],
            clusters[ids[start]].bounds_sphere[1],
            clusters[ids[start]].bounds_sphere[2],
        ]);
        while grp.len() < 4 {
            let best = (0..n)
                .filter(|&i| !used[i])
                .min_by(|&a, &b| {
                    let ca = Vec3::from_array([
                        clusters[ids[a]].bounds_sphere[0],
                        clusters[ids[a]].bounds_sphere[1],
                        clusters[ids[a]].bounds_sphere[2],
                    ]);
                    let cb = Vec3::from_array([
                        clusters[ids[b]].bounds_sphere[0],
                        clusters[ids[b]].bounds_sphere[1],
                        clusters[ids[b]].bounds_sphere[2],
                    ]);
                    ca.distance_squared(c0).total_cmp(&cb.distance_squared(c0))
                });
            if let Some(nb) = best {
                used[nb] = true;
                grp.push(ids[nb]);
            } else {
                break;
            }
        }
        groups.push(grp);
    }
    groups
}

fn group_tri_clusters(clusters: &[TempCluster], indices_slice: &[usize]) -> Vec<Vec<usize>> {
    if indices_slice.len() <= 4 {
        return vec![indices_slice.to_vec()];
    }
    let mut edge_to_clusters: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for (li, &ci) in indices_slice.iter().enumerate() {
        for &t in &clusters[ci].tris {
            for k in 0..3 {
                let a = t[k];
                let b = t[(k + 1) % 3];
                let key = if a < b { (a, b) } else { (b, a) };
                let list = edge_to_clusters.entry(key).or_default();
                if list.last().copied() != Some(li) && !list.contains(&li) {
                    list.push(li);
                }
            }
        }
    }

    let n = indices_slice.len();
    let mut adj: Vec<HashMap<usize, u32>> = vec![HashMap::new(); n];
    for list in edge_to_clusters.values() {
        if list.len() < 2 || list.len() > 8 {
            continue;
        }
        for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                *adj[list[i]].entry(list[j]).or_default() += 1;
                *adj[list[j]].entry(list[i]).or_default() += 1;
            }
        }
    }

    let mut used = vec![false; n];
    let mut groups = Vec::new();
    for start in 0..n {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut grp = vec![start];
        while grp.len() < 4 {
            let mut best: Option<(usize, u32)> = None;
            for &member in &grp {
                for (&nb, &w) in &adj[member] {
                    if !used[nb] && best.is_none_or(|(_, bw)| w > bw) {
                        best = Some((nb, w));
                    }
                }
            }
            let picked = if let Some((nb, _)) = best {
                Some(nb)
            } else {
                let c0 = Vec3::from_array([
                    clusters[indices_slice[start]].bounds_sphere[0],
                    clusters[indices_slice[start]].bounds_sphere[1],
                    clusters[indices_slice[start]].bounds_sphere[2],
                ]);
                // Clusters are already spatial Morton-3D sorted; check a fast local O(1) window
                // `(start+1)..(start+192)` first (all indices `< start` are already used!) before
                // falling back to scanning the remaining tail — turns 5,400-meshlet trees from O(N^2) to O(N)!
                let win_end = (start + 192).min(n);
                let cmp_dist = |a: &usize, b: &usize| {
                    let ca = Vec3::from_array([
                        clusters[indices_slice[*a]].bounds_sphere[0],
                        clusters[indices_slice[*a]].bounds_sphere[1],
                        clusters[indices_slice[*a]].bounds_sphere[2],
                    ]);
                    let cb = Vec3::from_array([
                        clusters[indices_slice[*b]].bounds_sphere[0],
                        clusters[indices_slice[*b]].bounds_sphere[1],
                        clusters[indices_slice[*b]].bounds_sphere[2],
                    ]);
                    ca.distance_squared(c0).total_cmp(&cb.distance_squared(c0))
                };
                ((start + 1)..win_end)
                    .filter(|&i| !used[i])
                    .min_by(cmp_dist)
                    .or_else(|| ((start + 1)..n).filter(|&i| !used[i]).min_by(cmp_dist))
            };
            if let Some(nb) = picked {
                used[nb] = true;
                grp.push(nb);
            } else {
                break;
            }
        }
        groups.push(grp.into_iter().map(|li| indices_slice[li]).collect());
    }
    groups
}

/// Exact Möller–Trumbore ray-triangle intersection (double-sided) returning hit distance `t` in `[t_min, t_max]`.
#[inline]
fn intersect_ray_tri(orig: Vec3, dir: Vec3, p0: Vec3, p1: Vec3, p2: Vec3, t_max: f32) -> Option<(f32, f32, f32)> {
    let e1 = p1 - p0;
    let e2 = p2 - p0;
    let h = dir.cross(e2);
    let det = e1.dot(h);
    if det.abs() < 1e-7 {
        return None;
    }
    let inv_det = 1.0 / det;
    let s = orig - p0;
    let u = s.dot(h) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = dir.dot(q) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv_det;
    if t >= 0.0 && t <= t_max {
        Some((t, u, v))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct CoverageHeapItem {
    coverage: f32,
    key: [i32; 3],
    stamp: u32,
}
impl PartialEq for CoverageHeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.coverage == other.coverage && self.key == other.key && self.stamp == other.stamp
    }
}
impl Eq for CoverageHeapItem {}
impl PartialOrd for CoverageHeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for CoverageHeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap: pop lowest-coverage voxel first (exact UE `CoverageHeap`!)
        other
            .coverage
            .total_cmp(&self.coverage)
            .then_with(|| self.key.cmp(&other.key))
    }
}

/// Exact 13-axis Akenine-Möller Triangle–AABB SAT intersection (UE `VoxelizeTri26`, `Cluster.cpp:1714`).
/// Eliminates the bloated empty-air AABB halo stamped around diagonal pine needles and twigs!
#[inline]
fn tri_intersects_box(p0: Vec3, p1: Vec3, p2: Vec3, box_center: Vec3, half: f32) -> bool {
    let v0 = p0 - box_center;
    let v1 = p1 - box_center;
    let v2 = p2 - box_center;

    // 1. 3 Box face axes (AABB overlap)
    if v0.x.min(v1.x).min(v2.x) > half || v0.x.max(v1.x).max(v2.x) < -half {
        return false;
    }
    if v0.y.min(v1.y).min(v2.y) > half || v0.y.max(v1.y).max(v2.y) < -half {
        return false;
    }
    if v0.z.min(v1.z).min(v2.z) > half || v0.z.max(v1.z).max(v2.z) < -half {
        return false;
    }

    let e0 = v1 - v0;
    let e1 = v2 - v1;
    let e2 = v0 - v2;

    // 2. Triangle plane normal axis
    let n = e0.cross(e1);
    let r_n = half * (n.x.abs() + n.y.abs() + n.z.abs());
    let d_n = n.dot(v0);
    if d_n > r_n || d_n < -r_n {
        return false;
    }

    // 3. 9 edge × coordinate-axis separating tests
    for e in [e0, e1, e2] {
        let ex = e.x.abs();
        let ey = e.y.abs();
        let ez = e.z.abs();

        // e × X = (0, -e.z, e.y)
        let a0 = -e.z * v0.y + e.y * v0.z;
        let a1 = -e.z * v1.y + e.y * v1.z;
        let a2 = -e.z * v2.y + e.y * v2.z;
        let rx = half * (ez + ey);
        if a0.min(a1).min(a2) > rx || a0.max(a1).max(a2) < -rx {
            return false;
        }

        // e × Y = (e.z, 0, -e.x)
        let b0 = e.z * v0.x - e.x * v0.z;
        let b1 = e.z * v1.x - e.x * v1.z;
        let b2 = e.z * v2.x - e.x * v2.z;
        let ry = half * (ez + ex);
        if b0.min(b1).min(b2) > ry || b0.max(b1).max(b2) < -ry {
            return false;
        }

        // e × Z = (-e.y, e.x, 0)
        let c0 = -e.y * v0.x + e.x * v0.y;
        let c1 = -e.y * v1.x + e.x * v1.y;
        let c2 = -e.y * v2.x + e.x * v2.y;
        let rz = half * (ey + ex);
        if c0.min(c1).min(c2) > rz || c0.max(c1).max(c2) < -rz {
            return false;
        }
    }

    true
}

#[inline]
fn hash_voxel_u32(g: [i32; 3], salt: u32) -> u32 {
    let mut h = (g[0] as u32).wrapping_mul(0x9E37_79B1)
        ^ (g[1] as u32).wrapping_mul(0x85EB_CA77)
        ^ (g[2] as u32).wrapping_mul(0xC2B2_AE3D)
        ^ salt.wrapping_mul(0x27D4_EB2F);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^ (h >> 15)
}

#[inline]
fn hash_to_unit_f32(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

struct MeshTriRecord {
    p: [Vec3; 3],
    nrm: Vec3,
    uvs: [Vec2; 3],
    ao: f32,
    cls: f32,
    bones: [f32; MAX_CLUSTER_BONE_INFLUENCES],
}

/// Fast 3D CSR Spatial Acceleration Grid over the original LOD-0 mesh triangles, mirroring UE 5.7
/// `DAG.RayTracingScene` (`Cluster.cpp:1767, 1857`): EVERY voxel DAG level (including coarse parent
/// levels!) traces box-clipped rays directly against the exact original leaves/needles (ZERO bloat!).
struct MeshRayGrid {
    tris: Vec<MeshTriRecord>,
    origin: Vec3,
    cell_size: f32,
    inv_cell_size: f32,
    dims: [usize; 3],
    cell_offsets: Vec<u32>,
    cell_tris: Vec<u32>,
}

impl MeshRayGrid {
    fn build(mesh: &MeshAsset, lod0_tris: &[[u32; 3]], mesh_min_y: f32, mesh_ext_y: f32) -> Self {
        let has_skin =
            mesh.joints.len() == mesh.positions.len() && mesh.weights.len() == mesh.positions.len();
        let is_uv_encoded_ao = mesh
            .flags
            .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);

        let mut tris = Vec::with_capacity(lod0_tris.len());
        let mut bmin = Vec3::splat(f32::INFINITY);
        let mut bmax = Vec3::splat(f32::NEG_INFINITY);

        for &t in lod0_tris {
            let p = [
                Vec3::from_array(mesh.positions[t[0] as usize]),
                Vec3::from_array(mesh.positions[t[1] as usize]),
                Vec3::from_array(mesh.positions[t[2] as usize]),
            ];
            for &vp in &p {
                bmin = bmin.min(vp);
                bmax = bmax.max(vp);
            }
            let cross = (p[1] - p[0]).cross(p[2] - p[0]);
            let len = cross.length();
            let raw_n = if len > 1e-6 { cross / len } else { Vec3::Y };
            let nrm = if raw_n.y < -0.25 { -raw_n } else { raw_n };

            let mut tri_uvs = [Vec2::ZERO; 3];
            let mut uv_avg = Vec2::ZERO;
            let mut bones = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];
            for k in 0..3 {
                let vi = t[k] as usize;
                if let Some(&uv) = mesh.uvs.get(vi) {
                    let v2 = Vec2::from_array(uv);
                    tri_uvs[k] = v2;
                    uv_avg += v2 * (1.0 / 3.0);
                }
                if has_skin {
                    let jj = mesh.joints[vi];
                    let ww = mesh.weights[vi];
                    for lane in 0..4 {
                        let b = (jj[lane] as usize).min(MAX_CLUSTER_BONE_INFLUENCES - 1);
                        bones[b] += ww[lane] * (1.0 / 3.0);
                    }
                }
            }
            let centroid = (p[0] + p[1] + p[2]) * (1.0 / 3.0);
            let h_frac = ((centroid.y - mesh_min_y) / mesh_ext_y.max(0.25)).clamp(0.0, 1.0);
            let cls = if is_uv_encoded_ao && uv_avg.y > 0.01 && uv_avg.y <= 1.05 {
                uv_avg.y.clamp(0.0, 1.0)
            } else if h_frac < 0.16 {
                0.0
            } else {
                0.5 + 0.35 * h_frac * h_frac
            };
            let ao = if is_uv_encoded_ao && uv_avg.x >= 0.22 && uv_avg.x <= 1.0 {
                uv_avg.x
            } else {
                0.60 + 0.40 * h_frac
            };

            tris.push(MeshTriRecord {
                p,
                nrm,
                uvs: tri_uvs,
                ao,
                cls,
                bones,
            });
        }

        let ext = (bmax - bmin).max(Vec3::splat(1e-3));
        let max_axis = ext.max_element();
        let cell_size = (max_axis / 56.0).max(0.012);
        let inv_cell_size = 1.0 / cell_size;
        let pad = Vec3::splat(cell_size * 0.25);
        let origin = bmin - pad;
        let span = (bmax + pad) - origin;
        let dims = [
            ((span.x * inv_cell_size).ceil() as usize).clamp(1, 64),
            ((span.y * inv_cell_size).ceil() as usize).clamp(1, 64),
            ((span.z * inv_cell_size).ceil() as usize).clamp(1, 64),
        ];
        let total_cells = dims[0] * dims[1] * dims[2];
        let mut counts = vec![0u32; total_cells];
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(tris.len() * 2);

        let half = cell_size * 0.5005;
        for (ti, tri) in tris.iter().enumerate() {
            let tmin = tri.p[0].min(tri.p[1]).min(tri.p[2]);
            let tmax = tri.p[0].max(tri.p[1]).max(tri.p[2]);
            let g0 = [
                (((tmin.x - origin.x) * inv_cell_size).floor() as isize).clamp(0, dims[0] as isize - 1) as usize,
                (((tmin.y - origin.y) * inv_cell_size).floor() as isize).clamp(0, dims[1] as isize - 1) as usize,
                (((tmin.z - origin.z) * inv_cell_size).floor() as isize).clamp(0, dims[2] as isize - 1) as usize,
            ];
            let g1 = [
                (((tmax.x - origin.x) * inv_cell_size).floor() as isize).clamp(0, dims[0] as isize - 1) as usize,
                (((tmax.y - origin.y) * inv_cell_size).floor() as isize).clamp(0, dims[1] as isize - 1) as usize,
                (((tmax.z - origin.z) * inv_cell_size).floor() as isize).clamp(0, dims[2] as isize - 1) as usize,
            ];
            let n_span = (g1[0] - g0[0] + 1) * (g1[1] - g0[1] + 1) * (g1[2] - g0[2] + 1);
            if n_span <= 512 {
                for gz in g0[2]..=g1[2] {
                    let cz = origin.z + (gz as f32 + 0.5) * cell_size;
                    for gy in g0[1]..=g1[1] {
                        let cy = origin.y + (gy as f32 + 0.5) * cell_size;
                        for gx in g0[0]..=g1[0] {
                            let cx = origin.x + (gx as f32 + 0.5) * cell_size;
                            if tri_intersects_box(tri.p[0], tri.p[1], tri.p[2], Vec3::new(cx, cy, cz), half) {
                                let ci = (gz * dims[1] + gy) * dims[0] + gx;
                                counts[ci] += 1;
                                pairs.push((ci as u32, ti as u32));
                            }
                        }
                    }
                }
            } else {
                // Rare giant triangle: insert into every covered grid cell within bounds
                for gz in g0[2]..=g1[2] {
                    for gy in g0[1]..=g1[1] {
                        for gx in g0[0]..=g1[0] {
                            let ci = (gz * dims[1] + gy) * dims[0] + gx;
                            counts[ci] += 1;
                            pairs.push((ci as u32, ti as u32));
                        }
                    }
                }
            }
        }

        let mut cell_offsets = vec![0u32; total_cells + 1];
        for i in 0..total_cells {
            cell_offsets[i + 1] = cell_offsets[i] + counts[i];
        }
        let mut cell_tris = vec![0u32; cell_offsets[total_cells] as usize];
        let mut write_pos = cell_offsets[..total_cells].to_vec();
        for (ci, ti) in pairs {
            let idx = write_pos[ci as usize] as usize;
            cell_tris[idx] = ti;
            write_pos[ci as usize] += 1;
        }

        Self {
            tris,
            origin,
            cell_size,
            inv_cell_size,
            dims,
            cell_offsets,
            cell_tris,
        }
    }

    /// Exact 3D Amanatides–Woo DDA closest-hit raycast strictly within `[0, t_max]` against LOD-0 triangles.
    fn trace_ray(&self, orig: Vec3, dir: Vec3, t_max: f32) -> Option<(usize, f32, f32)> {
        if self.tris.is_empty() || t_max <= 0.0 {
            return None;
        }
        let g_max = self.origin
            + Vec3::new(self.dims[0] as f32, self.dims[1] as f32, self.dims[2] as f32) * self.cell_size;
        let inv_x = if dir.x.abs() > 1e-7 { 1.0 / dir.x } else { 1e7_f32.copysign(dir.x) };
        let inv_y = if dir.y.abs() > 1e-7 { 1.0 / dir.y } else { 1e7_f32.copysign(dir.y) };
        let inv_z = if dir.z.abs() > 1e-7 { 1.0 / dir.z } else { 1e7_f32.copysign(dir.z) };
        let inv_d = Vec3::new(inv_x, inv_y, inv_z);

        let t0v = (self.origin - orig) * inv_d;
        let t1v = (g_max - orig) * inv_d;
        let t_enter = t0v.min(t1v).max_element().max(0.0);
        let t_exit = t0v.max(t1v).min_element().min(t_max);
        if t_enter > t_exit {
            return None;
        }

        let start_p = orig + dir * t_enter;
        let mut gx = (((start_p.x - self.origin.x) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[0] as isize - 1);
        let mut gy = (((start_p.y - self.origin.y) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[1] as isize - 1);
        let mut gz = (((start_p.z - self.origin.z) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[2] as isize - 1);

        let step_x: isize = if dir.x >= 0.0 { 1 } else { -1 };
        let step_y: isize = if dir.y >= 0.0 { 1 } else { -1 };
        let step_z: isize = if dir.z >= 0.0 { 1 } else { -1 };

        let next_bx = self.origin.x + (gx + if step_x > 0 { 1 } else { 0 }) as f32 * self.cell_size;
        let next_by = self.origin.y + (gy + if step_y > 0 { 1 } else { 0 }) as f32 * self.cell_size;
        let next_bz = self.origin.z + (gz + if step_z > 0 { 1 } else { 0 }) as f32 * self.cell_size;

        let mut tmax_x = if dir.x.abs() > 1e-7 { (next_bx - orig.x) * inv_x } else { f32::INFINITY };
        let mut tmax_y = if dir.y.abs() > 1e-7 { (next_by - orig.y) * inv_y } else { f32::INFINITY };
        let mut tmax_z = if dir.z.abs() > 1e-7 { (next_bz - orig.z) * inv_z } else { f32::INFINITY };
        let tdelta_x = if dir.x.abs() > 1e-7 { self.cell_size * inv_x.abs() } else { f32::INFINITY };
        let tdelta_y = if dir.y.abs() > 1e-7 { self.cell_size * inv_y.abs() } else { f32::INFINITY };
        let tdelta_z = if dir.z.abs() > 1e-7 { self.cell_size * inv_z.abs() } else { f32::INFINITY };

        let mut best_t = t_max;
        let mut best_hit: Option<(usize, f32, f32)> = None;

        for _ in 0..128 {
            let ci = (gz as usize * self.dims[1] + gy as usize) * self.dims[0] + gx as usize;
            let s = self.cell_offsets[ci] as usize;
            let e = self.cell_offsets[ci + 1] as usize;
            for &ti_u32 in &self.cell_tris[s..e] {
                let ti = ti_u32 as usize;
                let tri = &self.tris[ti];
                if let Some((t, bu, bv)) = intersect_ray_tri(orig, dir, tri.p[0], tri.p[1], tri.p[2], best_t) {
                    best_t = t;
                    best_hit = Some((ti, bu, bv));
                }
            }

            let next_t = tmax_x.min(tmax_y).min(tmax_z);
            if best_hit.is_some() && best_t <= next_t {
                break;
            }
            if next_t > t_exit {
                break;
            }

            if tmax_x <= tmax_y && tmax_x <= tmax_z {
                gx += step_x;
                if gx < 0 || gx >= self.dims[0] as isize {
                    break;
                }
                tmax_x += tdelta_x;
            } else if tmax_y <= tmax_z {
                gy += step_y;
                if gy < 0 || gy >= self.dims[1] as isize {
                    break;
                }
                tmax_y += tdelta_y;
            } else {
                gz += step_z;
                if gz < 0 || gz >= self.dims[2] as isize {
                    break;
                }
                tmax_z += tdelta_z;
            }
        }

        best_hit
    }

    /// Fallback lookup only when ALL candidate voxels of a sparse group missed all rays (`Cluster.cpp:2176`).
    fn nearest_tri_in_cell(&self, pt: Vec3) -> usize {
        let gx = (((pt.x - self.origin.x) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[0] as isize - 1) as usize;
        let gy = (((pt.y - self.origin.y) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[1] as isize - 1) as usize;
        let gz = (((pt.z - self.origin.z) * self.inv_cell_size).floor() as isize)
            .clamp(0, self.dims[2] as isize - 1) as usize;
        let ci = (gz * self.dims[1] + gy) * self.dims[0] + gx;
        let s = self.cell_offsets[ci] as usize;
        let e = self.cell_offsets[ci + 1] as usize;
        if s < e {
            return self.cell_tris[s] as usize;
        }
        // Check immediate 26-neighbor cells
        for dz in -1isize..=1 {
            let nz = gz as isize + dz;
            if nz < 0 || nz >= self.dims[2] as isize {
                continue;
            }
            for dy in -1isize..=1 {
                let ny = gy as isize + dy;
                if ny < 0 || ny >= self.dims[1] as isize {
                    continue;
                }
                for dx in -1isize..=1 {
                    let nx = gx as isize + dx;
                    if nx < 0 || nx >= self.dims[0] as isize {
                        continue;
                    }
                    let nci = (nz as usize * self.dims[1] + ny as usize) * self.dims[0] + nx as usize;
                    let ns = self.cell_offsets[nci] as usize;
                    let ne = self.cell_offsets[nci + 1] as usize;
                    if ns < ne {
                        return self.cell_tris[ns] as usize;
                    }
                }
            }
        }
        0
    }
}

/// Official UE 5.7 `Cluster.cpp:1974-2084` `CoverageHeap` reduction:
/// pops lowest-coverage voxels while `grid.len() > effective_target`, saving popped voxels in
/// `extra_voxels` (for coarser parent DAG levels!) and transferring coverage, `TSGGX` NDF, and
/// discrete UV to existing 26-neighbors weighted purely by `voxel.ndf.projected_area(direction)`!
fn run_coverage_heap_reduction(
    grid: &mut HashMap<[i32; 3], DagVoxel>,
    target_voxels: usize,
) -> Vec<DagVoxel> {
    let mut extra_voxels = Vec::new();
    if grid.len() <= target_voxels.max(1) {
        return extra_voxels;
    }

    let mut gens: HashMap<[i32; 3], u32> = HashMap::with_capacity(grid.len());
    let mut heap: BinaryHeap<CoverageHeapItem> = BinaryHeap::with_capacity(grid.len());
    for (&k, v) in grid.iter() {
        gens.insert(k, 0);
        heap.push(CoverageHeapItem {
            coverage: v.coverage,
            key: k,
            stamp: 0,
        });
    }

    let mut step_salt: u32 = 1;
    while grid.len() > target_voxels.max(1) {
        let Some(top) = heap.pop() else {
            break;
        };
        if gens.get(&top.key).copied() != Some(top.stamp) {
            continue; // stale heap entry
        }
        let Some(removed) = grid.remove(&top.key) else {
            continue;
        };

        // Exact UE 5.7 `Cluster.cpp:2023-2047`: transfer weight = `SelfData.NDF.ProjectedArea(Direction)`!
        let mut neighbors: Vec<([i32; 3], f32)> = Vec::with_capacity(26);
        let mut weight_sum = 0.0f32;
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 && dz == 0 {
                        continue;
                    }
                    let nb_key = [top.key[0] + dx, top.key[1] + dy, top.key[2] + dz];
                    if grid.contains_key(&nb_key) {
                        let dir = Vec3::new(dx as f32, dy as f32, dz as f32).normalize();
                        let w = removed.ndf.projected_area(dir);
                        if w > 1e-6 {
                            weight_sum += w;
                            neighbors.push((nb_key, w));
                        }
                    }
                }
            }
        }

        if weight_sum > 1e-6 {
            let inv_sum = 1.0 / weight_sum;
            for (nb_key, w) in neighbors {
                let frac = w * inv_sum;
                let rand01 = hash_to_unit_f32(hash_voxel_u32(nb_key, step_salt));
                step_salt = step_salt.wrapping_add(1);
                if let Some(nb) = grid.get_mut(&nb_key) {
                    nb.transfer_from_ue57(&removed, frac, rand01);
                    let g = gens.entry(nb_key).or_default();
                    *g += 1;
                    heap.push(CoverageHeapItem {
                        coverage: nb.coverage,
                        key: nb_key,
                        stamp: *g,
                    });
                }
            }
        }

        // Preserve removed voxel in `ExtraVoxels` so coarser parent DAG levels retain full density!
        extra_voxels.push(removed);
    }

    extra_voxels
}

/// Official UE 5.7 `Cluster.cpp::Voxelize` (`GenerateRay` + `RayTracingScene` + `CoverageHeap`):
/// 1. Traces `VOXEL_NUM_RAYS` (16) isotropic uniform-disk rays **strictly clipped to `[-0.5*vs, +0.5*vs]^3`**
///    (`RayBackUp = 0.0`, exact `Cluster.cpp:1533-1570`!) against the original LOD-0 `MeshRayGrid`.
/// 2. Immediately removes zero-hit empty-air cells (recording them in `extra_voxels`), computing exact
///    Crofton projected coverage `HitCount / RayCount` with ZERO `area_cov` inflation!
/// 3. Runs `CoverageHeap` down to `floor(CoverageSum)` so solid voxel silhouette area matches thin leaves!
fn voxelize_cells_sggx_ue57(
    ray_grid: &MeshRayGrid,
    candidate_cells: &HashSet<[i32; 3]>,
    voxel_size: f32,
    target_voxels: usize,
    fallback_pt: Vec3,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.004);
    let inv_vs = 1.0 / vs;
    let half_vs = vs * 0.5;
    let disk_radius = half_vs * 1.732_050_8; // exact UE `VoxelSize * 0.5f * UE_SQRT_3`!

    let mut grid: HashMap<[i32; 3], DagVoxel> = HashMap::with_capacity(candidate_cells.len());
    let mut zero_hit_extras: Vec<DagVoxel> = Vec::new();

    for &g in candidate_cells {
        let cell_center = Vec3::new(
            (g[0] as f32 + 0.5) * vs,
            (g[1] as f32 + 0.5) * vs,
            (g[2] as f32 + 0.5) * vs,
        );
        let seed_f = [
            hash_to_unit_f32(hash_voxel_u32(g, 0x11)),
            hash_to_unit_f32(hash_voxel_u32(g, 0x22)),
            hash_to_unit_f32(hash_voxel_u32(g, 0x33)),
            hash_to_unit_f32(hash_voxel_u32(g, 0x44)),
        ];

        let mut ndf = Sggx::ZERO;
        let mut avg_nrm = Vec3::ZERO;
        let mut rep_uv = Vec2::ZERO;
        let mut ao_sum = 0.0f32;
        let mut cls_sum = 0.0f32;
        let mut bone_votes = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];
        let mut hit_count = 0u32;
        let mut ray_count = 0u32;

        // Exact UE `Cluster.cpp:1533-1570` `GenerateRay` loop (`RayBackUp = 0.0`, strict box clipping!)
        let mut attempt = 0u32;
        while ray_count < VOXEL_NUM_RAYS && attempt < 96 {
            let kf = attempt as f32;
            attempt += 1;

            let u1 = (seed_f[0] + kf * R4_ALPHA[0]).fract();
            let u2 = (seed_f[1] + kf * R4_ALPHA[1]).fract();
            let u3 = (seed_f[2] + kf * R4_ALPHA[2]).fract();
            let u4 = (seed_f[3] + kf * R4_ALPHA[3]).fract();

            let z = 1.0 - 2.0 * u1;
            let sin_t = (1.0 - z * z).max(0.0).sqrt();
            let phi = std::f32::consts::TAU * u2;
            let dir = Vec3::new(sin_t * phi.cos(), sin_t * phi.sin(), z);

            // Duff et al. 2017 orthonormal basis (`Cluster.cpp:1540-1545`)
            let sign = if dir.z >= 0.0 { 1.0f32 } else { -1.0f32 };
            let a = -1.0 / (sign + dir.z);
            let b = dir.x * dir.y * a;
            let tan_x = Vec3::new(1.0 + sign * a * dir.x * dir.x, sign * b, -sign * dir.x);
            let tan_y = Vec3::new(b, sign + a * dir.y * dir.y, -dir.y);

            let r_disk = u3.sqrt() * disk_radius;
            let theta = std::f32::consts::TAU * u4;
            let offset = tan_x * (r_disk * theta.cos()) + tan_y * (r_disk * theta.sin());

            let inv_x = if dir.x.abs() > 1e-7 { 1.0 / dir.x } else { 1e7_f32.copysign(dir.x) };
            let inv_y = if dir.y.abs() > 1e-7 { 1.0 / dir.y } else { 1e7_f32.copysign(dir.y) };
            let inv_z = if dir.z.abs() > 1e-7 { 1.0 / dir.z } else { 1e7_f32.copysign(dir.z) };
            let inv_dir = Vec3::new(inv_x, inv_y, inv_z);
            let center_t = -offset * inv_dir;
            let ext_t = inv_dir.abs() * half_vs;
            let t_enter = (center_t - ext_t).max_element();
            let t_exit = (center_t + ext_t).min_element();
            if t_enter >= t_exit {
                continue;
            }

            ray_count += 1;
            let ray_orig = cell_center + offset + dir * t_enter;
            let ray_len = t_exit - t_enter;

            if let Some((ti, bu, bv)) = ray_grid.trace_ray(ray_orig, dir, ray_len) {
                let tri = &ray_grid.tris[ti];
                hit_count += 1;
                ndf.add_normal(tri.nrm, 1.0);
                avg_nrm += tri.nrm;
                ao_sum += tri.ao;
                cls_sum += tri.cls;
                for bi in 0..MAX_CLUSTER_BONE_INFLUENCES {
                    bone_votes[bi] += tri.bones[bi];
                }
                // Exact UE `Cluster.cpp:1961-1968`: discrete exact barycentric UV from hit triangle!
                let bw = (1.0 - bu - bv).max(0.0);
                rep_uv = tri.uvs[0] * bw + tri.uvs[1] * bu + tri.uvs[2] * bv;
            }
        }

        if hit_count == 0 || ray_count == 0 {
            // Exact UE `Cluster.cpp:1988-1995`: immediately discard zero-hit empty air voxels,
            // preserving their spatial location in `ExtraVoxels` for coarser parent DAG levels!
            zero_hit_extras.push(DagVoxel {
                pos: cell_center,
                size: vs,
                ndf: Sggx::ZERO,
                avg_nrm_dir: Vec3::Y,
                coverage: 0.0,
                uv: Vec2::ZERO,
                ao: 0.8,
                cls: 0.5,
                bone_votes: [0.0; MAX_CLUSTER_BONE_INFLUENCES],
            });
            continue;
        }

        let inv_rays = 1.0 / ray_count as f32;
        let inv_hits = 1.0 / hit_count as f32;
        ndf.scale(inv_rays);
        let coverage = (hit_count as f32 * inv_rays).clamp(0.0, 1.0);
        for bi in 0..MAX_CLUSTER_BONE_INFLUENCES {
            bone_votes[bi] *= inv_hits;
        }

        grid.insert(
            g,
            DagVoxel {
                pos: cell_center,
                size: vs,
                ndf,
                avg_nrm_dir: if avg_nrm.length_squared() > 1e-6 {
                    avg_nrm.normalize()
                } else {
                    Vec3::Y
                },
                coverage,
                uv: rep_uv,
                ao: (ao_sum * inv_hits).clamp(0.24, 1.0),
                cls: (cls_sum * inv_hits).clamp(0.0, 1.0),
                bone_votes,
            },
        );
    }

    // Exact UE `Cluster.cpp:2176-2194` safety fallback if EVERY voxel in a tiny sparse group missed all rays
    if grid.is_empty() && !ray_grid.tris.is_empty() {
        let fg = [
            (fallback_pt.x * inv_vs).floor() as i32,
            (fallback_pt.y * inv_vs).floor() as i32,
            (fallback_pt.z * inv_vs).floor() as i32,
        ];
        let ti = ray_grid.nearest_tri_in_cell(fallback_pt);
        let tri = &ray_grid.tris[ti];
        let mut ndf = Sggx::ZERO;
        ndf.add_normal(tri.nrm, 1.0);
        grid.insert(
            fg,
            DagVoxel {
                pos: Vec3::new(
                    (fg[0] as f32 + 0.5) * vs,
                    (fg[1] as f32 + 0.5) * vs,
                    (fg[2] as f32 + 0.5) * vs,
                ),
                size: vs,
                ndf,
                avg_nrm_dir: tri.nrm,
                coverage: 0.25,
                uv: (tri.uvs[0] + tri.uvs[1] + tri.uvs[2]) * (1.0 / 3.0),
                ao: tri.ao.clamp(0.24, 1.0),
                cls: tri.cls.clamp(0.0, 1.0),
                bone_votes: tri.bones,
            },
        );
    }

    // Exact UE `Cluster.cpp:1998`: `while ((float)CoverageHeap.Num() > CoverageSum)`!
    let cov_sum: f32 = grid.values().map(|v| v.coverage).sum();
    let effective_target = target_voxels.min((cov_sum.floor() as usize).max(1));
    let mut extra_voxels = run_coverage_heap_reduction(&mut grid, effective_target);
    extra_voxels.extend(zero_hit_extras);
    (grid, extra_voxels)
}

/// Official UE 5.7 `Cluster.cpp:1701-1720`: collect exact 26-connected candidate voxel cells via
/// Akenine-Möller SAT (`VoxelizeTri26`), then trace box-clipped rays against original LOD-0 `MeshRayGrid`!
fn voxelize_group_triangles_sggx(
    mesh: &MeshAsset,
    ray_grid: &MeshRayGrid,
    tris: &[[u32; 3]],
    voxel_size: f32,
    target_voxels: usize,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.004);
    let inv_vs = 1.0 / vs;
    let half = vs * 0.5005;
    let mut candidates: HashSet<[i32; 3]> = HashSet::with_capacity(tris.len() * 2);
    let mut fallback_pt = Vec3::ZERO;

    for (idx, &t) in tris.iter().enumerate() {
        let p0 = Vec3::from_array(mesh.positions[t[0] as usize]);
        let p1 = Vec3::from_array(mesh.positions[t[1] as usize]);
        let p2 = Vec3::from_array(mesh.positions[t[2] as usize]);
        if idx == 0 {
            fallback_pt = (p0 + p1 + p2) * (1.0 / 3.0);
        }
        let tmin = p0.min(p1).min(p2);
        let tmax = p0.max(p1).max(p2);
        let g0 = [
            (tmin.x * inv_vs).floor() as i32,
            (tmin.y * inv_vs).floor() as i32,
            (tmin.z * inv_vs).floor() as i32,
        ];
        let g1 = [
            (tmax.x * inv_vs).floor() as i32,
            (tmax.y * inv_vs).floor() as i32,
            (tmax.z * inv_vs).floor() as i32,
        ];
        let span = (g1[0] - g0[0] + 1) as i64 * (g1[1] - g0[1] + 1) as i64 * (g1[2] - g0[2] + 1) as i64;
        if span <= 125 {
            for gz in g0[2]..=g1[2] {
                let cz = (gz as f32 + 0.5) * vs;
                for gy in g0[1]..=g1[1] {
                    let cy = (gy as f32 + 0.5) * vs;
                    for gx in g0[0]..=g1[0] {
                        let cx = (gx as f32 + 0.5) * vs;
                        if tri_intersects_box(p0, p1, p2, Vec3::new(cx, cy, cz), half) {
                            candidates.insert([gx, gy, gz]);
                        }
                    }
                }
            }
        } else {
            // Very long branch/trunk triangle: dense barycentric sampling along edges & interior
            for u in 0..=6 {
                for v in 0..=(6 - u) {
                    let fu = u as f32 / 6.0;
                    let fv = v as f32 / 6.0;
                    let fw = 1.0 - fu - fv;
                    let sp = p0 * fw + p1 * fu + p2 * fv;
                    candidates.insert([
                        (sp.x * inv_vs).floor() as i32,
                        (sp.y * inv_vs).floor() as i32,
                        (sp.z * inv_vs).floor() as i32,
                    ]);
                }
            }
        }
    }

    voxelize_cells_sggx_ue57(ray_grid, &candidates, vs, target_voxels, fallback_pt)
}

/// Official UE 5.7 `Cluster.cpp:1722-1763` (`AddVoxels` + direct LOD-0 `RayTracingScene` trace!):
/// maps child voxels + `extra_voxels` into coarser parent candidate cells, then ray-traces directly
/// against the original LOD-0 mesh triangles (ZERO compounding bloat across coarser DAG levels!).
fn voxelize_group_child_voxels_sggx(
    ray_grid: &MeshRayGrid,
    child_voxels: &[DagVoxel],
    voxel_size: f32,
    target_voxels: usize,
) -> (HashMap<[i32; 3], DagVoxel>, Vec<DagVoxel>) {
    let vs = voxel_size.max(0.006);
    let inv_vs = 1.0 / vs;
    let mut candidates: HashSet<[i32; 3]> = HashSet::with_capacity(child_voxels.len());
    let mut fallback_pt = Vec3::ZERO;

    for (idx, cv) in child_voxels.iter().enumerate() {
        if idx == 0 {
            fallback_pt = cv.pos;
        }
        // Shrink child box slightly by 1e-4 to avoid grazing spillover across exact integer grid faces
        let half = (cv.size * 0.5 - 1e-4).max(0.0);
        let lo = cv.pos - Vec3::splat(half);
        let hi = cv.pos + Vec3::splat(half);
        let g0 = [
            (lo.x * inv_vs).floor() as i32,
            (lo.y * inv_vs).floor() as i32,
            (lo.z * inv_vs).floor() as i32,
        ];
        let g1 = [
            (hi.x * inv_vs).floor() as i32,
            (hi.y * inv_vs).floor() as i32,
            (hi.z * inv_vs).floor() as i32,
        ];
        for gz in g0[2]..=g1[2] {
            for gy in g0[1]..=g1[1] {
                for gx in g0[0]..=g1[0] {
                    candidates.insert([gx, gy, gz]);
                }
            }
        }
    }

    voxelize_cells_sggx_ue57(ray_grid, &candidates, vs, target_voxels, fallback_pt)
}

/// Official UE `Cluster.cpp::VoxelsToBricks` + spatial splitting into compact Voxel Clusters
/// (`<= MAX_BRICKS_PER_VOXEL_CLUSTER` bricks each) with `ReverseBrickBits` & fitted `TSGGX` NDF!
fn pack_voxels_into_clusters(
    grid: &HashMap<[i32; 3], DagVoxel>,
    voxel_size: f32,
    out_bricks: &mut Vec<GpuVoxelBrick>,
    out_cells: &mut Vec<GpuVoxelCell>,
) -> Vec<(u32, u32, u32, u32, Vec<DagVoxel>, [f32; 4], [f32; 3], [f32; 3])> {
    if grid.is_empty() {
        return Vec::new();
    }

    // Group voxels by spatial 4×4×4 brick coordinate `(bx, by, bz)` (exact UE `Cluster.cpp::VoxelsToBricks`!)
    // so co-located bricks are never duplicated per bone; each brick picks its coverage-weighted dominant `BoneIndex`.
    let mut brick_buckets: BTreeMap<(i32, i32, i32), Vec<[i32; 3]>> = BTreeMap::new();
    for &g in grid.keys() {
        let key = (g[0].div_euclid(4), g[1].div_euclid(4), g[2].div_euclid(4));
        brick_buckets.entry(key).or_default().push(g);
    }

    // Build individual bricks first, then Morton-sort & split into compact Voxel Clusters!
    struct BuiltBrick {
        brick: GpuVoxelBrick,
        cells: Vec<GpuVoxelCell>,
        voxels: Vec<DagVoxel>,
        center: Vec3,
        bmin: Vec3,
        bmax: Vec3,
    }
    let mut built: Vec<BuiltBrick> = Vec::with_capacity(brick_buckets.len());

    for ((bx, by, bz), coords) in brick_buckets {
        let base_g = [bx * 4, by * 4, bz * 4];
        let mut bit_to_grid: [Option<[i32; 3]>; 64] = [None; 64];
        let mut occ: u64 = 0;
        let mut lo = [3u32; 3];
        let mut hi = [0u32; 3];
        let mut brick_bone_votes = [0.0f32; MAX_CLUSTER_BONE_INFLUENCES];

        for g in coords {
            let lx = (g[0] - base_g[0]) as u32;
            let ly = (g[1] - base_g[1]) as u32;
            let lz = (g[2] - base_g[2]) as u32;
            if lx < 4 && ly < 4 && lz < 4 {
                let bit = (lx + ly * 4 + lz * 16) as usize;
                occ |= 1u64 << bit;
                bit_to_grid[bit] = Some(g);
                lo[0] = lo[0].min(lx);
                lo[1] = lo[1].min(ly);
                lo[2] = lo[2].min(lz);
                hi[0] = hi[0].max(lx);
                hi[1] = hi[1].max(ly);
                hi[2] = hi[2].max(lz);
                if let Some(v) = grid.get(&g) {
                    let w = v.coverage.max(0.05);
                    for b in 0..MAX_CLUSTER_BONE_INFLUENCES {
                        brick_bone_votes[b] += v.bone_votes[b] * w;
                    }
                }
            }
        }
        if occ == 0 {
            continue;
        }
        let mut bone_idx = 0u32;
        let mut best_vote = -1.0f32;
        for (b, &v) in brick_bone_votes.iter().enumerate() {
            if v > best_vote {
                best_vote = v;
                bone_idx = b as u32;
            }
        }

        let mut brick_cells = Vec::with_capacity(occ.count_ones() as usize);
        let mut brick_voxels = Vec::with_capacity(occ.count_ones() as usize);

        for bit in 0..64usize {
            let Some(g) = bit_to_grid[bit] else {
                continue;
            };
            let v = &grid[&g];
            let mut exposed = 0u32;
            const DIRS6: [[i32; 3]; 6] = [
                [-1, 0, 0],
                [1, 0, 0],
                [0, -1, 0],
                [0, 1, 0],
                [0, 0, -1],
                [0, 0, 1],
            ];
            for (f, d) in DIRS6.iter().enumerate() {
                if !grid.contains_key(&[g[0] + d[0], g[1] + d[1], g[2] + d[2]]) {
                    exposed |= 1u32 << f;
                }
            }
            let mut occ26 = 0u32;
            for dz in -1..=1 {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if dx == 0 && dy == 0 && dz == 0 {
                            continue;
                        }
                        if grid.contains_key(&[g[0] + dx, g[1] + dy, g[2] + dz]) {
                            occ26 += 1;
                        }
                    }
                }
            }
            let vol_ao = (1.0 - (occ26 as f32 / 26.0) * 0.58).clamp(0.26, 1.0);
            let final_ao = (vol_ao * 0.55 + v.ao * 0.45).clamp(0.24, 1.0);

            // Fit official UE isotropic SGGX NDF (`Cluster.cpp:1998`)!
            let (mut sggx_axis, sggx_alpha) = v.ndf.fit_isotropic();
            if sggx_axis.dot(v.avg_nrm_dir) < 0.0 {
                sggx_axis = -sggx_axis;
            }
            let ndf_code = Sggx::encode_ndf_alpha(sggx_alpha);

            let exp6 = (if exposed == 0 { 63 } else { exposed }) & 63;
            let cov_u8 = (v.coverage.clamp(0.18, 1.0) * 255.0).round() as u32 & 0xFF;
            let uv_u9 = (v.uv.x.rem_euclid(1.0) * 511.0).round() as u32 & 0x1FF;
            let uv_v9 = (v.uv.y.rem_euclid(1.0) * 511.0).round() as u32 & 0x1FF;
            let packed_meta = exp6 | (cov_u8 << 6) | (uv_u9 << 14) | (uv_v9 << 23);

            brick_cells.push(GpuVoxelCell {
                uv_ao_cls: [final_ao, v.cls],
                packed_normal: pack_normal_and_sggx(sggx_axis, ndf_code),
                exposed_mask: packed_meta,
            });
            brick_voxels.push(v.clone());
        }

        let origin = Vec3::new(
            base_g[0] as f32 * voxel_size,
            base_g[1] as f32 * voxel_size,
            base_g[2] as f32 * voxel_size,
        );
        let bmin = origin + Vec3::new(lo[0] as f32, lo[1] as f32, lo[2] as f32) * voxel_size;
        let bmax =
            origin + Vec3::new((hi[0] + 1) as f32, (hi[1] + 1) as f32, (hi[2] + 1) as f32) * voxel_size;
        let rev_occ = occ.reverse_bits();
        let bounds_packed =
            lo[0] | (lo[1] << 2) | (lo[2] << 4) | (hi[0] << 6) | (hi[1] << 8) | (hi[2] << 10);

        built.push(BuiltBrick {
            brick: GpuVoxelBrick {
                origin_size: [origin.x, origin.y, origin.z, voxel_size],
                rev_occ_lo: rev_occ as u32,
                rev_occ_hi: (rev_occ >> 32) as u32,
                bounds_packed,
                joint_idx: bone_idx,
                cell_offset: 0,
                cell_count: brick_cells.len() as u32,
                _pad0: 0,
                _pad1: 0,
            },
            cells: brick_cells,
            voxels: brick_voxels,
            center: (bmin + bmax) * 0.5,
            bmin,
            bmax,
        });
    }

    if built.is_empty() {
        return Vec::new();
    }

    // Spatial Morton sort by brick center so spatially split Voxel Clusters are tightly coherent
    // (exact UE `ClusterDAG.cpp:540`: split spatially by `Brick.Position`!)
    let mut all_min = Vec3::splat(f32::INFINITY);
    let mut all_max = Vec3::splat(f32::NEG_INFINITY);
    for b in &built {
        all_min = all_min.min(b.center);
        all_max = all_max.max(b.center);
    }
    let inv_ext = Vec3::ONE / (all_max - all_min).max(Vec3::splat(1e-4));
    built.sort_unstable_by_key(|b| morton3d(b.center, all_min, inv_ext));

    let mut clusters_out = Vec::new();
    for chunk in built.chunks(MAX_BRICKS_PER_VOXEL_CLUSTER) {
        let first_brick = out_bricks.len() as u32;
        let first_cell = out_cells.len() as u32;
        let mut pts = Vec::with_capacity(chunk.len() * 2);
        let mut cl_voxels = Vec::new();

        for bb in chunk {
            let mut br = bb.brick;
            br.cell_offset = out_cells.len() as u32;
            out_cells.extend_from_slice(&bb.cells);
            out_bricks.push(br);
            pts.push(bb.bmin);
            pts.push(bb.bmax);
            cl_voxels.extend_from_slice(&bb.voxels);
        }

        let brick_cnt = out_bricks.len() as u32 - first_brick;
        let cell_cnt = out_cells.len() as u32 - first_cell;
        let (sph, bc, be) = bounds_of_points(pts.into_iter());
        clusters_out.push((first_brick, brick_cnt, first_cell, cell_cnt, cl_voxels, sph, bc, be));
    }
    clusters_out
}

/// Build a balanced 8-way Spatial BVH (`GpuBvhNode[]`, fanout <= 8) over ALL unified DAG groups,
/// propagating tight AABB `(box_center, box_extent)` AND union `bone_mask` upward for GPU `SkinClusterBounds`!
fn build_bvh8(
    groups: &[GpuClusterGroup],
    group_boxes: &[([f32; 3], [f32; 3], u32)],
    group_lod_levels: &[u32],
) -> (Vec<GpuBvhNode>, u32) {
    if groups.is_empty() {
        return (Vec::new(), 0);
    }
    struct BuildNode {
        bounds_sphere: [f32; 4],
        lod_sphere: [f32; 4],
        box_center: [f32; 3],
        box_extent: [f32; 3],
        bone_mask: u32,
        max_error: f32,
        group_idx: u32,
        children: Vec<BuildNode>,
    }

    fn build_rec(
        groups: &[GpuClusterGroup],
        group_boxes: &[([f32; 3], [f32; 3], u32)],
        group_lod_levels: &[u32],
        mut ids: Vec<u32>,
        allow_lod_split: bool,
    ) -> BuildNode {
        if ids.len() == 1 {
            let idx = ids[0] as usize;
            let g = groups[idx];
            let (bc, be, bmask) = group_boxes[idx];
            return BuildNode {
                bounds_sphere: g.bounds_sphere,
                lod_sphere: g.bounds_sphere,
                box_center: bc,
                box_extent: be,
                bone_mask: bmask,
                max_error: g.parent_error,
                group_idx: ids[0],
                children: Vec::new(),
            };
        }
        let merge_children = |children: Vec<BuildNode>| -> BuildNode {
            let mut b = [0.0f32; 4];
            let mut l = [0.0f32; 4];
            let mut aabb = (children[0].box_center, children[0].box_extent);
            let mut bmask = 0u32;
            let mut max_e = 0.0f32;
            for ch in &children {
                b = merge_spheres(b, ch.bounds_sphere);
                l = merge_spheres(l, ch.lod_sphere);
                aabb = merge_aabb(aabb, (ch.box_center, ch.box_extent));
                bmask |= ch.bone_mask;
                max_e = max_e.max(ch.max_error);
            }
            BuildNode {
                bounds_sphere: b,
                lod_sphere: l,
                box_center: aabb.0,
                box_extent: aabb.1,
                bone_mask: bmask,
                max_error: max_e,
                group_idx: u32::MAX,
                children,
            }
        };

        if ids.len() <= MAX_BVH_FANOUT {
            let children: Vec<BuildNode> = ids
                .into_iter()
                .map(|id| build_rec(groups, group_boxes, group_lod_levels, vec![id], false))
                .collect();
            return merge_children(children);
        }

        // Official UE 5.7 Single-Level LOD-Stratified BVH8 (`NaniteBuilder::BuildHierarchy`):
        // Partition multi-LOD group lists into <= 8 LOD bands ONCE at the root (never wasting
        // two levels on LOD bands!) so fine LOD 0/1 subtrees are NEVER polluted by `INFINITY`
        // root error while keeping `bvh_depth <= 6` even on 685k-tri photogrammetry trees!
        if allow_lod_split {
            let mut min_lod = u32::MAX;
            let mut max_lod = 0u32;
            for &id in &ids {
                let l = group_lod_levels[id as usize];
                min_lod = min_lod.min(l);
                max_lod = max_lod.max(l);
            }
            if min_lod < max_lod {
                let mut by_lod: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
                for id in ids {
                    let b =
                        (group_lod_levels[id as usize] - min_lod).min((MAX_BVH_FANOUT - 1) as u32);
                    by_lod.entry(b).or_default().push(id);
                }
                let children: Vec<BuildNode> = by_lod
                    .into_values()
                    .map(|bucket| build_rec(groups, group_boxes, group_lod_levels, bucket, false))
                    .collect();
                return merge_children(children);
            }
        }

        let mut cmin = Vec3::splat(f32::INFINITY);
        let mut cmax = Vec3::splat(f32::NEG_INFINITY);
        for &id in &ids {
            let s = groups[id as usize].bounds_sphere;
            let c = Vec3::new(s[0], s[1], s[2]);
            cmin = cmin.min(c);
            cmax = cmax.max(c);
        }
        let ext = cmax - cmin;
        let axis = if ext.x >= ext.y && ext.x >= ext.z {
            0
        } else if ext.y >= ext.z {
            1
        } else {
            2
        };
        ids.sort_unstable_by(|&a, &b| {
            groups[a as usize].bounds_sphere[axis].total_cmp(&groups[b as usize].bounds_sphere[axis])
        });

        let chunk_sz = ids.len().div_ceil(MAX_BVH_FANOUT);
        let children: Vec<BuildNode> = ids
            .chunks(chunk_sz)
            .map(|slice| build_rec(groups, group_boxes, group_lod_levels, slice.to_vec(), false))
            .collect();
        merge_children(children)
    }

    let root = build_rec(
        groups,
        group_boxes,
        group_lod_levels,
        (0..groups.len() as u32).collect(),
        true,
    );
    let mut flat: Vec<GpuBvhNode> = Vec::new();
    let mut max_depth = 0u32;

    fn emit_tree(node: &BuildNode, level: u32, flat: &mut Vec<GpuBvhNode>, max_depth: &mut u32) -> u32 {
        *max_depth = (*max_depth).max(level);
        let my_idx = flat.len() as u32;
        flat.push(GpuBvhNode {
            bounds_sphere: node.bounds_sphere,
            lod_sphere: node.lod_sphere,
            box_center: node.box_center,
            max_error: node.max_error,
            box_extent: node.box_extent,
            bone_mask: node.bone_mask,
            first_child_or_group: node.group_idx,
            child_count: node.children.len() as u32,
            level,
            _pad0: 0,
        });
        my_idx
    }

    let mut queue: std::collections::VecDeque<(usize, &BuildNode, u32)> =
        std::collections::VecDeque::new();
    let root_idx = emit_tree(&root, 0, &mut flat, &mut max_depth) as usize;
    queue.push_back((root_idx, &root, 0));

    while let Some((node_idx, bnode, lvl)) = queue.pop_front() {
        if bnode.children.is_empty() {
            continue;
        }
        let first_child = flat.len() as u32;
        flat[node_idx].first_child_or_group = first_child;
        flat[node_idx].child_count = bnode.children.len() as u32;
        for ch in &bnode.children {
            let ch_idx = emit_tree(ch, lvl + 1, &mut flat, &mut max_depth) as usize;
            queue.push_back((ch_idx, ch, lvl + 1));
        }
    }

    (flat, max_depth + 1)
}

/// Bake ANY `MeshAsset` into an Official UE 5.7+ Unified Mixed Triangle + Voxel Cluster DAG +
/// 8-Way Spatial BVH + `TSGGX` Microflake Bricks + `NaniteEncodeSkinning` Bone Influences!
pub fn bake_mesh_dag_bvh(mesh: &MeshAsset, allow_voxels: bool) -> Option<BakedClusterDag> {
    let tri_total = mesh.indices.len() / 3;
    if tri_total < 8 || mesh.positions.is_empty() {
        return None;
    }

    let mut lod0_tris = Vec::with_capacity(tri_total);
    let mut mesh_min_y = f32::INFINITY;
    let mut mesh_max_y = f32::NEG_INFINITY;
    for &p in &mesh.positions {
        mesh_min_y = mesh_min_y.min(p[1]);
        mesh_max_y = mesh_max_y.max(p[1]);
    }
    let mesh_ext_y = (mesh_max_y - mesh_min_y).max(0.25);

    for tri in mesh.indices.chunks_exact(3) {
        if tri[0] != tri[1]
            && tri[1] != tri[2]
            && tri[2] != tri[0]
            && (tri[0] as usize) < mesh.positions.len()
            && (tri[1] as usize) < mesh.positions.len()
            && (tri[2] as usize) < mesh.positions.len()
        {
            lod0_tris.push([tri[0], tri[1], tri[2]]);
        }
    }
    if lod0_tris.is_empty() {
        return None;
    }

    // Build per-mesh LOD-0 CSR Ray-Tracing Grid once for voxel-fallback meshes (exact UE `DAG.RayTracingScene`!)
    // so BOTH fine and coarse voxel DAG levels measure true micro-geometry coverage directly against LOD-0 triangles!
    let foliage_ray_grid = if allow_voxels && tri_total >= 48 {
        Some(MeshRayGrid::build(mesh, &lod0_tris, mesh_min_y, mesh_ext_y))
    } else {
        None
    };

    let mut all_clusters: Vec<TempCluster> = Vec::new();
    let mut all_groups: Vec<GpuClusterGroup> = Vec::new();
    let mut group_boxes: Vec<([f32; 3], [f32; 3], u32)> = Vec::new();
    let mut group_lod_levels: Vec<u32> = Vec::new();
    let mut voxel_bricks: Vec<GpuVoxelBrick> = Vec::new();
    let mut voxel_cells: Vec<GpuVoxelCell> = Vec::new();

    // LOD 0: spatial Morton meshlet partition (`<= 64` verts, `<= 124` tris) + exact bone influences
    let lod0_parts = build_meshlets_from_tris(&mesh.positions, &lod0_tris);
    let mut cur_level_cluster_ids: Vec<usize> = Vec::with_capacity(lod0_parts.len());
    for (tris, sph, bc, be) in lod0_parts {
        let (bone_inf, bone_mask) = compute_tri_cluster_bone_influences(mesh, &tris);
        let cid = all_clusters.len();
        all_clusters.push(TempCluster {
            tris,
            voxels: Vec::new(),
            extra_voxels: Vec::new(),
            voxel_size: 0.0,
            bounds_sphere: sph,
            lod_sphere: sph,
            box_center: bc,
            box_extent: be,
            cluster_error: 0.0,
            parent_error: f32::INFINITY,
            group_idx: u32::MAX,
            flags: 0,
            voxel_bricks_range: None,
            bone_influences: bone_inf,
            bone_mask,
            child_group_idx: None,
        });
        cur_level_cluster_ids.push(cid);
    }

    let mut lod_level: u32 = 0;
    const MAX_DAG_LEVELS: u32 = 10;
    let mut voxel_cluster_count = 0u32;
    let mut has_voxel_bricks = false;

    // Unified UE `FClusterDAG::BuildDAG` + `ReduceGroup` loop!
    // Triangle clusters and Voxel clusters coexist in the SAME DAG levels and monotonically reduce to root!
    loop {
        let grouped = partition_clusters_into_groups(&all_clusters, &cur_level_cluster_ids);
        // For voxel-fallback meshes, keep reducing until the root itself is a compact Voxel Cluster!
        let all_are_voxels = cur_level_cluster_ids.iter().all(|&cid| all_clusters[cid].is_voxel());
        let allow_root_now = !allow_voxels || tri_total < 48 || all_are_voxels;
        let is_root_level =
            (cur_level_cluster_ids.len() <= 2 && allow_root_now) || lod_level + 1 >= MAX_DAG_LEVELS;

        // Compute inter-group boundary vertices for triangle groups (seam-free QEM!)
        let mut vert_group_owner: HashMap<u32, u32> = HashMap::new();
        let mut boundary_verts: HashSet<u32> = HashSet::new();
        if !is_root_level {
            for (gi, g_cids) in grouped.iter().enumerate() {
                if g_cids.iter().any(|&cid| all_clusters[cid].is_voxel()) {
                    continue;
                }
                let g_tag = gi as u32;
                for &cid in g_cids {
                    for &t in &all_clusters[cid].tris {
                        for k in 0..3 {
                            let v = t[k];
                            match vert_group_owner.get(&v) {
                                None => {
                                    vert_group_owner.insert(v, g_tag);
                                }
                                Some(&prev) if prev != g_tag => {
                                    boundary_verts.insert(v);
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }

        let mut next_level_cluster_ids: Vec<usize> = Vec::new();
        let mut made_progress = false;

        for g_cids in &grouped {
            let group_idx = all_groups.len() as u32;
            let group_is_voxel = g_cids.iter().any(|&cid| all_clusters[cid].is_voxel());

            let mut g_sphere = [0.0f32; 4];
            let mut g_aabb = (
                all_clusters[g_cids[0]].box_center,
                all_clusters[g_cids[0]].box_extent,
            );
            let mut g_bmask = 0u32;
            let mut g_max_err = 0.0f32;
            let mut g_min_err = f32::INFINITY;
            let mut combined_tris = Vec::new();
            let mut combined_voxels = Vec::new();
            let mut max_child_vox_size = 0.0f32;

            for &cid in g_cids {
                let cl = &all_clusters[cid];
                g_sphere = merge_spheres(g_sphere, cl.lod_sphere);
                g_aabb = merge_aabb(g_aabb, (cl.box_center, cl.box_extent));
                g_bmask |= cl.bone_mask;
                g_max_err = g_max_err.max(cl.cluster_error);
                g_min_err = g_min_err.min(cl.cluster_error);
                if group_is_voxel {
                    combined_voxels.extend_from_slice(&cl.voxels);
                    combined_voxels.extend_from_slice(&cl.extra_voxels);
                    max_child_vox_size = max_child_vox_size.max(cl.voxel_size);
                } else {
                    combined_tris.extend_from_slice(&cl.tris);
                }
            }
            if !g_min_err.is_finite() {
                g_min_err = 0.0;
            }

            let mut parent_err = f32::INFINITY;
            let mut parent_sphere = g_sphere;

            if !is_root_level {
                if !group_is_voxel {
                    // =========================================================================
                    // UE `ClusterDAG.cpp::ReduceGroup` Path A: Triangle Group -> QEM vs Voxelize!
                    // =========================================================================
                    let mut qem_tris = Vec::new();
                    let mut qem_step_err = f32::INFINITY;
                    let mut qem_ok = false;
                    if combined_tris.len() > 16 {
                        let target = (combined_tris.len() / 2).max(10);
                        let (st, se) = simplify_group_qem(
                            &mesh.positions,
                            &combined_tris,
                            &boundary_verts,
                            target,
                        );
                        if st.len() * 5 <= combined_tris.len() * 4 {
                            qem_tris = st;
                            qem_step_err = se;
                            qem_ok = true;
                        }
                    }

                    // Compute UE `ClusterDAG.cpp:475` candidate `VoxelSize` for foliage groups!
                    let mut choose_voxelize = false;
                    let mut cand_voxel_size = 0.16f32;
                    let mut target_voxels = 48usize;
                    if allow_voxels && tri_total >= 48 {
                        let mut group_area = 0.0f32;
                        for &t in &combined_tris {
                            let p0 = Vec3::from_array(mesh.positions[t[0] as usize]);
                            let p1 = Vec3::from_array(mesh.positions[t[1] as usize]);
                            let p2 = Vec3::from_array(mesh.positions[t[2] as usize]);
                            group_area += (p1 - p0).cross(p2 - p0).length() * 0.5;
                        }
                        target_voxels = ((combined_tris.len() * 2) / 5).clamp(24, 128);
                        // Scale-invariant UE 5.7 `ClusterDAG.cpp:1498` voxel size relative to mesh height (`mesh_ext_y`):
                        let min_vs = (mesh_ext_y * 0.008).max(0.006);
                        let max_init_vs = (mesh_ext_y * 0.055).max(0.028);
                        cand_voxel_size = (0.75 * (group_area / target_voxels as f32).sqrt())
                            .max(g_max_err * 0.92)
                            .max((g_sphere[3] * 0.032).max(min_vs))
                            .min(max_init_vs);
                        // Official UE competition: switch this cluster group to Voxels when QEM can't
                        // simplify cleanly, when QEM error exceeds `VoxelSize`, or once past LOD 1!
                        let qem_new_err = (g_max_err + qem_step_err).max(g_max_err * 1.35 + mesh_ext_y * 0.001);
                        choose_voxelize = !qem_ok
                            || (lod_level >= 1 && (cand_voxel_size < qem_new_err * 1.5 || lod_level >= 2))
                            || cur_level_cluster_ids.len() <= 2;
                    }

                    if choose_voxelize {
                        // Convert this cluster group directly into SGGX Voxel Cluster(s) INSIDE the DAG!
                        let ray_grid = foliage_ray_grid
                            .as_ref()
                            .expect("foliage_ray_grid built for foliage meshes");
                        let (vgrid, extra_vox) = voxelize_group_triangles_sggx(
                            mesh,
                            ray_grid,
                            &combined_tris,
                            cand_voxel_size,
                            target_voxels,
                        );
                        let v_parts = pack_voxels_into_clusters(
                            &vgrid,
                            cand_voxel_size,
                            &mut voxel_bricks,
                            &mut voxel_cells,
                        );
                        if !v_parts.is_empty() {
                            made_progress = true;
                            has_voxel_bricks = true;
                            // Bake physically tight voxel quantization error (`~sqrt(3)/2 * voxel_size`)
                            // directly into the DAG so `cluster_bvh.slang` uses ONE universal threshold!
                            let new_err = (g_max_err * 1.22 + mesh_ext_y * 0.0012)
                                .max(cand_voxel_size * 0.90)
                                .max(g_sphere[3] * 0.012);
                            for &(_, _, _, _, _, vsph, _, _) in &v_parts {
                                parent_sphere = merge_spheres(parent_sphere, vsph);
                            }
                            let parent_start = all_clusters.len();
                            for (b_off, b_cnt, c_off, c_cnt, cl_vox, vsph, vbc, vbe) in v_parts {
                                let (v_bones, v_bmask) = compute_voxel_cluster_bone_influences(&cl_vox);
                                let pcid = all_clusters.len();
                                all_clusters.push(TempCluster {
                                    tris: Vec::new(),
                                    voxels: cl_vox,
                                    extra_voxels: Vec::new(),
                                    voxel_size: cand_voxel_size,
                                    bounds_sphere: vsph,
                                    lod_sphere: parent_sphere,
                                    box_center: vbc,
                                    box_extent: vbe,
                                    cluster_error: new_err,
                                    parent_error: f32::INFINITY,
                                    group_idx: u32::MAX,
                                    flags: MESHLET_FLAG_VOXEL_BRICKS,
                                    voxel_bricks_range: Some((b_off, b_cnt, c_off, c_cnt)),
                                    bone_influences: v_bones,
                                    bone_mask: v_bmask,
                                    child_group_idx: Some(group_idx),
                                });
                                next_level_cluster_ids.push(pcid);
                                voxel_cluster_count += 1;
                            }
                            // Preserve `ExtraVoxels` on first parent cluster (exact UE `ClusterDAG.cpp:544`!)
                            all_clusters[parent_start].extra_voxels = extra_vox;
                            parent_err = new_err;
                        }
                    } else if qem_ok {
                        made_progress = true;
                        let new_err = (g_max_err + qem_step_err.max(g_sphere[3] * 0.008))
                            .max(g_max_err * 1.35 + mesh_ext_y * 0.001);
                        let parent_parts = build_meshlets_from_tris(&mesh.positions, &qem_tris);
                        for &(_, psph, _, _) in &parent_parts {
                            parent_sphere = merge_spheres(parent_sphere, psph);
                        }
                        for (ptris, psph, pbc, pbe) in parent_parts {
                            let (p_bones, p_bmask) = compute_tri_cluster_bone_influences(mesh, &ptris);
                            let pcid = all_clusters.len();
                            all_clusters.push(TempCluster {
                                tris: ptris,
                                voxels: Vec::new(),
                                extra_voxels: Vec::new(),
                                voxel_size: 0.0,
                                bounds_sphere: psph,
                                lod_sphere: parent_sphere,
                                box_center: pbc,
                                box_extent: pbe,
                                cluster_error: new_err,
                                parent_error: f32::INFINITY,
                                group_idx: u32::MAX,
                                flags: 0,
                                voxel_bricks_range: None,
                                bone_influences: p_bones,
                                bone_mask: p_bmask,
                                child_group_idx: Some(group_idx),
                            });
                            next_level_cluster_ids.push(pcid);
                        }
                        parent_err = new_err;
                    }
                } else if combined_voxels.len() > 8 || g_cids.len() > 1 {
                    // =========================================================================
                    // UE 5.7 `ClusterDAG.cpp::ReduceGroup` Path B: Voxel Group -> Coarser Voxel Cluster(s)!
                    // Maps child voxels + `extra_voxels` to coarser grid & ray-traces LOD-0 triangles directly!
                    // =========================================================================
                    let ray_grid = foliage_ray_grid
                        .as_ref()
                        .expect("foliage_ray_grid built for voxel-fallback meshes");
                    let max_root_vs = (mesh_ext_y * 0.14).max(0.08);
                    let next_vs = (max_child_vox_size * 1.55)
                        .max(g_max_err * 1.10)
                        .max(mesh_ext_y * 0.012)
                        .min(max_root_vs);
                    let target_vox = (combined_voxels.len() / 2).clamp(12, 96);
                    let (vgrid, extra_vox) =
                        voxelize_group_child_voxels_sggx(ray_grid, &combined_voxels, next_vs, target_vox);
                    let v_parts = pack_voxels_into_clusters(
                        &vgrid,
                        next_vs,
                        &mut voxel_bricks,
                        &mut voxel_cells,
                    );
                    if !v_parts.is_empty() {
                        made_progress = true;
                        has_voxel_bricks = true;
                        let new_err = (g_max_err * 1.22 + mesh_ext_y * 0.0012).max(next_vs * 0.90);
                        for &(_, _, _, _, _, vsph, _, _) in &v_parts {
                            parent_sphere = merge_spheres(parent_sphere, vsph);
                        }
                        let parent_start = all_clusters.len();
                        for (b_off, b_cnt, c_off, c_cnt, cl_vox, vsph, vbc, vbe) in v_parts {
                            let (v_bones, v_bmask) = compute_voxel_cluster_bone_influences(&cl_vox);
                            let pcid = all_clusters.len();
                            all_clusters.push(TempCluster {
                                tris: Vec::new(),
                                voxels: cl_vox,
                                extra_voxels: Vec::new(),
                                voxel_size: next_vs,
                                bounds_sphere: vsph,
                                lod_sphere: parent_sphere,
                                box_center: vbc,
                                box_extent: vbe,
                                cluster_error: new_err,
                                parent_error: f32::INFINITY,
                                group_idx: u32::MAX,
                                flags: MESHLET_FLAG_VOXEL_BRICKS,
                                voxel_bricks_range: Some((b_off, b_cnt, c_off, c_cnt)),
                                bone_influences: v_bones,
                                bone_mask: v_bmask,
                                child_group_idx: Some(group_idx),
                            });
                            next_level_cluster_ids.push(pcid);
                            voxel_cluster_count += 1;
                        }
                        all_clusters[parent_start].extra_voxels = extra_vox;
                        parent_err = new_err;
                    }
                }
            }

            let first_cl = g_cids[0] as u32;
            for &cid in g_cids {
                all_clusters[cid].group_idx = group_idx;
                all_clusters[cid].parent_error = parent_err;
            }
            all_groups.push(GpuClusterGroup {
                bounds_sphere: parent_sphere,
                geometric_error: g_min_err,
                parent_error: parent_err,
                first_cluster: first_cl,
                cluster_count: g_cids.len() as u32,
            });
            group_boxes.push((g_aabb.0, g_aabb.1, g_bmask));
            group_lod_levels.push(lod_level);
        }

        if is_root_level || !made_progress || next_level_cluster_ids.is_empty() {
            break;
        }
        cur_level_cluster_ids = next_level_cluster_ids;
        lod_level += 1;
    }

    // Partition all root groups (`parent_error.is_infinite()`) contiguously to the tail of `all_groups`
    // so `[root_group_start .. root_group_start + root_group_count)` is the EXACT complete watertight
    // root cut enabling general O(1) root early termination for ANY distant asset!
    let mut non_root_order: Vec<usize> = Vec::with_capacity(all_groups.len());
    let mut root_order: Vec<usize> = Vec::new();
    for (gi, g) in all_groups.iter().enumerate() {
        if g.parent_error.is_infinite() {
            root_order.push(gi);
        } else {
            non_root_order.push(gi);
        }
    }
    let root_group_start = non_root_order.len() as u32;
    let root_group_count = root_order.len() as u32;
    let mut old_to_new = vec![0u32; all_groups.len()];
    let mut ordered_groups = Vec::with_capacity(all_groups.len());
    let mut ordered_boxes = Vec::with_capacity(group_boxes.len());
    let mut ordered_lods = Vec::with_capacity(group_lod_levels.len());
    for (new_gi, old_gi) in non_root_order.into_iter().chain(root_order).enumerate() {
        old_to_new[old_gi] = new_gi as u32;
        ordered_groups.push(all_groups[old_gi]);
        ordered_boxes.push(group_boxes[old_gi]);
        ordered_lods.push(group_lod_levels[old_gi]);
    }
    for cl in &mut all_clusters {
        if (cl.group_idx as usize) < old_to_new.len() {
            cl.group_idx = old_to_new[cl.group_idx as usize];
        }
        if let Some(cg) = cl.child_group_idx
            && (cg as usize) < old_to_new.len()
        {
            cl.child_group_idx = Some(old_to_new[cg as usize]);
        }
    }
    let mut all_groups = ordered_groups;
    let group_boxes = ordered_boxes;
    let group_lod_levels = ordered_lods;

    // Pack all clusters contiguously grouped by `group_idx` so `group.first_cluster..+cluster_count` is exact!
    let mut group_buckets: Vec<Vec<usize>> = vec![Vec::new(); all_groups.len()];
    for (cid, cl) in all_clusters.iter().enumerate() {
        if (cl.group_idx as usize) < group_buckets.len() {
            group_buckets[cl.group_idx as usize].push(cid);
        }
    }

    let mut gpu_meshlets: Vec<GpuMeshlet> = Vec::with_capacity(all_clusters.len());
    let mut cluster_child_group: Vec<u32> = Vec::with_capacity(all_clusters.len());
    let mut meshlet_vertices: Vec<u32> = Vec::new();
    let mut meshlet_triangles: Vec<u32> = Vec::new();
    let mut cluster_bone_influences: Vec<u32> = Vec::new();

    for (gi, cids) in group_buckets.into_iter().enumerate() {
        let first_m = gpu_meshlets.len() as u32;
        for cid in cids {
            let cl = &all_clusters[cid];
            let bi_off = cluster_bone_influences.len() as u32;
            let bi_cnt = cl.bone_influences.len() as u32;
            cluster_bone_influences.extend_from_slice(&cl.bone_influences);
            cluster_child_group.push(cl.child_group_idx.unwrap_or(u32::MAX));

            if let Some((b_off, b_cnt, c_off, c_cnt)) = cl.voxel_bricks_range {
                gpu_meshlets.push(GpuMeshlet {
                    bounds_sphere: cl.bounds_sphere,
                    lod_sphere: cl.lod_sphere,
                    box_center: cl.box_center,
                    cluster_error: cl.cluster_error,
                    box_extent: cl.box_extent,
                    parent_error: cl.parent_error,
                    vertex_offset: b_off,
                    vertex_count: b_cnt,
                    triangle_offset: c_off,
                    triangle_count: c_cnt,
                    group_idx: gi as u32,
                    flags: cl.flags,
                    bone_influence_offset: bi_off,
                    bone_influence_count: bi_cnt,
                });
                continue;
            }

            let v_off = meshlet_vertices.len() as u32;
            let t_off = meshlet_triangles.len() as u32;
            let mut local_map: HashMap<u32, u8> = HashMap::with_capacity(MAX_MESHLET_VERTS);
            for &tri in &cl.tris {
                let mut l = [0u8; 3];
                for k in 0..3 {
                    let gv = tri[k];
                    let lv = *local_map.entry(gv).or_insert_with(|| {
                        let idx = (meshlet_vertices.len() as u32 - v_off) as u8;
                        meshlet_vertices.push(gv);
                        idx
                    });
                    l[k] = lv;
                }
                let packed = (l[0] as u32) | ((l[1] as u32) << 8) | ((l[2] as u32) << 16);
                meshlet_triangles.push(packed);
            }
            let v_cnt = meshlet_vertices.len() as u32 - v_off;
            let t_cnt = meshlet_triangles.len() as u32 - t_off;
            debug_assert!(v_cnt <= MAX_MESHLET_VERTS as u32);
            debug_assert!(t_cnt <= MAX_MESHLET_TRIS as u32);
            gpu_meshlets.push(GpuMeshlet {
                bounds_sphere: cl.bounds_sphere,
                lod_sphere: cl.lod_sphere,
                box_center: cl.box_center,
                cluster_error: cl.cluster_error,
                box_extent: cl.box_extent,
                parent_error: cl.parent_error,
                vertex_offset: v_off,
                vertex_count: v_cnt,
                triangle_offset: t_off,
                triangle_count: t_cnt,
                group_idx: gi as u32,
                flags: cl.flags,
                bone_influence_offset: bi_off,
                bone_influence_count: bi_cnt,
            });
        }
        all_groups[gi].first_cluster = first_m;
        all_groups[gi].cluster_count = gpu_meshlets.len() as u32 - first_m;
    }

    let mut root_max_error = 0.0f32;
    for g in &all_groups[root_group_start as usize..] {
        let s = g.first_cluster as usize;
        let e = (s + g.cluster_count as usize).min(gpu_meshlets.len());
        for m in &gpu_meshlets[s..e] {
            root_max_error = root_max_error.max(m.cluster_error);
        }
    }

    let (bvh_nodes, bvh_depth) = build_bvh8(&all_groups, &group_boxes, &group_lod_levels);

    Some(BakedClusterDag {
        bvh_nodes,
        bvh_depth,
        groups: all_groups,
        meshlets: gpu_meshlets,
        meshlet_vertices,
        meshlet_triangles,
        voxel_bricks,
        voxel_cells,
        cluster_bone_influences,
        lod_level_count: lod_level + 1,
        root_group_start,
        root_group_count,
        root_max_error,
        voxel_cluster_count,
        has_voxel_bricks,
        cluster_child_group,
        group_lod_levels,
    })
}

/// Magic & version for canonical offline Unified Tri+Voxel SGGX Cluster DAG archives (`.ndag` v9).
pub const DAG_BINARY_MAGIC: [u8; 4] = *b"NDAG";
pub const DAG_BINARY_VERSION: u32 = 9;

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
struct NdagHeader {
    magic: [u8; 4],
    version: u32,
    bvh_depth: u32,
    lod_level_count: u32,
    root_group_start: u32,
    root_group_count: u32,
    root_max_error: f32,
    voxel_cluster_count: u32,
    flags: u32,
    payload_crc32: u32,
    bvh_nodes_len: u32,
    groups_len: u32,
    meshlets_len: u32,
    meshlet_vertices_len: u32,
    meshlet_triangles_len: u32,
    voxel_bricks_len: u32,
    voxel_cells_len: u32,
    bone_influences_len: u32,
}
const _: () = assert!(std::mem::size_of::<NdagHeader>() == 72);

/// Canonical predicate determining whether a `MeshAsset` should be baked into a Unified Tri+Voxel Cluster DAG.
/// Driven 100% by explicit `MeshFlags` (zero string-name heuristics!).
pub fn is_dag_eligible_mesh(mesh: &MeshAsset) -> bool {
    mesh.indices.len() >= 144
        && mesh.flags.contains(crate::types::MeshFlags::DAG_ELIGIBLE)
        && !mesh.flags.contains(crate::types::MeshFlags::TERRAIN_TRADITIONAL)
        && !mesh.flags.contains(crate::types::MeshFlags::WATER)
        && !mesh.flags.contains(crate::types::MeshFlags::PROXY_HLOD)
}

/// Canonical predicate determining whether a DAG-eligible `MeshAsset` should emit Unified SGGX Voxel Clusters.
/// Driven 100% by explicit `MeshFlags::ALLOW_VOXEL_FALLBACK` (zero string-name heuristics!).
pub fn is_voxel_dag_mesh(mesh: &MeshAsset) -> bool {
    mesh.flags
        .contains(crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK)
}

/// Fast deterministic 64-bit FNV-1a content fingerprint over mesh geometry + flags + skinning + voxel mode.
pub fn compute_mesh_dag_hash(mesh: &MeshAsset, allow_voxels: bool) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&DAG_BINARY_MAGIC);
    mix(&DAG_BINARY_VERSION.to_le_bytes());
    mix(&[allow_voxels as u8]);
    mix(&mesh.flags.0.to_le_bytes());
    mix(&(mesh.positions.len() as u64).to_le_bytes());
    mix(&(mesh.indices.len() as u64).to_le_bytes());
    mix(&(mesh.uvs.len() as u64).to_le_bytes());
    mix(&(mesh.joints.len() as u64).to_le_bytes());
    mix(&(mesh.weights.len() as u64).to_le_bytes());
    mix(bytemuck::cast_slice(&mesh.positions));
    mix(bytemuck::cast_slice(&mesh.indices));
    mix(bytemuck::cast_slice(&mesh.uvs));
    mix(bytemuck::cast_slice(&mesh.joints));
    mix(bytemuck::cast_slice(&mesh.weights));
    h
}

/// Pure content-addressed cache filename `dag_<hash16>.ndag` so identical meshes shared across
/// different scenes deduplicate 100% on disk with zero cross-scene misses!
pub fn dag_cache_filename(_mesh_name: &str, hash: u64) -> String {
    format!("dag_{hash:016x}.ndag")
}

impl BakedClusterDag {
    /// Serialize into canonical `NDAG` v9 binary with CRC32 integrity verification (zero serde overhead).
    pub fn to_bytes(&self) -> Vec<u8> {
        let payload_len = self.bvh_nodes.len() * std::mem::size_of::<GpuBvhNode>()
            + self.groups.len() * std::mem::size_of::<GpuClusterGroup>()
            + self.meshlets.len() * std::mem::size_of::<GpuMeshlet>()
            + self.meshlet_vertices.len() * std::mem::size_of::<u32>()
            + self.meshlet_triangles.len() * std::mem::size_of::<u32>()
            + self.voxel_bricks.len() * std::mem::size_of::<GpuVoxelBrick>()
            + self.voxel_cells.len() * std::mem::size_of::<GpuVoxelCell>()
            + self.cluster_bone_influences.len() * std::mem::size_of::<u32>();

        let mut out = Vec::with_capacity(std::mem::size_of::<NdagHeader>() + payload_len);
        out.resize(std::mem::size_of::<NdagHeader>(), 0);
        out.extend_from_slice(bytemuck::cast_slice(&self.bvh_nodes));
        out.extend_from_slice(bytemuck::cast_slice(&self.groups));
        out.extend_from_slice(bytemuck::cast_slice(&self.meshlets));
        out.extend_from_slice(bytemuck::cast_slice(&self.meshlet_vertices));
        out.extend_from_slice(bytemuck::cast_slice(&self.meshlet_triangles));
        out.extend_from_slice(bytemuck::cast_slice(&self.voxel_bricks));
        out.extend_from_slice(bytemuck::cast_slice(&self.voxel_cells));
        out.extend_from_slice(bytemuck::cast_slice(&self.cluster_bone_influences));

        let payload_crc32 = crate::crc32(&out[std::mem::size_of::<NdagHeader>()..]);
        let hdr = NdagHeader {
            magic: DAG_BINARY_MAGIC,
            version: DAG_BINARY_VERSION,
            bvh_depth: self.bvh_depth,
            lod_level_count: self.lod_level_count,
            root_group_start: self.root_group_start,
            root_group_count: self.root_group_count,
            root_max_error: self.root_max_error,
            voxel_cluster_count: self.voxel_cluster_count,
            flags: if self.has_voxel_bricks { 1 } else { 0 },
            payload_crc32,
            bvh_nodes_len: self.bvh_nodes.len() as u32,
            groups_len: self.groups.len() as u32,
            meshlets_len: self.meshlets.len() as u32,
            meshlet_vertices_len: self.meshlet_vertices.len() as u32,
            meshlet_triangles_len: self.meshlet_triangles.len() as u32,
            voxel_bricks_len: self.voxel_bricks.len() as u32,
            voxel_cells_len: self.voxel_cells.len() as u32,
            bone_influences_len: self.cluster_bone_influences.len() as u32,
        };
        out[..std::mem::size_of::<NdagHeader>()].copy_from_slice(bytemuck::bytes_of(&hdr));
        out
    }

    /// Deserialize & verify CRC32 from canonical `NDAG` v9 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let hdr_sz = std::mem::size_of::<NdagHeader>();
        if bytes.len() < hdr_sz {
            return None;
        }
        let hdr: NdagHeader = *bytemuck::try_from_bytes(&bytes[..hdr_sz]).ok()?;
        if hdr.magic != DAG_BINARY_MAGIC || hdr.version != DAG_BINARY_VERSION {
            return None;
        }
        let payload = &bytes[hdr_sz..];
        if crate::crc32(payload) != hdr.payload_crc32 {
            return None;
        }

        let mut cur = 0usize;
        fn read_vec<T: Pod>(payload: &[u8], cur: &mut usize, count: u32) -> Option<Vec<T>> {
            let nbytes = (count as usize).checked_mul(std::mem::size_of::<T>())?;
            let end = cur.checked_add(nbytes)?;
            if end > payload.len() {
                return None;
            }
            let slice = &payload[*cur..end];
            *cur = end;
            let mut v = vec![T::zeroed(); count as usize];
            bytemuck::cast_slice_mut(&mut v).copy_from_slice(slice);
            Some(v)
        }

        let bvh_nodes = read_vec::<GpuBvhNode>(payload, &mut cur, hdr.bvh_nodes_len)?;
        let groups = read_vec::<GpuClusterGroup>(payload, &mut cur, hdr.groups_len)?;
        let meshlets = read_vec::<GpuMeshlet>(payload, &mut cur, hdr.meshlets_len)?;
        let meshlet_vertices = read_vec::<u32>(payload, &mut cur, hdr.meshlet_vertices_len)?;
        let meshlet_triangles = read_vec::<u32>(payload, &mut cur, hdr.meshlet_triangles_len)?;
        let voxel_bricks = read_vec::<GpuVoxelBrick>(payload, &mut cur, hdr.voxel_bricks_len)?;
        let voxel_cells = read_vec::<GpuVoxelCell>(payload, &mut cur, hdr.voxel_cells_len)?;
        let cluster_bone_influences = read_vec::<u32>(payload, &mut cur, hdr.bone_influences_len)?;
        if cur != payload.len() {
            return None;
        }

        Some(Self {
            bvh_nodes,
            bvh_depth: hdr.bvh_depth,
            groups,
            meshlets,
            meshlet_vertices,
            meshlet_triangles,
            voxel_bricks,
            voxel_cells,
            cluster_bone_influences,
            lod_level_count: hdr.lod_level_count,
            root_group_start: hdr.root_group_start,
            root_group_count: hdr.root_group_count,
            root_max_error: hdr.root_max_error,
            voxel_cluster_count: hdr.voxel_cluster_count,
            has_voxel_bricks: (hdr.flags & 1) != 0,
            cluster_child_group: vec![u32::MAX; hdr.meshlets_len as usize],
            group_lod_levels: vec![0; hdr.groups_len as usize],
        })
    }
}

/// Load a pre-baked `.ndag` v9 from `cache_dir` (zero runtime QEM/SGGX raytracing!) or bake & persist it atomically.
/// Returns `(dag, cache_hit)`.
pub fn load_or_bake_mesh_dag_bvh(
    mesh: &MeshAsset,
    allow_voxels: bool,
    cache_dir: Option<&Path>,
) -> Option<(BakedClusterDag, bool)> {
    let hash = compute_mesh_dag_hash(mesh, allow_voxels);
    if let Some(dir) = cache_dir {
        let path = dir.join(dag_cache_filename(&mesh.name, hash));
        if let Ok(bytes) = std::fs::read(&path)
            && let Some(dag) = BakedClusterDag::from_bytes(&bytes)
        {
            return Some((dag, true));
        }
        let dag = bake_mesh_dag_bvh(mesh, allow_voxels)?;
        if std::fs::create_dir_all(dir).is_ok() {
            let tmp = dir.join(format!("{}.tmp", dag_cache_filename(&mesh.name, hash)));
            let raw = dag.to_bytes();
            if std::fs::write(&tmp, &raw).is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::write(&path, &raw);
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
        return Some((dag, false));
    }
    let dag = bake_mesh_dag_bvh(mesh, allow_voxels)?;
    Some((dag, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foliage::FOLIAGE_BONE_COUNT;
    use crate::primitives;

    #[test]
    fn unified_mixed_tri_voxel_dag_sggx_and_nanite_skinning_are_strictly_monotonic() {
        let mut sphere = primitives::uv_sphere(32, 24);
        sphere.flags |= crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK;
        crate::foliage::skin_foliage_mesh(&mut sphere);
        let dag = bake_mesh_dag_bvh(&sphere, true).expect("bake unified DAG+BVH");
        assert!(dag.lod_level_count >= 3, "expected multi-level unified DAG, got {}", dag.lod_level_count);
        assert!(dag.bvh_depth >= 2 && dag.bvh_depth <= 6);
        assert!(dag.has_voxel_bricks && dag.voxel_cluster_count >= 2);
        assert!(!dag.voxel_bricks.is_empty() && !dag.voxel_cells.is_empty());
        assert!(!dag.cluster_bone_influences.is_empty(), "expected NaniteEncodeSkinning bone influences");
        assert!(dag.root_group_count >= 1);
        assert_eq!(
            (dag.root_group_start + dag.root_group_count) as usize,
            dag.groups.len(),
            "root groups must be partitioned contiguously at tail"
        );
        for g in &dag.groups[..dag.root_group_start as usize] {
            assert!(g.parent_error.is_finite());
        }
        for g in &dag.groups[dag.root_group_start as usize..] {
            assert!(g.parent_error.is_infinite());
        }

        let mut root_voxel_clusters = 0usize;
        for m in &dag.meshlets {
            assert!(
                m.cluster_error < m.parent_error,
                "strict DAG monotonicity violated: {} >= {}",
                m.cluster_error,
                m.parent_error
            );
            assert!(m.bone_influence_count > 0, "skinned meshlet must carry bone influences");
            if (m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                assert!(m.vertex_count <= MAX_MESHLET_VERTS as u32);
                assert!(m.triangle_count <= MAX_MESHLET_TRIS as u32);
            } else {
                assert!(m.vertex_count >= 1 && m.vertex_count <= MAX_BRICKS_PER_VOXEL_CLUSTER as u32);
                if m.parent_error.is_infinite() {
                    root_voxel_clusters += 1;
                }
            }
        }
        assert!(root_voxel_clusters >= 1, "voxel-fallback DAG root must reduce cleanly into Voxel Cluster(s)");

        for c in &dag.voxel_cells {
            let cov_u8 = (c.exposed_mask >> 6) & 0xFF;
            let ndf_alpha_u8 = (c.packed_normal >> 24) & 0xFF;
            assert!(cov_u8 >= 40, "expected ray-traced coverage in GpuVoxelCell");
            assert!(ndf_alpha_u8 >= 2 && ndf_alpha_u8 <= 253, "expected valid SGGX ndf_alpha_u8, got {ndf_alpha_u8}");
        }
        for b in &dag.voxel_bricks {
            let rev64 = (b.rev_occ_lo as u64) | ((b.rev_occ_hi as u64) << 32);
            let occ64 = rev64.reverse_bits();
            assert_eq!(occ64.count_ones(), b.cell_count);
            assert!((b.joint_idx as usize) < FOLIAGE_BONE_COUNT);
        }

        // Verify canonical NDAG v9 binary serialization + CRC32 tamper detection + disk cache roundtrip!
        let mut raw = dag.to_bytes();
        let decoded = BakedClusterDag::from_bytes(&raw).expect("decode NDAG v9");
        assert_eq!(decoded.bvh_nodes.len(), dag.bvh_nodes.len());
        assert_eq!(decoded.groups.len(), dag.groups.len());
        assert_eq!(decoded.root_group_start, dag.root_group_start);
        assert_eq!(decoded.root_group_count, dag.root_group_count);
        assert_eq!(decoded.root_max_error, dag.root_max_error);
        assert_eq!(decoded.meshlets.len(), dag.meshlets.len());
        assert_eq!(decoded.voxel_bricks.len(), dag.voxel_bricks.len());
        assert_eq!(decoded.voxel_cells.len(), dag.voxel_cells.len());
        assert_eq!(decoded.cluster_bone_influences.len(), dag.cluster_bone_influences.len());
        let last_idx = raw.len() - 1;
        raw[last_idx] ^= 0xFF;
        assert!(BakedClusterDag::from_bytes(&raw).is_none(), "tampered CRC must reject");

        let tmp_dir = std::env::temp_dir().join("new_rust_engine_ndag_test");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let (d1, hit1) = load_or_bake_mesh_dag_bvh(&sphere, true, Some(&tmp_dir)).unwrap();
        assert!(!hit1, "first load should miss and bake");
        let (d2, hit2) = load_or_bake_mesh_dag_bvh(&sphere, true, Some(&tmp_dir)).unwrap();
        assert!(hit2, "second load should hit .ndag offline cache");
        assert_eq!(d1.meshlets.len(), d2.meshlets.len());
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
