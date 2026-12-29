//! Multi-level Unified Tri+Voxel Cluster DAG builder pipeline (`bake_mesh_dag_bvh`).

mod finalize;

use super::abi::{
    BakedClusterDag, CutStats, GpuClusterGroup, GpuVoxelBrick, GpuVoxelCell,
    MAX_CLUSTER_BONE_INFLUENCES, MESHLET_FLAG_VOXEL_BRICKS,
};
use super::partition::{build_meshlets_from_tris, group_tri_clusters};
use super::qem::{Reduction, simplification_vertices};
use super::ray_grid::MeshRayGrid;
use super::reduction::{Group, Parent};
use super::voxelize::{
    DagVoxel, PackedVoxelCluster, compute_voxel_cluster_bone_influences, pack_voxels_into_clusters,
};
use super::{MAX_VOXEL_GROUP, merge_aabb, merge_spheres, triangle_group_limit};
use crate::types::MeshAsset;
use glam::Vec3;
use std::collections::{HashMap, HashSet};

const MAX_DAG_LEVELS: u32 = 10;

pub(super) type BoundedTriangles = (Vec<[u32; 3]>, [f32; 4], [f32; 3], [f32; 3]);

#[derive(Clone)]
pub(super) struct TempCluster {
    pub(super) tris: Vec<[u32; 3]>,
    /// Active voxels inside this cluster when `is_voxel()` is true (used to build coarser DAG levels).
    voxels: Vec<DagVoxel>,
    /// Removed lower-coverage voxels from `CoverageHeap` preserved upward.
    extra_voxels: Vec<DagVoxel>,
    voxel_size: f32,
    bounds_sphere: [f32; 4],
    lod_sphere: [f32; 4],
    pub(super) box_center: [f32; 3],
    box_extent: [f32; 3],
    cluster_error: f32,
    parent_error: f32,
    group_idx: u32,
    flags: u32,
    voxel_bricks_range: Option<(u32, u32, u32, u32)>,
    /// Packed `ClusterBoneInfluences` / `VoxelBoneInfluences`: `(bone_idx << 8) | weight_u8`.
    bone_influences: Vec<u32>,
    bone_mask: u32,
    /// Exact generating child group index in `all_groups` (`None` for LOD 0 leaf clusters).
    pub(super) child_group_idx: Option<u32>,
}

impl TempCluster {
    #[inline]
    fn is_voxel(&self) -> bool {
        (self.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0
    }
}

/// Assign equal votes a stable order before truncation, quantization and page checksums.
pub(super) fn rank_influences(pairs: &mut [(u32, f32)]) {
    pairs.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
}

/// Keep nonzero influence entries for the cluster bounds pass. Each triangle weight
/// is rounded independently, unlike the four normalized weights for voxel skinning.
pub(super) fn compute_tri_cluster_bone_influences(
    mesh: &MeshAsset,
    tris: &[[u32; 3]],
) -> (Vec<u32>, u32) {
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
        let c0 = Vec3::from_slice(&clusters[ids[start]].bounds_sphere);
        while grp.len() < MAX_VOXEL_GROUP {
            let best = (0..n).filter(|&i| !used[i]).min_by(|&a, &b| {
                let ca = Vec3::from_slice(&clusters[ids[a]].bounds_sphere);
                let cb = Vec3::from_slice(&clusters[ids[b]].bounds_sphere);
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

/// Collect vertices shared between two or more triangle groups at the current level (seam-free QEM).
fn collect_boundary_vertices(
    clusters: &[TempCluster],
    grouped: &[Vec<usize>],
    welded: &[u32],
) -> HashSet<u32> {
    let mut vert_group_owner: HashMap<u32, u32> = HashMap::new();
    let mut boundary_verts: HashSet<u32> = HashSet::new();
    for (gi, g_cids) in grouped.iter().enumerate() {
        if g_cids.iter().any(|&cid| clusters[cid].is_voxel()) {
            continue;
        }
        let g_tag = gi as u32;
        for &cid in g_cids {
            for &t in &clusters[cid].tris {
                for v in t {
                    let v = welded.get(v as usize).copied().unwrap_or(v);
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
    boundary_verts
}

struct GroupAggregate {
    is_voxel: bool,
    sphere: [f32; 4],
    aabb: ([f32; 3], [f32; 3]),
    bone_mask: u32,
    max_err: f32,
    min_err: f32,
    tris: Vec<[u32; 3]>,
    voxels: Vec<DagVoxel>,
    max_child_vox_size: f32,
}

fn aggregate_group(clusters: &[TempCluster], g_cids: &[usize], welded: &[u32]) -> GroupAggregate {
    let is_voxel = clusters[g_cids[0]].is_voxel();
    debug_assert!(g_cids.iter().all(|&id| clusters[id].is_voxel() == is_voxel));

    let mut sphere = [0.0f32; 4];
    let mut aabb = (
        clusters[g_cids[0]].box_center,
        clusters[g_cids[0]].box_extent,
    );
    let mut bone_mask = 0u32;
    let mut max_err = 0.0f32;
    let mut min_err = f32::INFINITY;
    let mut tris = Vec::new();
    let mut voxels = Vec::new();
    let mut max_child_vox_size = 0.0f32;

    for &cid in g_cids {
        let cl = &clusters[cid];
        sphere = merge_spheres(sphere, cl.lod_sphere);
        aabb = merge_aabb(aabb, (cl.box_center, cl.box_extent));
        bone_mask |= cl.bone_mask;
        max_err = max_err.max(cl.cluster_error);
        min_err = min_err.min(cl.cluster_error);
        if is_voxel {
            voxels.extend_from_slice(&cl.voxels);
            voxels.extend_from_slice(&cl.extra_voxels);
            max_child_vox_size = max_child_vox_size.max(cl.voxel_size);
        } else {
            tris.extend(
                cl.tris
                    .iter()
                    .map(|tri| tri.map(|v| welded.get(v as usize).copied().unwrap_or(v))),
            );
        }
    }
    if !min_err.is_finite() {
        min_err = 0.0;
    }

    GroupAggregate {
        is_voxel,
        sphere,
        aabb,
        bone_mask,
        max_err,
        min_err,
        tris,
        voxels,
        max_child_vox_size,
    }
}

struct DagBuilder {
    authored: usize,
    voxel_tag: u32,
    triangle_limit: usize,
    welded: Vec<u32>,
    ray_grid: Option<MeshRayGrid>,
    /// Only the offline builder owns the appended vertex range. Source topology
    /// is never written back to the shared `MeshAsset`.
    vertices: MeshAsset,
    all_clusters: Vec<TempCluster>,
    all_groups: Vec<GpuClusterGroup>,
    group_boxes: Vec<([f32; 3], [f32; 3], u32)>,
    group_lod_levels: Vec<u32>,
    voxel_bricks: Vec<GpuVoxelBrick>,
    voxel_cells: Vec<GpuVoxelCell>,
    voxel_cluster_count: u32,
    has_voxel_bricks: bool,
    cuts: CutStats,
}

struct VoxelParentBatch {
    parts: Vec<PackedVoxelCluster>,
    extra: Vec<DagVoxel>,
    voxel_size: f32,
    error: f32,
}

impl DagBuilder {
    fn new(mesh: &MeshAsset, lod0_tris: &[[u32; 3]], allow_voxels: bool, tri_total: usize) -> Self {
        let ray_grid =
            (allow_voxels && tri_total >= 48).then(|| MeshRayGrid::build(mesh, lod0_tris));
        let vertices = MeshAsset {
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
        Self {
            authored: mesh.positions.len(),
            voxel_tag: mesh
                .bake_surface
                .as_deref()
                .map_or(0, crate::BakeSurface::voxel_tag),
            triangle_limit: triangle_group_limit(mesh.has_skin_stream()),
            welded: simplification_vertices(mesh, false),
            ray_grid,
            vertices,
            all_clusters: Vec::new(),
            all_groups: Vec::new(),
            group_boxes: Vec::new(),
            group_lod_levels: Vec::new(),
            voxel_bricks: Vec::new(),
            voxel_cells: Vec::new(),
            voxel_cluster_count: 0,
            has_voxel_bricks: false,
            cuts: CutStats::default(),
        }
    }

    /// LOD 0 keeps the exact authored vertices, indices and winding.
    fn seed_lod0(&mut self, mesh: &MeshAsset, lod0_tris: &[[u32; 3]]) -> Vec<usize> {
        let lod0_parts = build_meshlets_from_tris(&mesh.positions, lod0_tris);
        let mut ids = Vec::with_capacity(lod0_parts.len());
        for (tris, sph, bc, be) in lod0_parts {
            let (bone_inf, bone_mask) = compute_tri_cluster_bone_influences(mesh, &tris);
            let cid = self.all_clusters.len();
            self.all_clusters.push(TempCluster {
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
            ids.push(cid);
        }
        ids
    }

    fn append_triangle_parents(
        &mut self,
        cut: Reduction,
        new_err: f32,
        group_idx: u32,
        parent_sphere: &mut [f32; 4],
        next_level: &mut Vec<usize>,
    ) {
        let qem_tris = cut.commit(&mut self.vertices);
        self.cuts.triangles = self.cuts.triangles.saturating_add(1);
        let parent_parts = build_meshlets_from_tris(&self.vertices.positions, &qem_tris);
        for &(_, psph, _, _) in &parent_parts {
            *parent_sphere = merge_spheres(*parent_sphere, psph);
        }
        for (ptris, psph, pbc, pbe) in parent_parts {
            let (p_bones, p_bmask) = compute_tri_cluster_bone_influences(&self.vertices, &ptris);
            let pcid = self.all_clusters.len();
            self.all_clusters.push(TempCluster {
                tris: ptris,
                voxels: Vec::new(),
                extra_voxels: Vec::new(),
                voxel_size: 0.0,
                bounds_sphere: psph,
                lod_sphere: *parent_sphere,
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
            next_level.push(pcid);
        }
    }

    fn append_voxel_parents(
        &mut self,
        batch: VoxelParentBatch,
        group_idx: u32,
        parent_sphere: &mut [f32; 4],
        next_level: &mut Vec<usize>,
    ) {
        self.cuts.voxels = self.cuts.voxels.saturating_add(1);
        self.has_voxel_bricks = true;
        for &(_, _, _, _, _, vsph, _, _) in &batch.parts {
            *parent_sphere = merge_spheres(*parent_sphere, vsph);
        }
        let parent_start = self.all_clusters.len();
        for (b_off, b_cnt, c_off, c_cnt, cl_vox, vsph, vbc, vbe) in batch.parts {
            let (v_bones, v_bmask) = compute_voxel_cluster_bone_influences(&cl_vox);
            let pcid = self.all_clusters.len();
            self.all_clusters.push(TempCluster {
                tris: Vec::new(),
                voxels: cl_vox,
                extra_voxels: Vec::new(),
                voxel_size: batch.voxel_size,
                bounds_sphere: vsph,
                lod_sphere: *parent_sphere,
                box_center: vbc,
                box_extent: vbe,
                cluster_error: batch.error,
                parent_error: f32::INFINITY,
                group_idx: u32::MAX,
                flags: MESHLET_FLAG_VOXEL_BRICKS,
                voxel_bricks_range: Some((b_off, b_cnt, c_off, c_cnt)),
                bone_influences: v_bones,
                bone_mask: v_bmask,
                child_group_idx: Some(group_idx),
            });
            next_level.push(pcid);
            self.voxel_cluster_count += 1;
        }
        // Retain discarded ray samples once per group for the next reduction.
        self.all_clusters[parent_start].extra_voxels = batch.extra;
    }

    fn process_level(
        &mut self,
        cur_level: &[usize],
        lod_level: u32,
        is_root_level: bool,
    ) -> (Vec<usize>, bool) {
        let grouped = partition_clusters_into_groups(
            &self.all_clusters,
            &self.welded,
            cur_level,
            self.triangle_limit,
        );
        let boundary_verts = if is_root_level {
            HashSet::new()
        } else {
            collect_boundary_vertices(&self.all_clusters, &grouped, &self.welded)
        };

        let mut next_level = Vec::new();
        let mut made_progress = false;
        let terminal = cur_level.len() <= 2;

        for g_cids in &grouped {
            let group_idx = self.all_groups.len() as u32;
            let agg = aggregate_group(&self.all_clusters, g_cids, &self.welded);
            let mut parent_err = f32::INFINITY;
            let mut parent_sphere = agg.sphere;

            if !is_root_level {
                let mut group = Group {
                    mesh: &self.vertices,
                    children: g_cids.len(),
                    child_error: agg.max_err,
                    stats: &mut self.cuts,
                };
                let parent = if !agg.is_voxel {
                    group.triangles(&agg.tris, &boundary_verts, self.ray_grid.as_ref(), terminal)
                } else if agg.voxels.len() > 8 || g_cids.len() > 1 {
                    // Removed samples seed the next ray grid but do not
                    // contribute to the cut we are replacing.
                    group.cells(
                        &agg.voxels,
                        agg.max_child_vox_size,
                        self.ray_grid.as_ref().expect("voxel ray grid"),
                    )
                } else {
                    Parent::Retain
                };
                match parent {
                    Parent::Retain => {}
                    Parent::Triangles(cut, new_err) => {
                        made_progress = true;
                        self.append_triangle_parents(
                            cut,
                            new_err,
                            group_idx,
                            &mut parent_sphere,
                            &mut next_level,
                        );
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
                            self.voxel_tag,
                            &mut self.voxel_bricks,
                            &mut self.voxel_cells,
                        );
                        if !v_parts.is_empty() {
                            made_progress = true;
                            self.append_voxel_parents(
                                VoxelParentBatch {
                                    parts: v_parts,
                                    extra: extra_vox,
                                    voxel_size,
                                    error: new_err,
                                },
                                group_idx,
                                &mut parent_sphere,
                                &mut next_level,
                            );
                            parent_err = new_err;
                        }
                    }
                }
            }
            if !is_root_level && !parent_err.is_finite() {
                self.cuts.retained = self.cuts.retained.saturating_add(1);
            }
            let first_cl = g_cids[0] as u32;
            for &cid in g_cids {
                self.all_clusters[cid].group_idx = group_idx;
                self.all_clusters[cid].parent_error = parent_err;
            }
            self.all_groups.push(GpuClusterGroup {
                bounds_sphere: parent_sphere,
                geometric_error: agg.min_err,
                parent_error: parent_err,
                first_cluster: first_cl,
                cluster_count: g_cids.len() as u32,
            });
            self.group_boxes
                .push((agg.aabb.0, agg.aabb.1, agg.bone_mask));
            self.group_lod_levels.push(lod_level);
        }

        (next_level, made_progress)
    }
}

/// Build nested cuts, cluster geometry and a BVH8 over the resulting groups.
/// Voxel candidates use the original surface for alpha, coverage and shading.
pub fn bake_mesh_dag_bvh(mesh: &MeshAsset, allow_voxels: bool) -> Option<BakedClusterDag> {
    let (triangles, _) = mesh.indices.as_chunks::<3>();
    let tri_total = triangles.len();
    if tri_total == 0 || mesh.positions.is_empty() {
        return None;
    }

    let mut lod0_tris = Vec::with_capacity(tri_total);
    for &tri in triangles {
        if tri[0] != tri[1]
            && tri[1] != tri[2]
            && tri[2] != tri[0]
            && (tri[0] as usize) < mesh.positions.len()
            && (tri[1] as usize) < mesh.positions.len()
            && (tri[2] as usize) < mesh.positions.len()
        {
            lod0_tris.push(tri);
        }
    }
    if lod0_tris.is_empty() {
        return None;
    }

    let mut builder = DagBuilder::new(mesh, &lod0_tris, allow_voxels, tri_total);
    let mut cur_level = builder.seed_lod0(mesh, &lod0_tris);
    let mut lod_level: u32 = 0;

    // Each level can contain triangle and voxel groups. A group whose
    // children cannot be replaced remains part of the root cut.
    loop {
        // At the normal root budget a triangle group gets one final comparison.
        // Keeping the existing cut is legal even on voxel-enabled meshes.
        let all_are_voxels = cur_level
            .iter()
            .all(|&cid| builder.all_clusters[cid].is_voxel());
        let allow_root_now = !allow_voxels || tri_total < 48 || all_are_voxels;
        let is_root_level =
            (cur_level.len() <= 2 && allow_root_now) || lod_level + 1 >= MAX_DAG_LEVELS;

        let (next_level, made_progress) =
            builder.process_level(&cur_level, lod_level, is_root_level);
        if is_root_level || !made_progress || next_level.is_empty() {
            break;
        }
        cur_level = next_level;
        lod_level += 1;
    }

    Some(builder.finalize(lod_level + 1))
}
