//! Level cluster grouping, inter-group seam boundary collection, bone-influence ranking,
//! and group-level bounds/payload aggregation for the offline Cluster DAG builder.

use super::super::abi::MAX_CLUSTER_BONE_INFLUENCES;
use super::super::partition::group_tri_clusters;
use super::super::voxelize::DagVoxel;
use super::super::{MAX_VOXEL_GROUP, merge_aabb, merge_spheres};
use super::TempCluster;
use crate::types::MeshAsset;
use glam::Vec3;
use std::collections::{HashMap, HashSet};

/// Assign equal votes a stable order before truncation, quantization and page checksums.
pub(in crate::dag_bvh) fn rank_influences(pairs: &mut [(u32, f32)]) {
    pairs.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
}

/// Keep nonzero influence entries for the cluster bounds pass. Each triangle weight
/// is rounded independently, unlike the four normalized weights for voxel skinning.
pub(in crate::dag_bvh) fn compute_tri_cluster_bone_influences(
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
pub(super) fn partition_clusters_into_groups(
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
pub(super) fn collect_boundary_vertices(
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

pub(super) struct GroupAggregate {
    pub(super) is_voxel: bool,
    pub(super) child_count: usize,
    pub(super) sphere: [f32; 4],
    pub(super) aabb: ([f32; 3], [f32; 3]),
    pub(super) bone_mask: u32,
    pub(super) max_err: f32,
    pub(super) min_err: f32,
    pub(super) tris: Vec<[u32; 3]>,
    pub(super) voxels: Vec<DagVoxel>,
    pub(super) max_child_vox_size: f32,
}

pub(super) fn aggregate_group(
    clusters: &[TempCluster],
    g_cids: &[usize],
    welded: &[u32],
) -> GroupAggregate {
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
        child_count: g_cids.len(),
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
