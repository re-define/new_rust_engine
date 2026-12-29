//! Final DAG packing: root-group tail partitioning, meshlet vertex/triangle indexing,
//! BVH8 construction, and generated vertex/skin extraction.

use super::super::abi::{BakedClusterDag, BakedMeshlet};
use super::super::hierarchy::build_bvh8;
use super::super::{MAX_MESHLET_TRIS, MAX_MESHLET_VERTS};
use super::DagBuilder;
use std::collections::HashMap;

fn pack_cluster_triangles(
    tris: &[[u32; 3]],
    meshlet_vertices: &mut Vec<u32>,
    meshlet_triangles: &mut Vec<u32>,
) -> (u32, u32, u32, u32) {
    let v_off = meshlet_vertices.len() as u32;
    let t_off = meshlet_triangles.len() as u32;
    let mut local_map: HashMap<u32, u8> = HashMap::with_capacity(MAX_MESHLET_VERTS);
    for &tri in tris {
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
    (v_off, v_cnt, t_off, t_cnt)
}

impl DagBuilder {
    /// Partition all root groups (`parent_error.is_infinite()`) contiguously to the tail of
    /// `all_groups` so `[root_group_start .. root_group_start + root_group_count)` is the exact
    /// watertight root cut enabling O(1) root early termination for any distant asset.
    fn partition_root_groups_to_tail(&mut self) -> (u32, u32) {
        let mut non_root_order = Vec::with_capacity(self.all_groups.len());
        let mut root_order = Vec::new();
        for (gi, g) in self.all_groups.iter().enumerate() {
            if g.parent_error.is_infinite() {
                root_order.push(gi);
            } else {
                non_root_order.push(gi);
            }
        }
        let root_group_start = non_root_order.len() as u32;
        let root_group_count = root_order.len() as u32;
        let mut old_to_new = vec![0u32; self.all_groups.len()];
        let mut ordered_groups = Vec::with_capacity(self.all_groups.len());
        let mut ordered_boxes = Vec::with_capacity(self.group_boxes.len());
        let mut ordered_lods = Vec::with_capacity(self.group_lod_levels.len());
        for (new_gi, old_gi) in non_root_order.into_iter().chain(root_order).enumerate() {
            old_to_new[old_gi] = new_gi as u32;
            ordered_groups.push(self.all_groups[old_gi]);
            ordered_boxes.push(self.group_boxes[old_gi]);
            ordered_lods.push(self.group_lod_levels[old_gi]);
        }
        for cl in &mut self.all_clusters {
            if (cl.group_idx as usize) < old_to_new.len() {
                cl.group_idx = old_to_new[cl.group_idx as usize];
            }
            if let Some(cg) = cl.child_group_idx
                && (cg as usize) < old_to_new.len()
            {
                cl.child_group_idx = Some(old_to_new[cg as usize]);
            }
        }
        self.all_groups = ordered_groups;
        self.group_boxes = ordered_boxes;
        self.group_lod_levels = ordered_lods;
        (root_group_start, root_group_count)
    }

    pub(super) fn finalize(mut self, lod_level_count: u32) -> BakedClusterDag {
        let (root_group_start, root_group_count) = self.partition_root_groups_to_tail();

        // Pack all clusters contiguously grouped by `group_idx` so `first_cluster..+cluster_count` is exact.
        let mut group_buckets: Vec<Vec<usize>> = vec![Vec::new(); self.all_groups.len()];
        for (cid, cl) in self.all_clusters.iter().enumerate() {
            if (cl.group_idx as usize) < group_buckets.len() {
                group_buckets[cl.group_idx as usize].push(cid);
            }
        }

        let mut gpu_meshlets = Vec::with_capacity(self.all_clusters.len());
        let mut cluster_child_group = Vec::with_capacity(self.all_clusters.len());
        let mut meshlet_vertices = Vec::new();
        let mut meshlet_triangles = Vec::new();
        let mut cluster_bone_influences = Vec::new();

        for (gi, cids) in group_buckets.into_iter().enumerate() {
            let first_m = gpu_meshlets.len() as u32;
            for cid in cids {
                let cl = &self.all_clusters[cid];
                let bi_off = cluster_bone_influences.len() as u32;
                let bi_cnt = cl.bone_influences.len() as u32;
                cluster_bone_influences.extend_from_slice(&cl.bone_influences);
                cluster_child_group.push(cl.child_group_idx.unwrap_or(u32::MAX));

                let (v_off, v_cnt, t_off, t_cnt) = cl.voxel_bricks_range.unwrap_or_else(|| {
                    pack_cluster_triangles(&cl.tris, &mut meshlet_vertices, &mut meshlet_triangles)
                });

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
            self.all_groups[gi].first_cluster = first_m;
            self.all_groups[gi].cluster_count = gpu_meshlets.len() as u32 - first_m;
        }

        let mut root_max_error = 0.0f32;
        for g in &self.all_groups[root_group_start as usize..] {
            let s = g.first_cluster as usize;
            let e = (s + g.cluster_count as usize).min(gpu_meshlets.len());
            for m in &gpu_meshlets[s..e] {
                root_max_error = root_max_error.max(m.cluster_error);
            }
        }

        let (bvh_nodes, bvh_depth) =
            build_bvh8(&self.all_groups, &self.group_boxes, &self.group_lod_levels);

        let generated_vertices = (self.authored..self.vertices.positions.len())
            .map(|i| self.vertices.packed_vertex(i))
            .collect();
        let generated_skins = if self.vertices.has_skin_stream() {
            (self.authored..self.vertices.positions.len())
                .map(|i| {
                    crate::types::pack_skin_vertex(
                        self.vertices.joints[i],
                        self.vertices.weights[i],
                    )
                })
                .collect()
        } else {
            Vec::new()
        };

        BakedClusterDag {
            cuts: self.cuts,
            bvh_nodes,
            bvh_depth,
            groups: self.all_groups,
            meshlets: gpu_meshlets,
            meshlet_vertices,
            generated_vertices,
            generated_skins,
            meshlet_triangles,
            voxel_bricks: self.voxel_bricks,
            voxel_cells: self.voxel_cells,
            cluster_bone_influences,
            lod_level_count,
            root_group_start,
            root_group_count,
            root_max_error,
            voxel_cluster_count: self.voxel_cluster_count,
            has_voxel_bricks: self.has_voxel_bricks,
            cluster_child_group,
            group_lod_levels: self.group_lod_levels,
        }
    }
}
