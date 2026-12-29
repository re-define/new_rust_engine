//! Coarse-to-fine page assignment and 64 KiB Root / 128 KiB Streaming page packing.

mod emit;
mod layout;

use super::{
    FixupChunk, GpuPagedClusterGroup, PHYS_PAGE_INVALID, PageStreamingState, PagedClusterDag,
    pack_group_count_and_page,
};
use crate::dag_bvh::{BakedClusterDag, BakedMeshlet, MESHLET_FLAG_VOXEL_BRICKS};
use crate::types::{GpuSkinVertex, GpuVertex, MeshAsset, pack_skin_vertex};

#[inline]
fn meshlet_gvis(dag: &BakedClusterDag, src: BakedMeshlet) -> &[u32] {
    let vs = src.vertex_offset as usize;
    let ve = (vs + src.vertex_count as usize).min(dag.meshlet_vertices.len());
    &dag.meshlet_vertices[vs..ve]
}

/// Find the longest suffix of `page_gvis` whose vertices all appear uniquely in `gvis`.
/// Shared 1:1 between page capacity estimation (`layout.rs`) and emission (`emit.rs`).
fn trailing_vertex_overlap(page_gvis: &[u32], gvis: &[u32]) -> (usize, [bool; 256]) {
    let max_back = page_gvis.len().min(gvis.len());
    let mut overlap = 0usize;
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
    (overlap, matched)
}

// Page sizing and emission must look ahead to the same next triangle meshlet,
// including when a group of voxel clusters sits between two triangle groups.
fn triangle_cluster_ids(
    dag: &BakedClusterDag,
    groups: impl IntoIterator<Item = usize>,
) -> Vec<usize> {
    let mut ids = Vec::new();
    for index in groups {
        let group = dag.groups[index];
        for (cid, cluster) in dag
            .meshlets
            .iter()
            .enumerate()
            .skip(group.first_cluster as usize)
            .take(group.cluster_count as usize)
        {
            if cluster.flags & MESHLET_FLAG_VOXEL_BRICKS == 0 {
                ids.push(cid);
            }
        }
    }
    ids
}

/// Pack a baked Unified Tri+Voxel `BakedClusterDag` + `MeshAsset` vertices into self-contained
/// 64 KiB Root Pages + 128 KiB Streaming Pages with exact acyclic `FFixupChunk` dependency tables.
pub fn pack_dag_into_pages(mesh: &MeshAsset, dag: &BakedClusterDag) -> PagedClusterDag {
    let has_skin = mesh.has_skin_stream();
    let plan = layout::assign_groups_to_pages(dag, has_skin);
    let num_pages = plan.page_group_lists.len();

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

    let inputs = emit::PageEmitInputs {
        dag,
        packed_verts: &packed_verts,
        packed_skins: &packed_skins,
        group_page: &plan.group_page,
        group_parents: &plan.group_parents,
        has_skin,
    };

    let mut pages_out: Vec<(FixupChunk, Vec<u8>)> = Vec::with_capacity(num_pages);
    let mut page_states: Vec<PageStreamingState> = Vec::with_capacity(num_pages);
    let mut page_dependencies: Vec<u32> = Vec::new();

    for (p_idx, (is_root, glist)) in plan.page_group_lists.iter().enumerate() {
        let (fixup, payload, state) = emit::emit_page(
            &inputs,
            p_idx as u32,
            *is_root,
            glist,
            &mut page_dependencies,
        );
        page_states.push(state);
        pages_out.push((fixup, payload));
    }

    let paged_groups: Vec<GpuPagedClusterGroup> = dag
        .groups
        .iter()
        .enumerate()
        .map(|(gi, g)| GpuPagedClusterGroup {
            bounds_sphere: g.bounds_sphere,
            geometric_error: g.geometric_error,
            parent_error: g.parent_error,
            resident_page_cluster: PHYS_PAGE_INVALID,
            count_and_page: pack_group_count_and_page(g.cluster_count, plan.group_page[gi]),
        })
        .collect();

    PagedClusterDag {
        bvh_nodes: dag.bvh_nodes.clone(),
        bvh_depth: dag.bvh_depth,
        groups: paged_groups,
        page_states,
        page_dependencies,
        pages: pages_out,
        num_root_pages: plan.num_root_pages,
        num_streaming_pages: plan.num_streaming_pages,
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
