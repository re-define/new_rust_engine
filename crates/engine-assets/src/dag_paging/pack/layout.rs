//! Coarse-to-fine group page sizing, sliding-window vertex dedup counting, and DAG parent mapping.

use super::super::{
    CHILD_PAGE_NONE, GpuGeomPageHeader, MAX_CLUSTERS_PER_PAGE, ROOT_PAGE_BYTES,
    STREAMING_PAGE_BYTES,
};
use crate::dag_bvh::{
    BakedClusterDag, GpuMeshlet, GpuVoxelBrick, GpuVoxelCell, MESHLET_FLAG_VOXEL_BRICKS, morton3d,
};
use crate::types::{GpuSkinVertex, GpuVertex};
use glam::Vec3;

pub(super) struct PagePlan {
    pub(super) page_group_lists: Vec<(bool, Vec<usize>)>,
    pub(super) num_root_pages: u32,
    pub(super) num_streaming_pages: u32,
    pub(super) group_page: Vec<u32>,
    pub(super) group_parents: Vec<Vec<(u32, u32, u32)>>,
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
    cur = cur.next_multiple_of(16) + clusters * std::mem::size_of::<GpuMeshlet>();
    if tri_verts > 0 {
        cur = cur.next_multiple_of(16) + tri_verts * std::mem::size_of::<GpuVertex>();
        if has_skin {
            cur = cur.next_multiple_of(16) + tri_verts * std::mem::size_of::<GpuSkinVertex>();
        }
    }
    if tri_indices > 0 {
        cur = cur.next_multiple_of(16) + tri_indices * std::mem::size_of::<u32>();
    }
    if voxel_bricks > 0 {
        cur = cur.next_multiple_of(16) + voxel_bricks * std::mem::size_of::<GpuVoxelBrick>();
    }
    if voxel_cells > 0 {
        cur = cur.next_multiple_of(16) + voxel_cells * std::mem::size_of::<GpuVoxelCell>();
    }
    if bone_infs > 0 {
        cur = cur.next_multiple_of(16) + bone_infs * std::mem::size_of::<u32>();
    }
    cur.next_multiple_of(16)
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

/// Count exact deduplicated page vertices produced by sliding-window boundary overlap across
/// consecutive triangle meshlets in `groups` (mirrors the page emitter 1:1).
fn count_dedup_page_verts(
    dag: &BakedClusterDag,
    groups: &[usize],
    extra_group: Option<usize>,
) -> usize {
    let mut tri_cids: Vec<usize> = Vec::new();
    for &g_idx in groups.iter().chain(extra_group.iter()) {
        let g = dag.groups[g_idx];
        let s = g.first_cluster as usize;
        let e = (s + g.cluster_count as usize).min(dag.meshlets.len());
        for cid in s..e {
            if (dag.meshlets[cid].flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                tri_cids.push(cid);
            }
        }
    }
    let mut page_gvis: Vec<u32> = Vec::new();
    for (ti, &cid) in tri_cids.iter().enumerate() {
        let src = dag.meshlets[cid];
        let vs = src.vertex_offset as usize;
        let ve = (vs + src.vertex_count as usize).min(dag.meshlet_vertices.len());
        let gvis = &dag.meshlet_vertices[vs..ve];
        let next_gvis: &[u32] = tri_cids.get(ti + 1).map_or(&[], |&ncid| {
            let nsrc = dag.meshlets[ncid];
            let nvs = nsrc.vertex_offset as usize;
            let nve = (nvs + nsrc.vertex_count as usize).min(dag.meshlet_vertices.len());
            &dag.meshlet_vertices[nvs..nve]
        });

        let max_back = page_gvis.len().min(gvis.len());
        let mut matched = [false; 256];
        for back in 1..=max_back {
            let g = page_gvis[page_gvis.len() - back];
            let Some(local) = gvis.iter().position(|&x| x == g) else {
                break;
            };
            if local >= matched.len() || matched[local] {
                break;
            }
            matched[local] = true;
        }
        let mut shared_tail: Vec<u32> = Vec::new();
        for (local, &g) in gvis.iter().enumerate() {
            if local < matched.len() && matched[local] {
                continue;
            }
            if next_gvis.contains(&g) {
                shared_tail.push(g);
            } else {
                page_gvis.push(g);
            }
        }
        page_gvis.extend_from_slice(&shared_tail);
    }
    page_gvis.len()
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

    fn can_fit(
        &self,
        dag: &BakedClusterDag,
        g_idx: usize,
        gm: &GroupMetrics,
        has_skin: bool,
        max_bytes: usize,
    ) -> bool {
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
        if next_bytes <= max_bytes {
            return true;
        }
        if self.tri_verts == 0 && gm.tri_verts == 0 {
            return false;
        }
        let dedup_verts = count_dedup_page_verts(dag, &self.groups, Some(g_idx));
        compute_page_bytes(
            self.clusters + gm.cluster_count as usize,
            dedup_verts,
            self.tri_indices + gm.tri_indices,
            self.voxel_bricks + gm.voxel_bricks,
            self.voxel_cells + gm.voxel_cells,
            self.bone_infs + gm.bone_infs,
            has_skin,
        ) <= max_bytes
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

pub(super) fn assign_groups_to_pages(dag: &BakedClusterDag, has_skin: bool) -> PagePlan {
    let num_groups = dag.groups.len();
    let metrics: Vec<GroupMetrics> = (0..num_groups).map(|g| measure_group(dag, g)).collect();

    // Check if the ENTIRE asset fits inside a single 64 KiB Root Page.
    let mut whole_acc = PageBuilderAcc::new();
    let mut fits_single_root = true;
    for (g_idx, gm) in metrics.iter().enumerate() {
        if whole_acc.can_fit(dag, g_idx, gm, has_skin, ROOT_PAGE_BYTES) {
            whole_acc.push(g_idx, gm);
        } else {
            fits_single_root = false;
            break;
        }
    }

    let mut page_group_lists: Vec<(bool, Vec<usize>)> = Vec::new();
    if fits_single_root && !whole_acc.groups.is_empty() {
        page_group_lists.push((true, whole_acc.groups));
    } else {
        let root_start = (dag.root_group_start as usize).min(num_groups);
        let mut cur_root = PageBuilderAcc::new();
        for (g_idx, gm) in metrics.iter().enumerate().take(num_groups).skip(root_start) {
            if !cur_root.groups.is_empty()
                && !cur_root.can_fit(dag, g_idx, gm, has_skin, ROOT_PAGE_BYTES)
            {
                page_group_lists.push((true, std::mem::take(&mut cur_root.groups)));
                cur_root = PageBuilderAcc::new();
            }
            cur_root.push(g_idx, gm);
        }
        if !cur_root.groups.is_empty() {
            page_group_lists.push((true, cur_root.groups));
        }

        // Sort Non-Root Groups strictly coarse-to-fine: `(lod_level DESC, Morton3D ASC)`.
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
                && !cur_stream.can_fit(dag, g_idx, gm, has_skin, STREAMING_PAGE_BYTES)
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
        "NDAG v13 asset exceeded 65,534 pages ({num_pages})"
    );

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

    PagePlan {
        page_group_lists,
        num_root_pages,
        num_streaming_pages,
        group_page,
        group_parents,
    }
}
