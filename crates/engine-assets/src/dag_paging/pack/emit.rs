//! Single-page binary payload emitter, sliding-window triangle vertex dedup, and FixupChunk builder.

use super::super::{
    CHILD_PAGE_NONE, FixupChunk, GpuGeomPageHeader, GroupFixup, MESHLET_FLAG_STREAMING_LEAF,
    PAGE_FLAG_HAS_SKIN, PAGE_FLAG_HAS_VOXELS, PAGE_FLAG_IS_ROOT, PageStreamingState, ParentFixup,
    PartFixup, ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES, pack_meshlet_flags, raster,
};
use crate::dag_bvh::{
    BakedClusterDag, BakedMeshlet, GpuMeshlet, GpuVoxelBrick, GpuVoxelCell,
    MESHLET_FLAG_VOXEL_BRICKS,
};
use crate::types::{GpuSkinVertex, GpuVertex};
use std::collections::BTreeSet;

pub(super) struct PageEmitInputs<'a> {
    pub(super) dag: &'a BakedClusterDag,
    pub(super) packed_verts: &'a [GpuVertex],
    pub(super) packed_skins: &'a [GpuSkinVertex],
    pub(super) group_page: &'a [u32],
    pub(super) group_parents: &'a [Vec<(u32, u32, u32)>],
    pub(super) has_skin: bool,
}

#[derive(Default)]
struct PageBuffers {
    meshlets: Vec<GpuMeshlet>,
    verts: Vec<GpuVertex>,
    vert_gvis: Vec<u32>,
    skins: Vec<GpuSkinVertex>,
    tris: Vec<u32>,
    bricks: Vec<GpuVoxelBrick>,
    cells: Vec<GpuVoxelCell>,
    bone_infs: Vec<u32>,
    has_voxels: bool,
}

fn emit_voxel_meshlet(
    buf: &mut PageBuffers,
    dag: &BakedClusterDag,
    src: BakedMeshlet,
    bi_off: u32,
    bi_cnt: u32,
    final_flags: u32,
) {
    buf.has_voxels = true;
    let dst_brick_off = buf.bricks.len() as u32;
    let dst_cell_base = buf.cells.len() as u32;
    let bs = src.vertex_offset as usize;
    let be = (bs + src.vertex_count as usize).min(dag.voxel_bricks.len());
    for mut br in dag.voxel_bricks[bs..be].iter().copied() {
        let new_cell_off = buf.cells.len() as u32;
        let cs = br.cell_offset as usize;
        let ce = (cs + br.cell_count() as usize).min(dag.voxel_cells.len());
        buf.cells.extend_from_slice(&dag.voxel_cells[cs..ce]);
        br.cell_offset = new_cell_off;
        buf.bricks.push(br);
    }
    let dst_brick_cnt = buf.bricks.len() as u32 - dst_brick_off;
    let dst_cell_cnt = buf.cells.len() as u32 - dst_cell_base;
    buf.meshlets.push(GpuMeshlet {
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
        tri_off_and_cnt: GpuMeshlet::pack_tri_off_and_cnt(dst_cell_base, dst_cell_cnt),
        bone_off_and_meta: GpuMeshlet::pack_bone_off_and_meta(bi_off, src.parent_error >= 1e15),
        flags: final_flags,
    });
}

fn emit_triangle_meshlet(
    buf: &mut PageBuffers,
    inputs: &PageEmitInputs<'_>,
    src: BakedMeshlet,
    next_gvis: &[u32],
    bi_off: u32,
    bi_cnt: u32,
    final_flags: u32,
) {
    let dag = inputs.dag;
    let vs = src.vertex_offset as usize;
    let ve = (vs + src.vertex_count as usize).min(dag.meshlet_vertices.len());
    let gvis = &dag.meshlet_vertices[vs..ve];

    // 1. Reuse the maximal suffix of `buf.verts` shared with this meshlet's boundary.
    let max_back = buf.vert_gvis.len().min(gvis.len());
    let mut overlap = 0usize;
    let mut matched = [false; 256];
    for back in 1..=max_back {
        let g = buf.vert_gvis[buf.vert_gvis.len() - back];
        let Some(local) = gvis.iter().position(|&x| x == g) else {
            break;
        };
        if local >= matched.len() || matched[local] {
            break;
        }
        matched[local] = true;
        overlap = back;
    }
    let dst_v_off = (buf.verts.len() - overlap) as u32;
    let mut old_to_new = [0u8; 256];
    for s_idx in 0..overlap {
        let g = buf.vert_gvis[dst_v_off as usize + s_idx];
        let orig_local = gvis.iter().position(|&x| x == g).unwrap();
        old_to_new[orig_local] = s_idx as u8;
    }

    // 2. Append remaining vertices, placing vertices shared with the NEXT meshlet at the tail.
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
            buf.verts.push(inputs.packed_verts[gi]);
            buf.vert_gvis.push(gvi);
            if inputs.has_skin {
                buf.skins.push(inputs.packed_skins[gi]);
            }
            old_to_new[orig_local] = next_local;
            next_local += 1;
        }
    }
    for (orig_local, gvi) in shared_tail {
        let gi = gvi as usize;
        buf.verts.push(inputs.packed_verts[gi]);
        buf.vert_gvis.push(gvi);
        if inputs.has_skin {
            buf.skins.push(inputs.packed_skins[gi]);
        }
        old_to_new[orig_local] = next_local;
        next_local += 1;
    }

    // 3. Remap packed 8-bit local triangle indices into the permuted meshlet window.
    let dst_t_off = buf.tris.len() as u32;
    let ts = src.triangle_offset as usize;
    let te = (ts + src.triangle_count as usize).min(dag.meshlet_triangles.len());
    for &packed in &dag.meshlet_triangles[ts..te] {
        let i0 = old_to_new[(packed & 0xFF) as usize] as u32;
        let i1 = old_to_new[((packed >> 8) & 0xFF) as usize] as u32;
        let i2 = old_to_new[((packed >> 16) & 0xFF) as usize] as u32;
        buf.tris
            .push(i0 | (i1 << 8) | (i2 << 16) | (packed & 0xFF00_0000));
    }

    buf.meshlets.push(GpuMeshlet {
        lod_sphere: src.lod_sphere,
        box_center: src.box_center,
        cluster_error: src.cluster_error,
        box_extent: src.box_extent,
        sphere_radius: src.bounds_sphere[3],
        vertex_off_and_cnt: GpuMeshlet::pack_vertex_off_and_cnt(
            dst_v_off,
            buf.verts.len() as u32 - dst_v_off,
            bi_cnt,
        ),
        tri_off_and_cnt: GpuMeshlet::pack_tri_off_and_cnt(
            dst_t_off,
            buf.tris.len() as u32 - dst_t_off,
        ),
        bone_off_and_meta: GpuMeshlet::pack_bone_off_and_meta(bi_off, src.parent_error >= 1e15),
        flags: (final_flags & 0xffff0003)
            | raster::triangle_work(
                &buf.verts[dst_v_off as usize..],
                &buf.tris[dst_t_off as usize..],
                src.bounds_sphere[3],
            ),
    });
}

fn serialize_page_payload(
    buf: &PageBuffers,
    p_u32: u32,
    is_root: bool,
    has_skin: bool,
    max_bytes: usize,
) -> Vec<u8> {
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

    let meshlets_off = append_aligned(bytemuck::cast_slice(&buf.meshlets));
    let vertices_off = append_aligned(bytemuck::cast_slice(&buf.verts));
    let skin_verts_off = if has_skin && !buf.skins.is_empty() {
        append_aligned(bytemuck::cast_slice(&buf.skins))
    } else {
        0
    };
    let triangles_off = append_aligned(bytemuck::cast_slice(&buf.tris));
    let bricks_off = append_aligned(bytemuck::cast_slice(&buf.bricks));
    let cells_off = append_aligned(bytemuck::cast_slice(&buf.cells));
    let bone_inf_off = append_aligned(bytemuck::cast_slice(&buf.bone_infs));
    let final_len = payload.len().next_multiple_of(16);
    payload.resize(final_len, 0);

    debug_assert!(
        payload.len() <= max_bytes,
        "NDAG v13 page {p_u32} exceeded budget: {} > {max_bytes}",
        payload.len()
    );

    let mut pflags = 0u32;
    if skin_verts_off != 0 {
        pflags |= PAGE_FLAG_HAS_SKIN;
    }
    if buf.has_voxels {
        pflags |= PAGE_FLAG_HAS_VOXELS;
    }
    if is_root {
        pflags |= PAGE_FLAG_IS_ROOT;
    }
    let page_hdr = GpuGeomPageHeader {
        cluster_count: buf.meshlets.len() as u32,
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
    payload
}

pub(super) fn emit_page(
    inputs: &PageEmitInputs<'_>,
    p_u32: u32,
    is_root: bool,
    glist: &[usize],
    page_dependencies: &mut Vec<u32>,
) -> (FixupChunk, Vec<u8>, PageStreamingState) {
    let dag = inputs.dag;
    let num_groups = dag.groups.len();
    let max_bytes = if is_root {
        ROOT_PAGE_BYTES
    } else {
        STREAMING_PAGE_BYTES
    };

    let mut buf = PageBuffers::default();
    let mut min_lod = u8::MAX;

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
        let first_local = buf.meshlets.len() as u32;

        let s = g.first_cluster as usize;
        let e = (s + g.cluster_count as usize).min(dag.meshlets.len());
        for orig_cid in s..e {
            let src = dag.meshlets[orig_cid];
            let bi_off = buf.bone_infs.len() as u32;
            let bi_cnt = src.bone_influence_count;
            if bi_cnt > 0 {
                let bs = src.bone_influence_offset as usize;
                let be = (bs + bi_cnt as usize).min(dag.cluster_bone_influences.len());
                buf.bone_infs
                    .extend_from_slice(&dag.cluster_bone_influences[bs..be]);
            }

            let child_g = dag
                .cluster_child_group
                .get(orig_cid)
                .copied()
                .unwrap_or(u32::MAX);
            let mut base_flags = src.flags & 0xFFFF & !MESHLET_FLAG_STREAMING_LEAF;
            let mut child_page_tag = CHILD_PAGE_NONE;
            if child_g != u32::MAX && (child_g as usize) < num_groups {
                let cp = inputs.group_page[child_g as usize];
                if cp > p_u32 {
                    base_flags |= MESHLET_FLAG_STREAMING_LEAF;
                    child_page_tag = cp;
                }
            }
            let final_flags = pack_meshlet_flags(base_flags, child_page_tag);

            if (src.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0 {
                emit_voxel_meshlet(&mut buf, dag, src, bi_off, bi_cnt, final_flags);
            } else {
                let next_gvis: &[u32] = page_tri_cids.get(tri_cursor + 1).map_or(&[], |&ncid| {
                    let nsrc = dag.meshlets[ncid];
                    let nvs = nsrc.vertex_offset as usize;
                    let nve =
                        (nvs + nsrc.vertex_count as usize).min(dag.meshlet_vertices.len());
                    &dag.meshlet_vertices[nvs..nve]
                });
                tri_cursor += 1;
                emit_triangle_meshlet(
                    &mut buf,
                    inputs,
                    src,
                    next_gvis,
                    bi_off,
                    bi_cnt,
                    final_flags,
                );
            }
        }

        let cluster_cnt = buf.meshlets.len() as u32 - first_local;
        let first_part = fixup.part_fixups.len() as u32;
        fixup.part_fixups.push(PartFixup {
            group_idx: g_idx as u32,
            page_idx: p_u32,
            first_local_cluster: first_local,
            cluster_count: cluster_cnt,
        });

        let first_parent = fixup.parent_fixups.len() as u32;
        let mut grp_dep_set: BTreeSet<u32> = BTreeSet::new();
        for &(pg, pp, pl) in &inputs.group_parents[g_idx] {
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

    let payload = serialize_page_payload(&buf, p_u32, is_root, inputs.has_skin, max_bytes);

    let deps_start = page_dependencies.len() as u32;
    let deps_count = page_dep_set.len() as u16;
    for dp in page_dep_set {
        page_dependencies.push(dp);
    }

    let fixup_bytes = fixup.to_bytes();
    let mut digest = crc32fast::Hasher::new();
    digest.update(&fixup_bytes);
    digest.update(&payload);

    let state = PageStreamingState {
        bulk_offset: 0,
        bulk_size: (fixup_bytes.len() + payload.len()) as u32,
        fixup_size: fixup_bytes.len() as u32,
        page_size: payload.len() as u32,
        deps_start,
        deps_count,
        lod_level: if min_lod == u8::MAX { 0 } else { min_lod },
        flags: if is_root { 1 } else { 0 },
        page_crc32: digest.finalize(),
        cluster_count: buf.meshlets.len() as u32,
        _pad0: 0,
    };
    (fixup, payload, state)
}
