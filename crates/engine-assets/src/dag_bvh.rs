//! Offline geometry DAG. Meshlets share a simplification cut, visibility bounds
//! and residency dependencies. The BVH indexes cuts, not individual triangles.
//! Optional sparse bricks compete with a triangle reduction of the same group.

mod hierarchy;
mod limits;
mod partition;
mod projection;
mod qem;
mod quality;
mod ray_grid;
mod reduction;
mod surface;
#[cfg(test)]
mod tests;
mod voxelize;

use crate::types::MeshAsset;
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use hierarchy::build_bvh8;
pub use limits::{MAX_BVH_FANOUT, MAX_MESHLET_TRIS, MAX_MESHLET_VERTS};
use partition::{build_meshlets_from_tris, group_tri_clusters};
use qem::simplification_vertices;
pub use qem::{SIMPLIFICATION_REVISION, simplify_static_mesh};
use ray_grid::MeshRayGrid;
use std::collections::{HashMap, HashSet};
use voxelize::{
    DagVoxel, compute_voxel_cluster_bone_influences, pack_voxels_into_clusters,
    voxelize_group_child_voxels_sggx, voxelize_group_triangles_sggx,
};

pub const MAX_CLUSTER_BONE_INFLUENCES: usize = 12;
pub const MAX_BRICKS_PER_VOXEL_CLUSTER: usize = 16;
pub(crate) const MAX_VOXEL_GROUP: usize = 4;
pub(crate) const MAX_VOXEL_CELLS: usize = 128;

/// Skin palettes need a separate stream and benefit from locality.
pub(crate) const fn triangle_group_limit(has_skin: bool) -> usize {
    if has_skin { 8 } else { 16 }
}

pub const MESHLET_FLAG_VOXEL_BRICKS: u32 = 1 << 0;

/// 64-byte (exact 1× L2 cache line) GPU 8-way BVH Node (`shaders/common.slang::GpuBvhNode`)
/// with exact local AABB + 32-bit `bone_mask` for official UE `SkinClusterBounds` node culling!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuBvhNode {
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub max_error: f32,
    pub box_extent: [f32; 3],
    /// Bitmask of skeletal bone indices (`0..31`) influencing descendants (0 = unskinned or >31 bones).
    pub bone_mask: u32,
    pub first_child_or_group: u32,
    /// Low 16 bits: `child_count` (`0..=8`), High 16 bits: BVH `level`.
    pub child_count_and_level: u32,
    /// Each byte stores lane starts, valid lanes, expanded children and interior children.
    pub frontier: u32,
    /// Precomputed `length(box_extent)` paired with `box_center` to form exact `bounds_sphere`.
    pub sphere_radius: f32,
}
const _: () = assert!(std::mem::size_of::<GpuBvhNode>() == 64);

impl GpuBvhNode {
    #[inline]
    pub const fn pack_child_count_and_level(child_count: u32, level: u32) -> u32 {
        (child_count & 0xFFFF) | ((level & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn child_count(self) -> u32 {
        self.child_count_and_level & 0xFFFF
    }

    #[inline]
    pub const fn level(self) -> u32 {
        self.child_count_and_level >> 16
    }

    #[inline]
    pub const fn bounds_sphere(self) -> [f32; 4] {
        [
            self.box_center[0],
            self.box_center[1],
            self.box_center[2],
            self.sphere_radius,
        ]
    }
}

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

/// Intermediate unpaged CPU cluster descriptor produced by `bake_mesh_dag_bvh` before
/// `dag_paging::pack_dag_into_pages` compacts page-local offsets into 64-byte `GpuMeshlet`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct BakedMeshlet {
    pub bounds_sphere: [f32; 4],
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub cluster_error: f32,
    pub box_extent: [f32; 3],
    pub parent_error: f32,
    /// Triangle mode: offset in `meshlet_vertices[]` | Voxel mode: offset in `voxel_bricks[]`.
    pub vertex_offset: u32,
    /// Triangle mode: unique vertex count (`1..=MAX_MESHLET_VERTS`) | Voxel mode: brick count (`1..=16`).
    pub vertex_count: u32,
    /// Triangle mode: offset in `meshlet_triangles[]` | Voxel mode: base cell offset.
    pub triangle_offset: u32,
    /// Triangle mode: triangle count (`1..=MAX_MESHLET_TRIS`) | Voxel mode: total occupied voxel cells.
    pub triangle_count: u32,
    pub group_idx: u32,
    pub flags: u32,
    /// Offset into `cluster_bone_influences[]` (`packed = (bone_idx << 8) | weight_u8`).
    pub bone_influence_offset: u32,
    /// Number of influencing bones for GPU `SkinClusterBounds` & `SampleVoxelPerClusterSkinningTransform`.
    pub bone_influence_count: u32,
}

/// 64-byte (exact 1× L2 cache line) GPU Unified Nanite Cluster (`shaders/common.slang::GpuMeshlet`) —
/// represents EITHER a Triangle Meshlet (`flags & MESHLET_FLAG_VOXEL_BRICKS == 0`) OR a Voxel Brick
/// Cluster (`flags & MESHLET_FLAG_VOXEL_BRICKS != 0`) inside a 64 KiB Root / 128 KiB Streaming page!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuMeshlet {
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub cluster_error: f32,
    pub box_extent: [f32; 3],
    /// Exact tight bounding-sphere radius paired with `box_center` (`bounds_sphere = float4(box_center, sphere_radius)`).
    pub sphere_radius: f32,
    /// `[0..16]` page-local `vertex_offset` / `brick_offset` (`u16`),
    /// `[16..24]` `vertex_count` / `brick_count` (`u8`, `<= 128`),
    /// `[24..32]` `bone_influence_count` (`u8`, `<= 12`).
    pub vertex_off_and_cnt: u32,
    /// `[0..16]` page-local `triangle_offset` / `cell_base` (`u16`),
    /// `[16..32]` `triangle_count` / `cell_count` (`u16`).
    pub tri_off_and_cnt: u32,
    /// `[0..16]` page-local `bone_influence_offset` (`u16`),
    /// `[16]` `root_cut` bit (`1` iff `parent_error >= 1e15`), `[17..32]` reserved.
    pub bone_off_and_meta: u32,
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GpuMeshlet>() == 64);

impl GpuMeshlet {
    #[inline]
    pub const fn pack_vertex_off_and_cnt(
        vertex_offset: u32,
        vertex_count: u32,
        bone_influence_count: u32,
    ) -> u32 {
        debug_assert!(vertex_offset <= 0xFFFF);
        debug_assert!(vertex_count <= 0xFF);
        debug_assert!(bone_influence_count <= 0xFF);
        (vertex_offset & 0xFFFF)
            | ((vertex_count & 0xFF) << 16)
            | ((bone_influence_count & 0xFF) << 24)
    }

    #[inline]
    pub const fn pack_tri_off_and_cnt(triangle_offset: u32, triangle_count: u32) -> u32 {
        debug_assert!(triangle_offset <= 0xFFFF);
        debug_assert!(triangle_count <= 0xFFFF);
        (triangle_offset & 0xFFFF) | ((triangle_count & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn pack_bone_off_and_meta(bone_influence_offset: u32, is_root_cut: bool) -> u32 {
        debug_assert!(bone_influence_offset <= 0xFFFF);
        (bone_influence_offset & 0xFFFF) | ((is_root_cut as u32) << 16)
    }

    #[inline]
    pub const fn vertex_offset(self) -> u32 {
        self.vertex_off_and_cnt & 0xFFFF
    }

    #[inline]
    pub const fn vertex_count(self) -> u32 {
        (self.vertex_off_and_cnt >> 16) & 0xFF
    }

    #[inline]
    pub const fn bone_influence_count(self) -> u32 {
        self.vertex_off_and_cnt >> 24
    }

    #[inline]
    pub const fn triangle_offset(self) -> u32 {
        self.tri_off_and_cnt & 0xFFFF
    }

    #[inline]
    pub const fn triangle_count(self) -> u32 {
        self.tri_off_and_cnt >> 16
    }

    #[inline]
    pub const fn bone_influence_offset(self) -> u32 {
        self.bone_off_and_meta & 0xFFFF
    }

    #[inline]
    pub const fn is_root_cut(self) -> bool {
        ((self.bone_off_and_meta >> 16) & 1) != 0
    }
}

/// 32-byte (exact 1/2 L2 cache line) Official UE Sparse `4×4×4` 64-Bit Voxel Brick
/// (`shaders/common.slang::GpuVoxelBrick`): stores bit-reversed 64-bit `ReverseBrickBits` for
/// 1-shift DDA hit testing + packed `bounds_packed`, `joint_idx`, and `cell_count`!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelBrick {
    /// `xyz`: tight brick local-space min corner (`BrickMin * VoxelSize`), `w`: `VoxelSize` (m).
    pub origin_size: [f32; 4],
    /// Low 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.x` -> `int64(rev64 << idx) < 0`!).
    pub rev_occ_lo: u32,
    /// High 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.y`).
    pub rev_occ_hi: u32,
    /// `[0..12]` tight occupied sub-box `lo_x|lo_y<<2|lo_z<<4|hi_x<<6|hi_y<<8|hi_z<<10`,
    /// `[12..20]` dominant skeletal `joint_idx` (`0..255`),
    /// `[20..27]` occupied `cell_count` (`1..=64`).
    pub bounds_and_meta: u32,
    /// Start index in `GpuVoxelCell[]` (ordered by set-bit rank `0..popcount-1`).
    pub cell_offset: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelBrick>() == 32);

impl GpuVoxelBrick {
    #[inline]
    pub const fn pack_bounds_and_meta(bounds_packed: u32, joint_idx: u32, cell_count: u32) -> u32 {
        (bounds_packed & 0xFFF) | ((joint_idx & 0xFF) << 12) | ((cell_count & 0x7F) << 20)
    }

    #[inline]
    pub const fn bounds_packed(self) -> u32 {
        self.bounds_and_meta & 0xFFF
    }

    #[inline]
    pub const fn joint_idx(self) -> u32 {
        (self.bounds_and_meta >> 12) & 0xFF
    }

    #[inline]
    pub const fn cell_count(self) -> u32 {
        (self.bounds_and_meta >> 20) & 0x7F
    }
}

/// 24-byte compact occupied cell record inside a `GpuVoxelBrick` (`shaders/common.slang::GpuVoxelCell`).
/// Carries the FULL fitted `TSGGX` Normal Distribution (`AvgNormal` + `ndf_alpha` in `packed_normal`)
/// plus ray coverage, material AO, class and quantized UV.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelCell {
    /// A zero or unmatched tag re-evaluates the live material at a sampled UV.
    pub material: u32,
    /// RGB in square-root space and perceptual roughness, each unorm8.
    pub color_rough: u32,
    /// Linear radiance before display, RGB9E5.
    pub emission: u32,
    /// Palette AO, class, metallic and tangent slope variance (unorm8).
    pub properties: u32,
    /// Bits `0..23`: `snorm8x3` fitted SGGX axis `AvgNormal`, Bits `24..31`: `unorm8` SGGX `ndf_alpha` (`Color.A`)!
    pub packed_normal: u32,
    /// Bits `0..5`: 6-face exposure, `6..13`: `unorm8` coverage, `14..22`: `uv.x` q9, `23..31`: `uv.y` q9.
    pub exposed_mask: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelCell>() == 24);

/// Offline cut decisions, saturated per mesh. No GPU-visible layout change.
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct CutStats {
    pub triangles: u16,
    pub voxels: u16,
    pub voxel_rejections: u16,
    pub retained: u16,
}

/// Complete baked Unified Mixed Tri+Voxel Cluster DAG + 8-Way BVH + `TSGGX` Bricks + Bone Influences
/// (intermediate builder output consumed by `dag_paging::pack_dag_into_pages` for `NDAG` v13!).
#[derive(Clone, Debug)]
pub struct BakedClusterDag {
    pub cuts: CutStats,
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub bvh_depth: u32,
    pub groups: Vec<GpuClusterGroup>,
    pub meshlets: Vec<BakedMeshlet>,
    /// Meshlet-local references into the authored stream followed by the
    /// generated parent stream. The source mesh never changes.
    pub meshlet_vertices: Vec<u32>,
    pub generated_vertices: Vec<crate::types::GpuVertex>,
    pub generated_skins: Vec<crate::types::GpuSkinVertex>,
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
pub(crate) fn morton3d(p: Vec3, bmin: Vec3, inv_ext: Vec3) -> u32 {
    let q = ((p - bmin) * inv_ext).clamp(Vec3::ZERO, Vec3::ONE) * 1023.0;
    expand_bits_10(q.x as u32)
        | (expand_bits_10(q.y as u32) << 1)
        | (expand_bits_10(q.z as u32) << 2)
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
    // Rounding the center (especially far from the origin) must not
    // shrink a parent's LOD sphere through either child.
    let radius = r.max(c.distance(ca) + a[3]).max(c.distance(cb) + b[3]);
    [c.x, c.y, c.z, radius]
}

#[inline]
fn merge_aabb(a: ([f32; 3], [f32; 3]), b: ([f32; 3], [f32; 3])) -> ([f32; 3], [f32; 3]) {
    let a_min = Vec3::from_array(a.0) - Vec3::from_array(a.1);
    let a_max = Vec3::from_array(a.0) + Vec3::from_array(a.1);
    let b_min = Vec3::from_array(b.0) - Vec3::from_array(b.1);
    let b_max = Vec3::from_array(b.0) + Vec3::from_array(b.1);
    let lo = a_min.min(b_min);
    let hi = a_max.max(b_max);
    let center = (lo + hi) * 0.5;
    (center.to_array(), (hi - center).max(center - lo).to_array())
}

// Points are degenerate boxes. A voxel brick contributes every occupied
// corner, including mixed signs relative to the common cluster center.
fn cluster_bounds(
    boxes: impl Iterator<Item = (Vec3, Vec3)> + Clone,
) -> ([f32; 4], [f32; 3], [f32; 3]) {
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    for (lo, hi) in boxes.clone() {
        bmin = bmin.min(lo);
        bmax = bmax.max(hi);
    }
    if bmin.x > bmax.x {
        return ([0., 0., 0., 0.01], [0.; 3], [0.01; 3]);
    }
    let c = (bmin + bmax) * 0.5;
    let ext = (bmax - c).max(c - bmin).max(Vec3::splat(0.005));
    let mut r2 = 0.0f32;
    for (lo, hi) in boxes {
        let far = (hi - c).max(c - lo);
        r2 = r2.max(far.length_squared());
    }
    (
        [c.x, c.y, c.z, r2.sqrt().max(0.01)],
        c.to_array(),
        ext.to_array(),
    )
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

/// Assign equal votes a stable order before truncation, quantization and page checksums.
fn rank_influences(pairs: &mut [(u32, f32)]) {
    pairs.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
}

/// Keep nonzero influence entries for the cluster bounds pass. Each triangle weight
/// is rounded independently, unlike the four normalized weights for voxel skinning.
fn compute_tri_cluster_bone_influences(mesh: &MeshAsset, tris: &[[u32; 3]]) -> (Vec<u32>, u32) {
    if !mesh.has_skin_stream() {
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
    rank_influences(&mut pairs);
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

type BoundedTriangles = (Vec<[u32; 3]>, [f32; 4], [f32; 3], [f32; 3]);

/// Triangle groups use shared edges. Volumetric clusters have no shared
/// indices, so their groups use spatial proximity.
fn partition_clusters_into_groups(
    clusters: &[TempCluster],
    welded: &[u32],
    indices_slice: &[usize],
    triangle_limit: usize,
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
        groups.extend(group_tri_clusters(
            clusters,
            &tri_ids,
            welded,
            triangle_limit,
        ));
    }
    if !vox_ids.is_empty() {
        groups.extend(group_spatial_clusters(clusters, &vox_ids));
    }
    groups
}

fn group_spatial_clusters(clusters: &[TempCluster], ids: &[usize]) -> Vec<Vec<usize>> {
    if ids.len() <= MAX_VOXEL_GROUP {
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
        while grp.len() < MAX_VOXEL_GROUP {
            let best = (0..n).filter(|&i| !used[i]).min_by(|&a, &b| {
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

/// Build nested cuts, cluster geometry and a BVH8 over the resulting groups.
/// Voxel candidates use the original surface for alpha, coverage and shading.
pub fn bake_mesh_dag_bvh(mesh: &MeshAsset, allow_voxels: bool) -> Option<BakedClusterDag> {
    let tri_total = mesh.indices.len() / 3;
    if tri_total == 0 || mesh.positions.is_empty() {
        return None;
    }

    let mut lod0_tris = Vec::with_capacity(tri_total);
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

    // All voxel levels sample the same source triangles.
    let foliage_ray_grid = if allow_voxels && tri_total >= 48 {
        Some(MeshRayGrid::build(mesh, &lod0_tris))
    } else {
        None
    };

    let triangle_limit = triangle_group_limit(mesh.has_skin_stream());
    let mut all_clusters: Vec<TempCluster> = Vec::new();
    let mut all_groups: Vec<GpuClusterGroup> = Vec::new();
    let mut group_boxes: Vec<([f32; 3], [f32; 3], u32)> = Vec::new();
    let mut group_lod_levels: Vec<u32> = Vec::new();
    let mut voxel_bricks: Vec<GpuVoxelBrick> = Vec::new();
    let mut voxel_cells: Vec<GpuVoxelCell> = Vec::new();

    // LOD 0 keeps the exact authored vertices, indices and winding.
    let lod0_parts = build_meshlets_from_tris(&mesh.positions, &lod0_tris);
    let surface = mesh.bake_surface.as_deref();
    // Only the offline builder owns the appended vertex range. Do not copy
    // source topology or plant data, and never write back to the shared mesh.
    let authored = mesh.positions.len();
    let mut vertices = MeshAsset {
        name: String::new(),
        bake_surface: None,
        indices: Vec::new(),
        positions: mesh.positions.clone(),
        normals: mesh.normals.clone(),
        uvs: mesh.uvs.clone(),
        weights: mesh.weights.clone(),
        joints: mesh.joints.clone(),
        flags: mesh.flags,
        bounds_center: mesh.bounds_center,
        bounds_radius: mesh.bounds_radius,
    };
    let welded = simplification_vertices(mesh, false);
    let qem_vertex = |v: u32| welded.get(v as usize).copied().unwrap_or(v);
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
    let mut cuts = CutStats::default();

    // Each level can contain triangle and voxel groups. A group whose
    // children cannot be replaced remains part of the root cut.
    loop {
        let grouped = partition_clusters_into_groups(
            &all_clusters,
            &welded,
            &cur_level_cluster_ids,
            triangle_limit,
        );
        // At the normal root budget a triangle group gets one final comparison.
        // Keeping the existing cut is legal even on voxel-enabled meshes.
        let all_are_voxels = cur_level_cluster_ids
            .iter()
            .all(|&cid| all_clusters[cid].is_voxel());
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
                        for v in t {
                            let v = qem_vertex(v);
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
            let group_is_voxel = all_clusters[g_cids[0]].is_voxel();
            debug_assert!(
                g_cids
                    .iter()
                    .all(|&id| all_clusters[id].is_voxel() == group_is_voxel)
            );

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
                    combined_tris.extend(cl.tris.iter().map(|tri| tri.map(qem_vertex)));
                }
            }
            if !g_min_err.is_finite() {
                g_min_err = 0.0;
            }

            let mut parent_err = f32::INFINITY;
            let mut parent_sphere = g_sphere;

            if !is_root_level {
                use reduction::{Group, Parent};
                let mut group = Group {
                    mesh: &vertices,
                    children: g_cids.len(),
                    child_error: g_max_err,
                    stats: &mut cuts,
                };
                let parent = if !group_is_voxel {
                    group.triangles(
                        &combined_tris,
                        &boundary_verts,
                        foliage_ray_grid.as_ref(),
                        cur_level_cluster_ids.len() <= 2,
                    )
                } else if combined_voxels.len() > 8 || g_cids.len() > 1 {
                    // Removed samples seed the next ray grid but do not
                    // contribute to the cut we are replacing.
                    group.cells(
                        &combined_voxels,
                        max_child_vox_size,
                        foliage_ray_grid.as_ref().expect("voxel ray grid"),
                    )
                } else {
                    Parent::Retain
                };
                match parent {
                    Parent::Retain => {}
                    Parent::Triangles(cut, new_err) => {
                        let qem_tris = cut.commit(&mut vertices);
                        cuts.triangles = cuts.triangles.saturating_add(1);
                        made_progress = true;
                        let parent_parts = build_meshlets_from_tris(&vertices.positions, &qem_tris);
                        for &(_, psph, _, _) in &parent_parts {
                            parent_sphere = merge_spheres(parent_sphere, psph);
                        }
                        for (ptris, psph, pbc, pbe) in parent_parts {
                            let (p_bones, p_bmask) =
                                compute_tri_cluster_bone_influences(&vertices, &ptris);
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
                    Parent::Voxels {
                        size: voxel_size,
                        cells: vgrid,
                        extra: extra_vox,
                        error: new_err,
                    } => {
                        let v_parts = pack_voxels_into_clusters(
                            &vgrid,
                            voxel_size,
                            surface.map_or(0, crate::BakeSurface::voxel_tag),
                            &mut voxel_bricks,
                            &mut voxel_cells,
                        );
                        if !v_parts.is_empty() {
                            made_progress = true;
                            cuts.voxels = cuts.voxels.saturating_add(1);
                            has_voxel_bricks = true;
                            for &(_, _, _, _, _, vsph, _, _) in &v_parts {
                                parent_sphere = merge_spheres(parent_sphere, vsph);
                            }
                            let parent_start = all_clusters.len();
                            for (b_off, b_cnt, c_off, c_cnt, cl_vox, vsph, vbc, vbe) in v_parts {
                                let (v_bones, v_bmask) =
                                    compute_voxel_cluster_bone_influences(&cl_vox);
                                let pcid = all_clusters.len();
                                all_clusters.push(TempCluster {
                                    tris: Vec::new(),
                                    voxels: cl_vox,
                                    extra_voxels: Vec::new(),
                                    voxel_size,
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
                            // Retain discarded ray samples once per group for the next reduction.
                            all_clusters[parent_start].extra_voxels = extra_vox;
                            parent_err = new_err;
                        }
                    }
                }
            }
            if !is_root_level && !parent_err.is_finite() {
                cuts.retained = cuts.retained.saturating_add(1);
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

    let mut gpu_meshlets: Vec<BakedMeshlet> = Vec::with_capacity(all_clusters.len());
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
                gpu_meshlets.push(BakedMeshlet {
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
            gpu_meshlets.push(BakedMeshlet {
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
        cuts,
        bvh_nodes,
        bvh_depth,
        groups: all_groups,
        meshlets: gpu_meshlets,
        meshlet_vertices,
        generated_vertices: (authored..vertices.positions.len())
            .map(|i| vertices.packed_vertex(i))
            .collect(),
        generated_skins: if vertices.has_skin_stream() {
            (authored..vertices.positions.len())
                .map(|i| crate::types::pack_skin_vertex(vertices.joints[i], vertices.weights[i]))
                .collect()
        } else {
            Vec::new()
        },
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

/// Magic for canonical offline Unified Tri+Voxel SGGX Cluster DAG archives (`.ndag` v12).
pub const DAG_BINARY_MAGIC: [u8; 4] = *b"NDAG";

/// Canonical predicate determining whether a `MeshAsset` should be baked into a Unified Tri+Voxel Cluster DAG.
/// Driven 100% by explicit `MeshFlags` (zero string-name heuristics!).
/// Small meshes (`>= 1` triangle) pack into shared 64 KiB `RootPage`s, and `PROXY_HLOD` meshes
/// use unified Cluster-LOD rasterization + MegaGeometry CLAS instead of a separate indexed path.
pub fn is_dag_eligible_mesh(mesh: &MeshAsset) -> bool {
    mesh.indices.len() >= 3
        && !mesh.positions.is_empty()
        && mesh.flags.contains(crate::types::MeshFlags::DAG_ELIGIBLE)
        && !mesh
            .flags
            .contains(crate::types::MeshFlags::TERRAIN_TRADITIONAL)
        && !mesh.flags.contains(crate::types::MeshFlags::WATER)
}

/// Canonical predicate determining whether a DAG-eligible `MeshAsset` should emit Unified SGGX Voxel Clusters.
/// Driven 100% by explicit `MeshFlags::ALLOW_VOXEL_FALLBACK` (zero string-name heuristics!).
pub fn is_voxel_dag_mesh(mesh: &MeshAsset) -> bool {
    mesh.flags
        .contains(crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK)
}
