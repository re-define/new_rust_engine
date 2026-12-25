//! Coarse-to-fine page assignment and 64 KiB Root / 128 KiB Streaming page packing.

use super::{
    CHILD_PAGE_NONE, FixupChunk, GpuGeomPageHeader, GpuPagedClusterGroup, GroupFixup,
    MAX_CLUSTERS_PER_PAGE, MESHLET_FLAG_STREAMING_LEAF, PAGE_FLAG_HAS_SKIN, PAGE_FLAG_HAS_VOXELS,
    PAGE_FLAG_IS_ROOT, PHYS_PAGE_INVALID, PageStreamingState, PagedClusterDag, ParentFixup,
    PartFixup, ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES, pack_group_count_and_page,
    pack_meshlet_flags, raster,
};
use crate::dag_bvh::{
    BakedClusterDag, GpuMeshlet, GpuVoxelBrick, GpuVoxelCell, MESHLET_FLAG_VOXEL_BRICKS, morton3d,
};
use crate::types::{GpuSkinVertex, GpuVertex, MeshAsset, pack_skin_vertex};
use glam::Vec3;
use std::collections::BTreeSet;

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
fn count_dedup_page_verts(dag: &BakedClusterDag, groups: &[usize], extra_group: Option<usize>) -> usize {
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

        let mut overlap = 0usize;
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
            overlap = back;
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
        let _ = overlap;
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
        // Conservative raw sum exceeded `max_bytes`: compute exact sliding-window deduplicated
        // vertex count across adjacent meshlets so pages pack tighter without risking overflow.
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
        if whole_acc.can_fit(dag, g_idx, gm, has_skin, ROOT_PAGE_BYTES) {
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
        let mut p_vert_gvis: Vec<u32> = Vec::new();
        let mut p_skins: Vec<GpuSkinVertex> = Vec::new();
        let mut p_tris: Vec<u32> = Vec::new();
        let mut p_bricks: Vec<GpuVoxelBrick> = Vec::new();
        let mut p_cells: Vec<GpuVoxelCell> = Vec::new();
        let mut p_bone_infs: Vec<u32> = Vec::new();
        let mut page_has_voxels = false;
        let mut min_lod = u8::MAX;

        // Collect ordered triangle cluster IDs on this page for 1-step lookahead boundary vertex dedup.
        let mut page_tri_cids: Vec<usize> = Vec::new();
        for &g_idx in glist {
            let g = dag.groups[g_idx];
            let s = g.first_cluster as usize;
            let e = (s + g.cluster_count as usize).min(dag.meshlets.len());
            for cid in s..e {
                if (dag.meshlets[cid].flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                    page_tri_cids.push(cid);
                }
            }
        }
        let mut tri_cursor = 0usize;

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
                        let ce = (cs + br.cell_count() as usize).min(dag.voxel_cells.len());
                        p_cells.extend_from_slice(&dag.voxel_cells[cs..ce]);
                        br.cell_offset = new_cell_off;
                        p_bricks.push(br);
                    }
                    let dst_brick_cnt = p_bricks.len() as u32 - dst_brick_off;
                    let dst_cell_cnt = p_cells.len() as u32 - dst_cell_base;
                    p_meshlets.push(GpuMeshlet {
                        lod_sphere: src.lod_sphere,
                        box_center: src.box_center,
                        cluster_error: src.cluster_error,
                        box_extent: src.box_extent,
                        sphere_radius: src.bounds_sphere[3],
                        vertex_off_and_cnt: GpuMeshlet::pack_vertex_off_and_cnt(
                            dst_brick_off,
                            dst_brick_cnt,
                            bi_cnt,
                        ),
                        tri_off_and_cnt: GpuMeshlet::pack_tri_off_and_cnt(
                            dst_cell_base,
                            dst_cell_cnt,
                        ),
                        bone_off_and_meta: GpuMeshlet::pack_bone_off_and_meta(
                            bi_off,
                            src.parent_error >= 1e15,
                        ),
                        flags: final_flags,
                    });
                } else {
                    let vs = src.vertex_offset as usize;
                    let ve = (vs + src.vertex_count as usize).min(dag.meshlet_vertices.len());
                    let gvis = &dag.meshlet_vertices[vs..ve];
                    let next_gvis: &[u32] = page_tri_cids.get(tri_cursor + 1).map_or(&[], |&ncid| {
                        let nsrc = dag.meshlets[ncid];
                        let nvs = nsrc.vertex_offset as usize;
                        let nve =
                            (nvs + nsrc.vertex_count as usize).min(dag.meshlet_vertices.len());
                        &dag.meshlet_vertices[nvs..nve]
                    });
                    tri_cursor += 1;

                    // 1. Reuse the maximal suffix of `p_verts` shared with this meshlet's boundary!
                    let max_back = p_vert_gvis.len().min(gvis.len());
                    let mut overlap = 0usize;
                    let mut matched = [false; 256];
                    for back in 1..=max_back {
                        let g = p_vert_gvis[p_vert_gvis.len() - back];
                        let Some(local) = gvis.iter().position(|&x| x == g) else {
                            break;
                        };
                        if local >= matched.len() || matched[local] {
                            break;
                        }
                        matched[local] = true;
                        overlap = back;
                    }
                    let dst_v_off = (p_verts.len() - overlap) as u32;
                    let mut old_to_new = [0u8; 256];
                    for s_idx in 0..overlap {
                        let g = p_vert_gvis[dst_v_off as usize + s_idx];
                        let orig_local = gvis.iter().position(|&x| x == g).unwrap();
                        old_to_new[orig_local] = s_idx as u8;
                    }

                    // 2. Append remaining vertices, placing vertices shared with the NEXT meshlet
                    //    at the very tail so the next meshlet reuses them with zero format changes!
                    let mut next_local = overlap as u8;
                    let mut shared_tail: Vec<(usize, u32)> = Vec::new();
                    for (orig_local, &gvi) in gvis.iter().enumerate() {
                        if orig_local < matched.len() && matched[orig_local] {
                            continue;
                        }
                        if next_gvis.contains(&gvi) {
                            shared_tail.push((orig_local, gvi));
                        } else {
                            let gi = gvi as usize;
                            p_verts.push(packed_verts[gi]);
                            p_vert_gvis.push(gvi);
                            if has_skin {
                                p_skins.push(packed_skins[gi]);
                            }
                            old_to_new[orig_local] = next_local;
                            next_local += 1;
                        }
                    }
                    for (orig_local, gvi) in shared_tail {
                        let gi = gvi as usize;
                        p_verts.push(packed_verts[gi]);
                        p_vert_gvis.push(gvi);
                        if has_skin {
                            p_skins.push(packed_skins[gi]);
                        }
                        old_to_new[orig_local] = next_local;
                        next_local += 1;
                    }

                    // 3. Remap packed 8-bit local triangle indices into the permuted meshlet window.
                    let dst_t_off = p_tris.len() as u32;
                    let ts = src.triangle_offset as usize;
                    let te = (ts + src.triangle_count as usize).min(dag.meshlet_triangles.len());
                    for &packed in &dag.meshlet_triangles[ts..te] {
                        let i0 = old_to_new[(packed & 0xFF) as usize] as u32;
                        let i1 = old_to_new[((packed >> 8) & 0xFF) as usize] as u32;
                        let i2 = old_to_new[((packed >> 16) & 0xFF) as usize] as u32;
                        p_tris.push(i0 | (i1 << 8) | (i2 << 16) | (packed & 0xFF00_0000));
                    }

                    p_meshlets.push(GpuMeshlet {
                        lod_sphere: src.lod_sphere,
                        box_center: src.box_center,
                        cluster_error: src.cluster_error,
                        box_extent: src.box_extent,
                        sphere_radius: src.bounds_sphere[3],
                        vertex_off_and_cnt: GpuMeshlet::pack_vertex_off_and_cnt(
                            dst_v_off,
                            p_verts.len() as u32 - dst_v_off,
                            bi_cnt,
                        ),
                        tri_off_and_cnt: GpuMeshlet::pack_tri_off_and_cnt(
                            dst_t_off,
                            p_tris.len() as u32 - dst_t_off,
                        ),
                        bone_off_and_meta: GpuMeshlet::pack_bone_off_and_meta(
                            bi_off,
                            src.parent_error >= 1e15,
                        ),
                        flags: (final_flags & 0xffff0003)
                            | raster::triangle_work(
                                &p_verts[dst_v_off as usize..],
                                &p_tris[dst_t_off as usize..],
                                src.bounds_sphere[3],
                            ),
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
            let off = payload.len().next_multiple_of(16);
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
        let final_len = payload.len().next_multiple_of(16);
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
