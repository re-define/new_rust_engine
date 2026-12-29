//! Offline geometry DAG. Meshlets share a simplification cut, visibility bounds
//! and residency dependencies. The BVH indexes cuts, not individual triangles.
//! Optional sparse bricks compete with a triangle reduction of the same group.

mod abi;
mod builder;
mod hierarchy;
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
pub use abi::{
    BakedClusterDag, BakedMeshlet, CutStats, GpuBvhNode, GpuClusterGroup, GpuMeshlet,
    GpuVoxelBrick, GpuVoxelCell, MAX_BRICKS_PER_VOXEL_CLUSTER, MAX_CLUSTER_BONE_INFLUENCES,
    MESHLET_FLAG_VOXEL_BRICKS,
};
pub use builder::bake_mesh_dag_bvh;
#[cfg(test)]
use builder::compute_tri_cluster_bone_influences;
use builder::{BoundedTriangles, TempCluster, rank_influences};
pub use engine_gpu_abi::dag_limits::{MAX_BVH_FANOUT, MAX_MESHLET_TRIS, MAX_MESHLET_VERTS};
use glam::Vec3;
#[cfg(test)]
use qem::simplification_vertices;
pub use qem::{SIMPLIFICATION_REVISION, simplify_static_mesh};
use ray_grid::MeshRayGrid;
use voxelize::{DagVoxel, voxelize_group_child_voxels_sggx, voxelize_group_triangles_sggx};

pub(crate) const MAX_VOXEL_GROUP: usize = 4;
pub(crate) const MAX_VOXEL_CELLS: usize = 128;

/// Skin palettes need a separate stream and benefit from locality.
pub(crate) const fn triangle_group_limit(has_skin: bool) -> usize {
    if has_skin { 8 } else { 16 }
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

/// Magic for canonical offline Unified Tri+Voxel SGGX Cluster DAG archives (`.ndag` v13).
pub const DAG_BINARY_MAGIC: [u8; 4] = *b"NDAG";

/// Canonical predicate determining whether a `MeshAsset` should be baked into a Unified Tri+Voxel Cluster DAG.
/// Driven 100% by explicit `MeshFlags` (zero string-name heuristics!).
/// Small meshes (`>= 1` triangle) pack into shared 64 KiB `RootPage`s, and `PROXY_HLOD` meshes
/// use unified Cluster-LOD rasterization + MegaGeometry CLAS instead of a separate indexed path.
pub fn is_dag_eligible_mesh(mesh: &MeshAsset) -> bool {
    mesh.indices.len() >= 3
        && !mesh.positions.is_empty()
        && mesh.flags.contains(crate::types::MeshFlags::DAG_ELIGIBLE)
        && !mesh.flags.contains(crate::types::MeshFlags::WATER)
}

/// Canonical predicate determining whether a DAG-eligible `MeshAsset` should emit Unified SGGX Voxel Clusters.
/// Driven 100% by explicit `MeshFlags::ALLOW_VOXEL_FALLBACK` (zero string-name heuristics!).
pub fn is_voxel_dag_mesh(mesh: &MeshAsset) -> bool {
    mesh.flags
        .contains(crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK)
}
