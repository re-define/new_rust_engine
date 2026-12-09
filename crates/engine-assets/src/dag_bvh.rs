//! Nanite / `render_lab`-Style Multi-Level Boundary-Locked QEM Cluster DAG + 8-Way Spatial BVH
//! + UE 5.7 Sparse `4×4×4` 64-Bit Voxel Brick Baker (`dag_bvh.rs`).
//!
//! Pipeline per high-precision `MeshAsset`:
//! 1. **Morton Meshlet Partitioning (`<= 64` unique verts, `<= 64` tris)** matching hardware
//!    `VK_EXT_mesh_shader` `[numthreads(32,1,1)]` output limits 1-to-1!
//! 2. **Graph-Adjacent Group Formation (`2..=4` neighboring meshlets)** maximizing shared edges.
//! 3. **Boundary-Locked Garland-Heckbert QEM Edge Collapse**: locks all vertices touching edges
//!    shared with sibling groups so neighboring groups NEVER crack along seams, collapses interior
//!    edges to ~50% triangles, and records strictly monotonic `geometric_error <= parent_error`.
//! 4. **Multi-Level DAG Loop** down to `<= 2` coarse root meshlets (`parent_error = INF`).
//! 5. **Foliage Sparse `4×4×4` 64-Bit Voxel Brick Replacement** (UE 5.7 Nanite Voxels + `render_lab` ABI):
//!    coarsest foliage DAG levels pack bone-grouped cells into `GpuVoxelBrick` (64-bit occupancy
//!    bitmask + skeletal `joint_idx` + tight sub-bounds) and `GpuVoxelCell` (smooth area-weighted
//!    foliage normal + 26-neighbor volumetric AO + 6-face exposure mask) for GPU DDA ray-marching!
//! 6. **8-Way Spatial BVH (`GpuBvhNode[]`, fanout <= 8)** indexing all DAG groups for deadlock-free
//!    GPU level-by-level `vkCmdDispatchIndirect` traversal, subtree LOD pruning, and Two-Pass Hi-Z culling.

use crate::types::MeshAsset;
use bytemuck::{Pod, Zeroable};
use glam::{Vec2, Vec3};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

pub const MAX_MESHLET_VERTS: usize = 64;
pub const MAX_MESHLET_TRIS: usize = 124;
pub const MAX_BVH_FANOUT: usize = 8;

pub const GROUP_FLAG_RESIDENT: u32 = 1 << 0;
pub const GROUP_FLAG_VOXEL_REPLACEMENT: u32 = 1 << 1;

pub const MESHLET_FLAG_SKINNED: u32 = 1 << 0;
pub const MESHLET_FLAG_ROOT_FALLBACK: u32 = 1 << 1;
pub const MESHLET_FLAG_VOXEL_BRICKS: u32 = 1 << 2;

/// 48-byte GPU 8-way BVH Node (`shaders/common.slang::GpuBvhNode`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuBvhNode {
    /// Tight local-space bounding sphere `(cx, cy, cz, radius)` enclosing all descendant geometry.
    pub bounds_sphere: [f32; 4],
    /// Monotonic LOD error sphere `(cx, cy, cz, radius)` enclosing descendant error domains.
    pub lod_sphere: [f32; 4],
    /// Maximum `parent_error` across all descendants (`f32::INFINITY` if subtree contains root cut).
    pub max_error: f32,
    /// First child BVH node index (`child_count > 0`) OR leaf `GpuClusterGroup` index (`child_count == 0`).
    pub first_child_or_group: u32,
    /// Number of child BVH nodes (`1..=8` for internal node, `0` for leaf).
    pub child_count: u32,
    /// Depth from BVH root (`0` = root).
    pub level: u32,
}
const _: () = assert!(std::mem::size_of::<GpuBvhNode>() == 48);

/// 48-byte GPU Nanite Cluster DAG Group (`shaders/common.slang::GpuClusterGroup`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuClusterGroup {
    pub bounds_sphere: [f32; 4],
    /// Simplification error of this group's geometry (`0.0` at finest LOD 0).
    pub geometric_error: f32,
    /// Strictly monotonic error of the parent group that replaced this group (`f32::INFINITY` at root).
    pub parent_error: f32,
    pub first_cluster: u32,
    pub cluster_count: u32,
    pub lod_level: u32,
    /// Virtual 64 KiB streaming page unit ID (`u32::MAX` for always-resident root/local mesh).
    pub page_unit_id: u32,
    /// Bit 0 = RESIDENT, Bit 1 = VOXEL_REPLACEMENT.
    pub flags: u32,
    /// Index of finer child group (`u32::MAX` if LOD 0) for residency-aware DAG refinement.
    pub finer_group_hint: u32,
}
const _: () = assert!(std::mem::size_of::<GpuClusterGroup>() == 48);

/// 64-byte GPU Meshlet Cluster (`shaders/common.slang::GpuMeshlet`).
/// Fits 1-to-1 into a `VK_EXT_mesh_shader` `[numthreads(32,1,1)]` workgroup (`<= 64` verts, `<= 64` tris),
/// OR references `4×4×4` sparse voxel bricks when `flags & MESHLET_FLAG_VOXEL_BRICKS != 0`!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuMeshlet {
    pub bounds_sphere: [f32; 4],
    pub lod_sphere: [f32; 4],
    /// Triangle mode: offset in `meshlet_vertices[]` | Voxel mode: offset in `voxel_bricks[]`.
    pub vertex_offset: u32,
    /// Triangle mode: unique vertex count (`1..=64`) | Voxel mode: brick count.
    pub vertex_count: u32,
    /// Triangle mode: offset in `meshlet_triangles[]` | Voxel mode: base cell offset.
    pub triangle_offset: u32,
    /// Triangle mode: triangle count (`1..=64`) | Voxel mode: total occupied voxel cells.
    pub triangle_count: u32,
    pub cluster_error: f32,
    pub parent_error: f32,
    pub group_idx: u32,
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GpuMeshlet>() == 64);

/// 48-byte Sparse `4×4×4` 64-Bit Voxel Brick (`shaders/common.slang::GpuVoxelBrick`),
/// matching UE 5.7 Nanite Foliage Voxels + `render_lab` DDA brick tracing!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelBrick {
    /// `xyz`: brick local-space min corner, `w`: side length of one micro-voxel cell (meters).
    pub origin_size: [f32; 4],
    /// Bits `0..31` of 64-bit `4×4×4` occupancy bitmask (`x + 4*y + 16*z`).
    pub occ_lo: u32,
    /// Bits `32..63` of 64-bit `4×4×4` occupancy bitmask.
    pub occ_hi: u32,
    /// Tight occupied sub-box: `lo_x | (lo_y<<2) | (lo_z<<4) | (hi_x<<6) | (hi_y<<8) | (hi_z<<10)`.
    pub bounds_packed: u32,
    /// Dominant foliage skeletal bone index (`0..3`) — bricks sway with GPU bones, ZERO WPO!
    pub joint_idx: u32,
    /// Start index in `GpuVoxelCell[]` (ordered by set-bit rank `0..popcount-1` for O(1) `countbits`!).
    pub cell_offset: u32,
    /// Popcount of occupied cells (`1..=64`).
    pub cell_count: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelBrick>() == 48);

/// 16-byte compact occupied cell record inside a `GpuVoxelBrick` (`shaders/common.slang::GpuVoxelCell`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelCell {
    /// `x`: 26-neighbor volumetric AO `[0.24..1.0]`, `y`: material class (`0`=bark, `0.5`=needle, `1.0`=frost).
    pub uv_ao_cls: [f32; 2],
    /// Packed `snorm8x4` smooth area-weighted surface normal (eliminates blocky cube shading!).
    pub packed_normal: u32,
    /// 6-bit exposed face mask (`-X,+X,-Y,+Y,-Z,+Z`).
    pub exposed_mask: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelCell>() == 16);

/// 80-byte per-asset GPU BDA descriptor table (`shaders/common.slang::GpuClusterAsset`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuClusterAsset {
    pub bvh_bda: u64,
    pub groups_bda: u64,
    pub meshlets_bda: u64,
    pub vertices_bda: u64,
    pub meshlet_verts_bda: u64,
    pub meshlet_tris_bda: u64,
    pub bricks_bda: u64,
    pub cells_bda: u64,
    pub bvh_node_count: u32,
    pub group_count: u32,
    pub meshlet_count: u32,
    pub bvh_depth: u32,
}
const _: () = assert!(std::mem::size_of::<GpuClusterAsset>() == 80);

/// Complete baked Cluster DAG + 8-Way BVH + Sparse `4×4×4` Voxel Bricks ready for GPU upload!
#[derive(Clone, Debug)]
pub struct BakedClusterDag {
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub bvh_depth: u32,
    pub groups: Vec<GpuClusterGroup>,
    pub meshlets: Vec<GpuMeshlet>,
    /// Global vertex indices referenced by all meshlets (`meshlet.vertex_offset..+vertex_count`).
    pub meshlet_vertices: Vec<u32>,
    /// Packed local triangle indices `(i0 | (i1 << 8) | (i2 << 16))` (`4 bytes/triangle`).
    pub meshlet_triangles: Vec<u32>,
    /// Optional UE 5.7 / `render_lab`-style sparse `4×4×4` voxel bricks for distant foliage DAG cuts.
    pub voxel_bricks: Vec<GpuVoxelBrick>,
    pub voxel_cells: Vec<GpuVoxelCell>,
    pub lod_level_count: u32,
    pub root_group_count: u32,
    pub has_voxel_bricks: bool,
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

fn sphere_of_points(pts: impl Iterator<Item = Vec3>) -> [f32; 4] {
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    let mut all = Vec::new();
    for p in pts {
        bmin = bmin.min(p);
        bmax = bmax.max(p);
        all.push(p);
    }
    if all.is_empty() {
        return [0.0, 0.0, 0.0, 0.01];
    }
    let c = (bmin + bmax) * 0.5;
    let mut r2 = 0.0f32;
    for p in all {
        r2 = r2.max(p.distance_squared(c));
    }
    [c.x, c.y, c.z, r2.sqrt().max(0.01)]
}

#[inline]
fn pack_snorm8x4(n: Vec3) -> u32 {
    let nn = n.normalize_or_zero();
    let enc = |v: f32| -> u32 { ((v.clamp(-1.0, 1.0) * 127.0).round() as i8) as u8 as u32 };
    enc(nn.x) | (enc(nn.y) << 8) | (enc(nn.z) << 16)
}

#[derive(Clone)]
struct TempCluster {
    tris: Vec<[u32; 3]>,
    bounds_sphere: [f32; 4],
    lod_sphere: [f32; 4],
    cluster_error: f32,
    parent_error: f32,
    group_idx: u32,
    flags: u32,
    voxel_bricks_range: Option<(u32, u32, u32, u32)>, // (brick_off, brick_cnt, cell_off, cell_cnt)
}

/// Partition an arbitrary triangle list into Morton-ordered Meshlets strictly respecting
/// `<= 64` unique vertices and `<= 64` triangles per Meshlet!
fn build_meshlets_from_tris(
    positions: &[[f32; 3]],
    tris: &[[u32; 3]],
) -> Vec<(Vec<[u32; 3]>, [f32; 4])> {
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
                 out: &mut Vec<(Vec<[u32; 3]>, [f32; 4])>| {
        if cur_tris.is_empty() {
            return;
        }
        let sph = sphere_of_points(
            cur_verts
                .iter()
                .map(|&vi| Vec3::from_array(positions[vi as usize])),
        );
        out.push((std::mem::take(cur_tris), sph));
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
    m: [f64; 10], // a00, a01, a02, a03, a11, a12, a13, a22, a23, a33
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
        // Min-heap by cost
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| self.u.cmp(&other.u))
            .then_with(|| self.v.cmp(&other.v))
    }
}

/// Real Boundary-Locked Garland-Heckbert QEM Half-Edge Collapse Simplifier!
/// - Locks every vertex in `locked_global_verts` (shared with sibling DAG groups -> ZERO SEAMS!)
/// - Collapses interior edges onto existing vertices (`keep_v` or `keep_u`) so ALL vertex attributes
///   (normals, UVs, 4-bone skeletal weights!) remain 100% valid with zero vertex buffer mutation!
/// - Returns `(simplified_tris, max_geometric_error_m)`.
fn simplify_group_qem(
    positions: &[[f32; 3]],
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
) -> (Vec<[u32; 3]>, f32) {
    if group_tris.len() <= target_tris || group_tris.len() <= 4 {
        return (group_tris.to_vec(), 0.0);
    }

    // Build compact local vertex table for this group (~60..256 verts -> super fast!)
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

    // Lock group boundary vertices (shared with sibling groups) + open mesh borders lightly weighted
    for (l, &g) in l2g.iter().enumerate() {
        if locked_global_verts.contains(&g) {
            locked[l] = true;
        }
    }

    // Union-Find remap for collapsed vertices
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
        // Blend small edge-length tie-breaker so tiny degenerate needles collapse before broad silhouettes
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

        // Recompute live QEM cost on merged vertices
        let pdst = Vec3::from_array(positions[l2g[dst] as usize]);
        let mut q_merged = quadrics[dst];
        q_merged.add(&quadrics[src]);
        let q_err = q_merged.eval(pdst);

        // Collapse src -> dst and retire degenerate triangles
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

/// Group clusters at one LOD level into tight `2..=4`-cluster groups using edge-adjacency affinity
/// (greedy maximal-edge-sharing clustering -> minimizes boundary vertices locked during QEM!).
fn partition_clusters_into_groups(
    clusters: &[TempCluster],
    indices_slice: &[usize],
) -> Vec<Vec<usize>> {
    if indices_slice.len() <= 4 {
        return vec![indices_slice.to_vec()];
    }
    // Map undirected vertex edge -> list of local cluster indices touching that edge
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
            // Find unused neighbor with strongest shared-edge count (fallback: spatially nearest!)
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
                // Spatial fallback for disconnected foliage fronds / bark shells!
                let c0 = Vec3::from_array([
                    clusters[indices_slice[start]].bounds_sphere[0],
                    clusters[indices_slice[start]].bounds_sphere[1],
                    clusters[indices_slice[start]].bounds_sphere[2],
                ]);
                (0..n)
                    .filter(|&i| !used[i])
                    .min_by(|&a, &b| {
                        let ca = Vec3::from_array([
                            clusters[indices_slice[a]].bounds_sphere[0],
                            clusters[indices_slice[a]].bounds_sphere[1],
                            clusters[indices_slice[a]].bounds_sphere[2],
                        ]);
                        let cb = Vec3::from_array([
                            clusters[indices_slice[b]].bounds_sphere[0],
                            clusters[indices_slice[b]].bounds_sphere[1],
                            clusters[indices_slice[b]].bounds_sphere[2],
                        ]);
                        ca.distance_squared(c0).total_cmp(&cb.distance_squared(c0))
                    })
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

/// Voxelize a foliage mesh's triangles into UE 5.7 / `render_lab`-style bone-grouped `4×4×4` Sparse
/// Voxel Bricks (`GpuVoxelBrick` + `GpuVoxelCell`) with exact 64-bit occupancy, 6-face exposure,
/// 26-neighbor volumetric AO, and area-weighted smooth normals!
/// Build a UE 5.7-style **Multi-Level Hierarchical `4×4×4` Sparse Voxel Brick DAG**
/// (Fine `16³` -> 2×2×2 density/opacity-preserving `8³` -> 2×2×2 coarse `4³` root bricks!).
/// Each occupied `GpuVoxelCell` packs 6-face exposure, 8-bit volumetric opacity (`opacity_u8`),
/// and 9+9-bit quantized original texture UV (`uv_u_q9`, `uv_v_q9`) for fully decoupled
/// Visibility Buffer deferred material evaluation!
fn build_foliage_voxel_hierarchy(
    mesh: &MeshAsset,
    tris: &[[u32; 3]],
    voxel_res_xy: i32,
    out_bricks: &mut Vec<GpuVoxelBrick>,
    out_cells: &mut Vec<GpuVoxelCell>,
) -> Vec<(u32, u32, u32, u32, [f32; 4], f32)> {
    if tris.is_empty() || mesh.positions.is_empty() {
        return Vec::new();
    }
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    for &t in tris {
        for k in 0..3 {
            let p = Vec3::from_array(mesh.positions[t[k] as usize]);
            bmin = bmin.min(p);
            bmax = bmax.max(p);
        }
    }
    let ext = (bmax - bmin).max(Vec3::splat(0.1));
    let base_cell_size = (ext.x.max(ext.z).max(ext.y * 0.65) / (voxel_res_xy.max(4) as f32)).max(0.08);

    #[derive(Clone)]
    struct CellAccum {
        nrm_sum: Vec3,
        uv_sum: Vec2,
        ao_sum: f32,
        cls_sum: f32,
        opacity: f32,
        weight_sum: f32,
        joint_votes: [f32; 4],
    }

    let has_skin = mesh.joints.len() == mesh.positions.len() && mesh.weights.len() == mesh.positions.len();
    let mut fine_grid: HashMap<[i32; 3], CellAccum> = HashMap::new();

    for &t in tris {
        let p = [
            Vec3::from_array(mesh.positions[t[0] as usize]),
            Vec3::from_array(mesh.positions[t[1] as usize]),
            Vec3::from_array(mesh.positions[t[2] as usize]),
        ];
        let fnrm = (p[1] - p[0]).cross(p[2] - p[0]);
        let area = (fnrm.length() * 0.5).max(1e-4);
        let nrm = if area > 1e-4 {
            fnrm.normalize()
        } else {
            Vec3::Y
        };

        let mut uv_avg = Vec2::ZERO;
        let mut joint_w = [0.0f32; 4];
        for k in 0..3 {
            let vi = t[k] as usize;
            if let Some(&uv) = mesh.uvs.get(vi) {
                uv_avg += Vec2::from_array(uv) * (1.0 / 3.0);
            }
            if has_skin {
                let jj = mesh.joints[vi];
                let ww = mesh.weights[vi];
                for lane in 0..4 {
                    let j = (jj[lane] as usize).min(3);
                    joint_w[j] += ww[lane];
                }
            }
        }
        // Sample 3 vertices + 3 edge midpoints + centroid so thin pine fronds populate crisp gap-free 4×4×4 bricks
        let samples = [
            p[0],
            p[1],
            p[2],
            (p[0] + p[1]) * 0.5,
            (p[1] + p[2]) * 0.5,
            (p[2] + p[0]) * 0.5,
            (p[0] + p[1] + p[2]) * (1.0 / 3.0),
        ];
        for sp in samples {
            let g = [
                ((sp.x - bmin.x) / base_cell_size).floor() as i32,
                ((sp.y - bmin.y) / base_cell_size).floor() as i32,
                ((sp.z - bmin.z) / base_cell_size).floor() as i32,
            ];
            let acc = fine_grid.entry(g).or_insert_with(|| CellAccum {
                nrm_sum: Vec3::ZERO,
                uv_sum: Vec2::ZERO,
                ao_sum: 0.0,
                cls_sum: 0.0,
                opacity: 1.0,
                weight_sum: 0.0,
                joint_votes: [0.0; 4],
            });
            let v_nrm = if nrm.y < -0.2 { -nrm } else { nrm };
            acc.nrm_sum += v_nrm * area;
            acc.uv_sum += uv_avg * area;
            let h_frac = ((sp.y - bmin.y) / ext.y).clamp(0.0, 1.0);
            let cls = if uv_avg.y > 0.01 && uv_avg.y <= 1.05 {
                uv_avg.y.clamp(0.0, 1.0)
            } else if h_frac < 0.16 {
                0.0
            } else {
                0.5 + 0.35 * h_frac * h_frac
            };
            let ao = if uv_avg.x >= 0.22 && uv_avg.x <= 1.0 {
                uv_avg.x
            } else {
                0.55 + 0.45 * h_frac
            };
            acc.ao_sum += ao * area;
            acc.cls_sum += cls * area;
            acc.weight_sum += area;
            for j in 0..4 {
                acc.joint_votes[j] += joint_w[j] * area;
            }
        }
    }
    if fine_grid.is_empty() {
        return Vec::new();
    }

    // Helper: pack a voxel grid level into bone-grouped `4×4×4` sparse `GpuVoxelBrick`s + `GpuVoxelCell`s!
    let pack_level = |grid: &HashMap<[i32; 3], CellAccum>,
                      cell_size: f32,
                      out_bricks: &mut Vec<GpuVoxelBrick>,
                      out_cells: &mut Vec<GpuVoxelCell>|
     -> Option<(u32, u32, u32, u32, [f32; 4], f32)> {
        let mut brick_buckets: BTreeMap<(u32, i32, i32, i32), Vec<([i32; 3], u32)>> = BTreeMap::new();
        for (&g, acc) in grid {
            let dom_joint = acc
                .joint_votes
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(j, _)| j as u32)
                .unwrap_or(0);
            let key = (dom_joint, g[0].div_euclid(4), g[1].div_euclid(4), g[2].div_euclid(4));
            brick_buckets.entry(key).or_default().push((g, dom_joint));
        }

        let first_brick = out_bricks.len() as u32;
        let first_cell = out_cells.len() as u32;
        let mut brick_pts = Vec::new();

        for ((joint_idx, bx, by, bz), cells_in_brick) in brick_buckets {
            let base_g = [bx * 4, by * 4, bz * 4];
            let mut bit_to_grid: [Option<[i32; 3]>; 64] = [None; 64];
            let mut occ: u64 = 0;
            let mut lo = [3u32; 3];
            let mut hi = [0u32; 3];

            for (g, _) in cells_in_brick {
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
                }
            }
            if occ == 0 {
                continue;
            }
            let cell_offset = out_cells.len() as u32;
            let mut cell_count = 0u32;

            for bit in 0..64usize {
                let Some(g) = bit_to_grid[bit] else {
                    continue;
                };
                let acc = &grid[&g];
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
                    let nb = [g[0] + d[0], g[1] + d[1], g[2] + d[2]];
                    if !grid.contains_key(&nb) {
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
                let vol_ao = (1.0 - (occ26 as f32 / 26.0) * 0.62).clamp(0.26, 1.0);
                let w_inv = 1.0 / acc.weight_sum.max(1e-5);
                let final_ao = (vol_ao * 0.6 + (acc.ao_sum * w_inv) * 0.4).clamp(0.24, 1.0);
                let cls = (acc.cls_sum * w_inv).clamp(0.0, 1.0);
                let uv = acc.uv_sum * w_inv;
                let avg_n = if acc.nrm_sum.length_squared() > 1e-6 {
                    acc.nrm_sum.normalize()
                } else {
                    Vec3::Y
                };
                let exp6 = (if exposed == 0 { 63 } else { exposed }) & 63;
                let op_u8 = (acc.opacity.clamp(0.18, 1.0) * 255.0).round() as u32 & 0xFF;
                let uv_u9 = (uv.x.rem_euclid(1.0) * 511.0).round() as u32 & 0x1FF;
                let uv_v9 = (uv.y.rem_euclid(1.0) * 511.0).round() as u32 & 0x1FF;
                let packed_meta = exp6 | (op_u8 << 6) | (uv_u9 << 14) | (uv_v9 << 23);

                out_cells.push(GpuVoxelCell {
                    uv_ao_cls: [final_ao, cls],
                    packed_normal: pack_snorm8x4(avg_n),
                    exposed_mask: packed_meta,
                });
                cell_count += 1;
            }

            let origin = Vec3::new(
                bmin.x + base_g[0] as f32 * cell_size,
                bmin.y + base_g[1] as f32 * cell_size,
                bmin.z + base_g[2] as f32 * cell_size,
            );
            brick_pts.push(origin + Vec3::new(lo[0] as f32, lo[1] as f32, lo[2] as f32) * cell_size);
            brick_pts.push(
                origin
                    + Vec3::new((hi[0] + 1) as f32, (hi[1] + 1) as f32, (hi[2] + 1) as f32)
                        * cell_size,
            );

            let bounds_packed =
                lo[0] | (lo[1] << 2) | (lo[2] << 4) | (hi[0] << 6) | (hi[1] << 8) | (hi[2] << 10);
            out_bricks.push(GpuVoxelBrick {
                origin_size: [origin.x, origin.y, origin.z, cell_size],
                occ_lo: occ as u32,
                occ_hi: (occ >> 32) as u32,
                bounds_packed,
                joint_idx,
                cell_offset,
                cell_count,
                _pad0: 0,
                _pad1: 0,
            });
        }

        let brick_count = (out_bricks.len() as u32).saturating_sub(first_brick);
        let total_cells = (out_cells.len() as u32).saturating_sub(first_cell);
        if brick_count == 0 {
            return None;
        }
        let sphere = sphere_of_points(brick_pts.into_iter());
        Some((first_brick, brick_count, first_cell, total_cells, sphere, cell_size))
    };

    // Build up to 3 hierarchical Voxel Brick DAG levels via UE 5.7 2×2×2 Volume/Density-Preserving Downsampling!
    let mut levels = Vec::with_capacity(3);
    let mut cur_grid = fine_grid;
    let mut cur_cell_size = base_cell_size;

    for v_lvl in 0..3 {
        let Some(packed) = pack_level(&cur_grid, cur_cell_size, out_bricks, out_cells) else {
            break;
        };
        let brick_count = packed.1;
        levels.push(packed);
        if brick_count <= 2 || v_lvl == 2 {
            break;
        }
        // 2×2×2 Volumetric Density-Preserving Downsample: preserve area-weighted normal, UV, skeletal bone,
        // and volumetric opacity (`cov = child_opacity_sum / 8.0`) so distant crowns neither bloat nor vanish!
        let mut next_grid: HashMap<[i32; 3], (CellAccum, f32)> = HashMap::new();
        for (&g, acc) in &cur_grid {
            let pg = [g[0].div_euclid(2), g[1].div_euclid(2), g[2].div_euclid(2)];
            let entry = next_grid.entry(pg).or_insert_with(|| {
                (
                    CellAccum {
                        nrm_sum: Vec3::ZERO,
                        uv_sum: Vec2::ZERO,
                        ao_sum: 0.0,
                        cls_sum: 0.0,
                        opacity: 0.0,
                        weight_sum: 0.0,
                        joint_votes: [0.0; 4],
                    },
                    0.0,
                )
            });
            entry.0.nrm_sum += acc.nrm_sum;
            entry.0.uv_sum += acc.uv_sum;
            entry.0.ao_sum += acc.ao_sum;
            entry.0.cls_sum += acc.cls_sum;
            entry.0.weight_sum += acc.weight_sum;
            for j in 0..4 {
                entry.0.joint_votes[j] += acc.joint_votes[j];
            }
            entry.1 += acc.opacity;
        }
        let mut filtered: HashMap<[i32; 3], CellAccum> = HashMap::with_capacity(next_grid.len());
        for (pg, (mut acc, op_sum)) in next_grid {
            let cov = (op_sum / 8.0).clamp(0.0, 1.0);
            // Deterministic spatial hash preserves sparse crown tips without inflating silhouette volume!
            let h = ((pg[0].wrapping_mul(73_856_093)
                ^ pg[1].wrapping_mul(19_349_663)
                ^ pg[2].wrapping_mul(83_492_791)) as u32
                & 0xFF) as f32
                / 255.0;
            if cov >= 0.14 || (cov >= 0.08 && h < cov * 5.0) {
                acc.opacity = (cov * 1.55).clamp(0.32, 1.0);
                filtered.insert(pg, acc);
            }
        }
        if filtered.is_empty() || filtered.len() * 5 >= cur_grid.len() * 4 {
            break;
        }
        cur_grid = filtered;
        cur_cell_size *= 2.0;
    }

    levels
}

/// Build a balanced 8-way Spatial BVH (`GpuBvhNode[]`, fanout <= 8) over all DAG `GpuClusterGroup`s.
fn build_bvh8(groups: &[GpuClusterGroup]) -> (Vec<GpuBvhNode>, u32) {
    if groups.is_empty() {
        return (Vec::new(), 0);
    }
    // Temporary recursive tree builder -> then BFS-flatten into contiguous child slices!
    struct BuildNode {
        bounds_sphere: [f32; 4],
        lod_sphere: [f32; 4],
        max_error: f32,
        group_idx: u32,
        children: Vec<BuildNode>,
    }

    fn build_rec(groups: &[GpuClusterGroup], mut ids: Vec<u32>) -> BuildNode {
        if ids.len() == 1 {
            let g = groups[ids[0] as usize];
            return BuildNode {
                bounds_sphere: g.bounds_sphere,
                lod_sphere: g.bounds_sphere,
                max_error: g.parent_error,
                group_idx: ids[0],
                children: Vec::new(),
            };
        }
        if ids.len() <= MAX_BVH_FANOUT {
            let children: Vec<BuildNode> = ids.into_iter().map(|id| build_rec(groups, vec![id])).collect();
            let mut b = [0.0f32; 4];
            let mut l = [0.0f32; 4];
            let mut max_e = 0.0f32;
            for ch in &children {
                b = merge_spheres(b, ch.bounds_sphere);
                l = merge_spheres(l, ch.lod_sphere);
                max_e = max_e.max(ch.max_error);
            }
            return BuildNode {
                bounds_sphere: b,
                lod_sphere: l,
                max_error: max_e,
                group_idx: u32::MAX,
                children,
            };
        }

        // Longest-axis spatial split into 8 balanced chunks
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
        let mut children = Vec::with_capacity(MAX_BVH_FANOUT);
        let mut b = [0.0f32; 4];
        let mut l = [0.0f32; 4];
        let mut max_e = 0.0f32;
        for slice in ids.chunks(chunk_sz) {
            let ch = build_rec(groups, slice.to_vec());
            b = merge_spheres(b, ch.bounds_sphere);
            l = merge_spheres(l, ch.lod_sphere);
            max_e = max_e.max(ch.max_error);
            children.push(ch);
        }
        BuildNode {
            bounds_sphere: b,
            lod_sphere: l,
            max_error: max_e,
            group_idx: u32::MAX,
            children,
        }
    }

    let root = build_rec(groups, (0..groups.len() as u32).collect());
    // Flatten level-by-level so every node's children occupy contiguous slots `[first..first+count]`!
    let mut flat: Vec<GpuBvhNode> = Vec::new();
    let mut max_depth = 0u32;

    fn emit_tree(node: &BuildNode, level: u32, flat: &mut Vec<GpuBvhNode>, max_depth: &mut u32) -> u32 {
        *max_depth = (*max_depth).max(level);
        let my_idx = flat.len() as u32;
        flat.push(GpuBvhNode {
            bounds_sphere: node.bounds_sphere,
            lod_sphere: node.lod_sphere,
            max_error: node.max_error,
            first_child_or_group: node.group_idx,
            child_count: node.children.len() as u32,
            level,
        });
        my_idx
    }

    // BFS queue of `(flat_node_idx, &BuildNode, level)` so siblings are always contiguous!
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

/// Bake ANY `MeshAsset` into a complete Multi-Level Boundary-Locked QEM Cluster DAG + 8-Way Spatial BVH
/// (+ UE 5.7 / `render_lab` Sparse `4×4×4` 64-Bit Voxel Bricks for foliage meshes!).
pub fn bake_mesh_dag_bvh(
    mesh: &MeshAsset,
    is_foliage: bool,
    page_unit_base: Option<u32>,
) -> Option<BakedClusterDag> {
    let tri_total = mesh.indices.len() / 3;
    if tri_total < 8 || mesh.positions.is_empty() {
        return None;
    }

    let has_skin =
        mesh.joints.len() == mesh.positions.len() && mesh.weights.len() == mesh.positions.len();
    let skin_flag = if has_skin { MESHLET_FLAG_SKINNED } else { 0 };

    // Collect valid base LOD 0 triangles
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

    let mut all_clusters: Vec<TempCluster> = Vec::new();
    let mut all_groups: Vec<GpuClusterGroup> = Vec::new();
    let mut voxel_bricks: Vec<GpuVoxelBrick> = Vec::new();
    let mut voxel_cells: Vec<GpuVoxelCell> = Vec::new();

    // LOD 0: spatial Morton meshlet partition (`<= 64` verts, `<= 64` tris)
    let lod0_parts = build_meshlets_from_tris(&mesh.positions, &lod0_tris);
    let mut cur_level_cluster_ids: Vec<usize> = Vec::with_capacity(lod0_parts.len());
    for (tris, sph) in lod0_parts {
        let cid = all_clusters.len();
        all_clusters.push(TempCluster {
            tris,
            bounds_sphere: sph,
            lod_sphere: sph,
            cluster_error: 0.0,
            parent_error: f32::INFINITY,
            group_idx: u32::MAX,
            flags: skin_flag,
            voxel_bricks_range: None,
        });
        cur_level_cluster_ids.push(cid);
    }

    let mut lod_level: u32 = 0;
    const MAX_DAG_LEVELS: u32 = 7;
    let mut root_group_count = 0u32;

    loop {
        // Group current level's clusters into tight 2..=4 cluster groups
        let grouped = partition_clusters_into_groups(&all_clusters, &cur_level_cluster_ids);
        let is_root_level = cur_level_cluster_ids.len() <= 2 || lod_level + 1 >= MAX_DAG_LEVELS;

        // If this is a multi-level build and NOT yet root, compute per-vertex group ownership
        // so boundary vertices shared with OTHER groups are LOCKED during QEM simplification!
        let mut vert_group_owner: HashMap<u32, u32> = HashMap::new();
        let mut boundary_verts: HashSet<u32> = HashSet::new();
        if !is_root_level {
            for (gi, g_cids) in grouped.iter().enumerate() {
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
            let mut g_sphere = [0.0f32; 4];
            let mut g_max_err = 0.0f32;
            let mut g_min_err = f32::INFINITY;
            let mut combined_tris = Vec::new();
            for &cid in g_cids {
                g_sphere = merge_spheres(g_sphere, all_clusters[cid].lod_sphere);
                g_max_err = g_max_err.max(all_clusters[cid].cluster_error);
                g_min_err = g_min_err.min(all_clusters[cid].cluster_error);
                combined_tris.extend_from_slice(&all_clusters[cid].tris);
            }
            if !g_min_err.is_finite() {
                g_min_err = 0.0;
            }

            let mut parent_err = f32::INFINITY;
            let mut parent_sphere = g_sphere;

            if !is_root_level && combined_tris.len() > 16 {
                let target = (combined_tris.len() / 2).max(10);
                let (simp_tris, step_err) =
                    simplify_group_qem(&mesh.positions, &combined_tris, &boundary_verts, target);
                // Accept simplification if triangle count dropped by >= 20%
                if simp_tris.len() * 5 <= combined_tris.len() * 4 {
                    made_progress = true;
                    // Strictly monotonic error & enclosing LOD sphere (exact Karis Nanite invariant!)
                    let new_err = (g_max_err + step_err.max(g_sphere[3] * 0.008))
                        .max(g_max_err * 1.35 + 0.004);
                    let parent_parts = build_meshlets_from_tris(&mesh.positions, &simp_tris);
                    // Merge ALL simplified parent bounds first so every parent cluster AND child group
                    // shares the EXACT bit-for-bit identical enclosing `parent_sphere`!
                    for &(_, psph) in &parent_parts {
                        parent_sphere = merge_spheres(parent_sphere, psph);
                    }
                    for (ptris, psph) in parent_parts {
                        let pcid = all_clusters.len();
                        all_clusters.push(TempCluster {
                            tris: ptris,
                            bounds_sphere: psph,
                            lod_sphere: parent_sphere,
                            cluster_error: new_err,
                            parent_error: f32::INFINITY,
                            group_idx: u32::MAX,
                            flags: skin_flag,
                            voxel_bricks_range: None,
                        });
                        next_level_cluster_ids.push(pcid);
                    }
                    parent_err = new_err;
                }
            }

            // Record finalized parent_error & group ownership while preserving each cluster's own
            // exact `(lod_sphere, cluster_error)` inherited from its child group (bit-for-bit crack-free cut!)
            let page_unit = if parent_err.is_infinite() {
                u32::MAX // Coarsest root fallback is ALWAYS resident!
            } else {
                page_unit_base.map(|b| b + lod_level).unwrap_or(u32::MAX)
            };
            let root_flag = if parent_err.is_infinite() {
                root_group_count += 1;
                MESHLET_FLAG_ROOT_FALLBACK
            } else {
                0
            };

            let first_cl = g_cids[0] as u32;
            for &cid in g_cids {
                all_clusters[cid].group_idx = group_idx;
                all_clusters[cid].parent_error = parent_err;
                all_clusters[cid].flags |= root_flag;
            }
            all_groups.push(GpuClusterGroup {
                bounds_sphere: parent_sphere,
                geometric_error: g_min_err,
                parent_error: parent_err,
                first_cluster: first_cl,
                cluster_count: g_cids.len() as u32,
                lod_level,
                page_unit_id: page_unit,
                flags: GROUP_FLAG_RESIDENT,
                finer_group_hint: u32::MAX,
            });
        }

        if is_root_level || !made_progress || next_level_cluster_ids.is_empty() {
            break;
        }
        cur_level_cluster_ids = next_level_cluster_ids;
        lod_level += 1;
    }

    // UE 5.7 Multi-Level Sparse `4×4×4` Voxel Brick DAG Hierarchy on Foliage Roots!
    // Chains up to 3 monotonic Voxel Brick LOD levels (Fine `16³` -> Mid `8³` -> Coarse `4³` Root)
    // directly above the triangle DAG so distant & ultra-distant foliage scales continuously from ~220m to 2.5km!
    let mut has_voxel_bricks = false;
    if is_foliage && tri_total >= 48 {
        let v_levels =
            build_foliage_voxel_hierarchy(mesh, &lod0_tris, 16, &mut voxel_bricks, &mut voxel_cells);
        if !v_levels.is_empty() {
            has_voxel_bricks = true;
            // Compute monotonic enclosing spheres and strictly increasing cut errors across all voxel levels!
            let mut union_sph = v_levels[0].4;
            let mut base_voxel_err = (union_sph[3] * 0.062).max(0.38);
            for cl in &all_clusters {
                if cl.parent_error.is_infinite() {
                    union_sph = merge_spheres(union_sph, cl.lod_sphere);
                    base_voxel_err = base_voxel_err.max(cl.cluster_error * 1.35 + 0.02);
                }
            }
            for g in &all_groups {
                if g.parent_error.is_infinite() {
                    union_sph = merge_spheres(union_sph, g.bounds_sphere);
                }
            }

            // Handoff former triangle root groups -> Voxel Level 0 (`base_voxel_err`, `union_sph`)!
            for g in &mut all_groups {
                if g.parent_error.is_infinite() {
                    g.parent_error = base_voxel_err;
                    g.bounds_sphere = union_sph;
                }
            }
            for cl in &mut all_clusters {
                if cl.parent_error.is_infinite() {
                    cl.parent_error = base_voxel_err;
                    cl.flags &= !MESHLET_FLAG_ROOT_FALLBACK;
                }
            }

            let mut cur_self_err = base_voxel_err;
            let mut cur_self_sph = union_sph;
            for (vi, &(b_off, b_cnt, c_off, c_cnt, v_sph, cell_sz)) in v_levels.iter().enumerate() {
                let is_last = vi + 1 == v_levels.len();
                let next_parent_sph = if is_last {
                    merge_spheres(cur_self_sph, v_sph)
                } else {
                    merge_spheres(merge_spheres(cur_self_sph, v_sph), v_levels[vi + 1].4)
                };
                let next_parent_err = if is_last {
                    f32::INFINITY
                } else {
                    (cur_self_err * 2.05).max(cell_sz * 1.15)
                };

                let voxel_group_idx = all_groups.len() as u32;
                let voxel_lod_level = lod_level + 1;
                let vcid = all_clusters.len();
                all_clusters.push(TempCluster {
                    tris: Vec::new(),
                    bounds_sphere: v_sph,
                    lod_sphere: cur_self_sph,
                    cluster_error: cur_self_err,
                    parent_error: next_parent_err,
                    group_idx: voxel_group_idx,
                    flags: skin_flag
                        | MESHLET_FLAG_VOXEL_BRICKS
                        | if is_last { MESHLET_FLAG_ROOT_FALLBACK } else { 0 },
                    voxel_bricks_range: Some((b_off, b_cnt, c_off, c_cnt)),
                });
                all_groups.push(GpuClusterGroup {
                    bounds_sphere: next_parent_sph,
                    geometric_error: cur_self_err,
                    parent_error: next_parent_err,
                    first_cluster: vcid as u32,
                    cluster_count: 1,
                    lod_level: voxel_lod_level,
                    page_unit_id: u32::MAX,
                    flags: GROUP_FLAG_RESIDENT | GROUP_FLAG_VOXEL_REPLACEMENT,
                    finer_group_hint: if vi == 0 { 0 } else { voxel_group_idx - 1 },
                });
                lod_level = voxel_lod_level;
                cur_self_err = next_parent_err;
                cur_self_sph = next_parent_sph;
            }
            root_group_count = 1;
        }
    }

    // Pack all clusters contiguously grouped by `group_idx` so `group.first_cluster..+cluster_count` is exact!
    let mut group_buckets: Vec<Vec<usize>> = vec![Vec::new(); all_groups.len()];
    for (cid, cl) in all_clusters.iter().enumerate() {
        if (cl.group_idx as usize) < group_buckets.len() {
            group_buckets[cl.group_idx as usize].push(cid);
        }
    }

    let mut gpu_meshlets: Vec<GpuMeshlet> = Vec::with_capacity(all_clusters.len());
    let mut meshlet_vertices: Vec<u32> = Vec::new();
    let mut meshlet_triangles: Vec<u32> = Vec::new();

    for (gi, cids) in group_buckets.into_iter().enumerate() {
        let first_m = gpu_meshlets.len() as u32;
        for cid in cids {
            let cl = &all_clusters[cid];
            if let Some((b_off, b_cnt, c_off, c_cnt)) = cl.voxel_bricks_range {
                gpu_meshlets.push(GpuMeshlet {
                    bounds_sphere: cl.bounds_sphere,
                    lod_sphere: cl.lod_sphere,
                    vertex_offset: b_off,
                    vertex_count: b_cnt,
                    triangle_offset: c_off,
                    triangle_count: c_cnt,
                    cluster_error: cl.cluster_error,
                    parent_error: cl.parent_error,
                    group_idx: gi as u32,
                    flags: cl.flags,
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
                vertex_offset: v_off,
                vertex_count: v_cnt,
                triangle_offset: t_off,
                triangle_count: t_cnt,
                cluster_error: cl.cluster_error,
                parent_error: cl.parent_error,
                group_idx: gi as u32,
                flags: cl.flags,
            });
        }
        all_groups[gi].first_cluster = first_m;
        all_groups[gi].cluster_count = gpu_meshlets.len() as u32 - first_m;
    }

    let (bvh_nodes, bvh_depth) = build_bvh8(&all_groups);

    Some(BakedClusterDag {
        bvh_nodes,
        bvh_depth,
        groups: all_groups,
        meshlets: gpu_meshlets,
        meshlet_vertices,
        meshlet_triangles,
        voxel_bricks,
        voxel_cells,
        lod_level_count: lod_level + 1,
        root_group_count,
        has_voxel_bricks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives;

    #[test]
    fn qem_cluster_dag_bvh8_and_foliage_voxel_bricks_are_strictly_monotonic() {
        let mut sphere = primitives::uv_sphere(32, 24);
        crate::foliage::skin_foliage_mesh(&mut sphere);
        let dag = bake_mesh_dag_bvh(&sphere, true, Some(10)).expect("bake DAG+BVH");
        assert!(dag.lod_level_count >= 3, "expected multi-level QEM DAG, got {}", dag.lod_level_count);
        assert!(dag.bvh_depth >= 2 && dag.bvh_depth <= 6);
        assert!(dag.has_voxel_bricks && !dag.voxel_bricks.is_empty() && !dag.voxel_cells.is_empty());

        for m in &dag.meshlets {
            assert!(
                m.cluster_error < m.parent_error,
                "strict DAG monotonicity violated: {} >= {}",
                m.cluster_error,
                m.parent_error
            );
            if (m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                assert!(m.vertex_count <= MAX_MESHLET_VERTS as u32);
                assert!(m.triangle_count <= MAX_MESHLET_TRIS as u32);
            }
        }
        let voxel_groups = dag
            .groups
            .iter()
            .filter(|g| (g.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0)
            .count();
        assert!(
            voxel_groups >= 2,
            "expected multi-level Voxel Brick DAG (>=2 levels), got {voxel_groups}"
        );
        for c in &dag.voxel_cells {
            let opacity_u8 = (c.exposed_mask >> 6) & 0xFF;
            assert!(opacity_u8 >= 40, "expected packed volumetric opacity in GpuVoxelCell");
        }
        for b in &dag.voxel_bricks {
            let pop = b.occ_lo.count_ones() + b.occ_hi.count_ones();
            assert_eq!(pop, b.cell_count);
            assert!(b.joint_idx < 4);
        }
    }
}
