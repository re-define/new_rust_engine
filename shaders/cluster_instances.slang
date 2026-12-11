// Stage 0: Universal Unified Tri+Voxel Cluster DAG + 8-Way BVH Root Seeder,
// Mathematically Exact O(1) Root-Group Early Termination, & ONE Unified BVH8 Shadow Traversal
// (`cluster_instances.slang`)!
// - Zero `ProxyOnly` special-case hacks or magic group-tail scans!
// - Zero `near_via_voxels` / `far_via_voxels` special-case shadow hacks or half-buffer arithmetic!
// - Contiguous root groups `[root_group_start..+root_group_count)` with exact `root_max_error`
//   give O(1) root early termination for ANY distant asset (triangles OR voxels) with bit-identical
//   LOD cut results to full BVH8 traversal!
import common;

struct ClusterInstPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t bvh_nodes_0_bda;        // uint2[MAX_BVH_QUEUE] = (inst_idx, node_idx)
    uint64_t out_candidates_bda;     // uint4[MAX_CLUSTERS] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t shadow_near_buf_bda;    // uint4[MAX_SHADOW_CLUSTERS] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t shadow_far_buf_bda;     // uint4[MAX_SHADOW_CLUSTERS]
    uint64_t shadow_near_bricks_bda; // uint4[MAX_SHADOW_BRICKS] = (inst_idx, meshlet_idx, brick_base, 0)
    uint64_t shadow_far_bricks_bda;  // uint4[MAX_SHADOW_BRICKS]
    uint64_t cluster_args_bda;       // uint[144]
    uint instance_count;
    uint max_bvh_nodes;
    uint max_candidates;
    uint max_shadow_clusters;
    uint max_shadow_bricks;
    float error_threshold_px;
};

[[vk::push_constant]] ConstantBuffer<ClusterInstPush> pc;

bool sphereInOrtho(float4x4 svp, float3 center, float radius, float half_extent) {
    float4 c = mul(svp, float4(center, 1.0));
    float margin = (radius / max(half_extent, 1.0)) + 0.04;
    return abs(c.x) <= (1.0 + margin) && abs(c.y) <= (1.0 + margin);
}

void emitShadowCluster(
    uint inst_idx,
    uint mid,
    uint part_slot,
    GpuMeshlet m,
    bool is_near,
    uint* args,
    inout uint local_shadow_tris,
    inout uint local_near_cnt,
    inout uint local_far_cnt,
    inout uint local_shadow_bricks
) {
    if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) {
        uint64_t dst_bda = is_near ? pc.shadow_near_bricks_bda : pc.shadow_far_bricks_bda;
        if (dst_bda == 0) return;
        uint args_base = is_near ? CARGS_SHADOW_NEAR_BRICK : CARGS_SHADOW_FAR_BRICK;
        uint brick_count = m.vertex_count;
        uint wg_count = (brick_count + 7u) / 8u;
        if (wg_count == 0u) return;
        uint bslot = 0u;
        InterlockedAdd(args[args_base + 3u], wg_count, bslot);
        uint4* sb = (uint4*)dst_bda;
        for (uint w = 0u; w < wg_count; ++w) {
            uint s = bslot + w;
            if (s < pc.max_shadow_bricks) {
                sb[s] = uint4(inst_idx, mid, w * 8u, part_slot);
            }
        }
        if (bslot < pc.max_shadow_bricks) {
            uint last_b = min(bslot + wg_count - 1u, pc.max_shadow_bricks - 1u);
            publishMeshIndirect(args + args_base, last_b);
            local_shadow_bricks += brick_count;
        }
    } else {
        uint64_t dst_bda = is_near ? pc.shadow_near_buf_bda : pc.shadow_far_buf_bda;
        uint args_base = is_near ? CARGS_SHADOW_NEAR_TRI : CARGS_SHADOW_FAR_TRI;
        uint s = 0u;
        InterlockedAdd(args[args_base + 3u], 1u, s);
        if (s < pc.max_shadow_clusters) {
            ((uint4*)dst_bda)[s] = uint4(inst_idx, mid, 0u, part_slot);
            publishMeshIndirect(args + args_base, s);
            local_shadow_tris += m.triangle_count;
            if (is_near) local_near_cnt += 1u;
            else local_far_cnt += 1u;
        }
    }
}

void processSubDag(
    uint idx,
    uint part_slot,
    GpuCamera cam,
    GpuDrawInstance inst,
    uint flags,
    uint* args,
    bool allow_main,
    bool allow_near,
    bool allow_far,
    inout uint local_root_clusters,
    inout uint local_shadow_tris,
    inout uint local_near_cnt,
    inout uint local_far_cnt,
    inout uint local_shadow_bricks
) {
    GpuMeshTableEntry mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, part_slot, mesh, eff_mat_idx, model, lod_model);
    if (mesh.cluster_asset_bda == 0) return;

    GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    if (asset.bvh_node_count == 0u) return;

    GpuBvhNode* bvh = (GpuBvhNode*)asset.bvh_bda;
    float3 center;
    float radius;
    skinBvhNodeBounds(pc.skin_mats_bda, inst, model, bvh[0], center, radius);
    float sc = modelMaxScale(lod_model);

    float near_half = cam.shadow_cascade_params.x;
    float far_half  = cam.shadow_cascade_params.y;
    float near_err  = cam.shadow_cascade_params.z;
    float far_err   = cam.shadow_cascade_params.w;

    bool vis_main  = allow_main && sphereVisibleFrustum(cam, center, radius);
    bool want_near = allow_near && ((flags & INST_FLAG_CAST_SHADOW_NEAR) != 0u)
        && sphereInOrtho(cam.shadow_view_proj, center, radius, near_half);
    bool want_far  = allow_far && ((flags & INST_FLAG_CAST_SHADOW_FAR) != 0u)
        && sphereInOrtho(cam.shadow_view_proj_far, center, radius, far_half);

    GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;

    // 1A. Universal Mathematically-Exact O(1) Root-Group Early Termination (Main Camera)
    bool early_term_root = vis_main
        && (asset.root_group_count > 0u)
        && (pc.out_candidates_bda != 0)
        && (projectErrorPixels(cam, lod_model, bvh[0].lod_sphere, asset.root_max_error) <= pc.error_threshold_px);

    if (early_term_root) {
        uint4* cands = (uint4*)pc.out_candidates_bda;
        uint root_end = min(asset.root_group_start + asset.root_group_count, asset.group_count);
        for (uint g = asset.root_group_start; g < root_end; ++g) {
            GpuClusterGroup grp = groups[g];
            if (grp.resident_page_cluster == PHYS_PAGE_INVALID) continue;
            uint c_cnt = grp.count_and_page & 0xFFFFu;
            for (uint c = 0u; c < c_cnt; ++c) {
                uint packed = grp.resident_page_cluster + c;
                uint s = 0u;
                InterlockedAdd(args[CARGS_CAND_PASS1 + 3u], 1u, s);
                if (s < pc.max_candidates) {
                    cands[s] = uint4(idx, packed, 0u, part_slot);
                    publishComputeIndirect(args + CARGS_CAND_PASS1, s, 64u);
                    local_root_clusters += 1u;
                }
            }
        }
    } else if (vis_main) {
        // 1B. Seed Main Camera 8-Way BVH Traversal Queue (Level 0) with `(inst_idx, 0, part_slot, 0)`!
        uint slot = 0u;
        InterlockedAdd(args[CARGS_BVH_PING_A + 3u], 1u, slot);
        if (slot < pc.max_bvh_nodes) {
            ((uint4*)pc.bvh_nodes_0_bda)[slot] = uint4(idx, 0u, part_slot, 0u);
            publishComputeIndirect(args + CARGS_BVH_PING_A, slot, BVH_NODES_PER_WG);
        }
    }

    // 2. Unified Shadow Cascades (Triangles AND Voxel Bricks from ONE identical DAG cut!)
    if (!want_near && !want_far) return;

    // 2A. Universal O(1) Root-Group Early Termination for Shadows whenever `root_max_error * sc <= err`
    bool root_near = want_near && (asset.root_group_count > 0u) && ((asset.root_max_error * sc) <= near_err);
    bool root_far  = want_far  && (asset.root_group_count > 0u) && ((asset.root_max_error * sc) <= far_err);
    if (root_near || root_far) {
        uint root_end = min(asset.root_group_start + asset.root_group_count, asset.group_count);
        for (uint g = asset.root_group_start; g < root_end; ++g) {
            GpuClusterGroup grp = groups[g];
            if (grp.resident_page_cluster == PHYS_PAGE_INVALID) continue;
            uint c_cnt = grp.count_and_page & 0xFFFFu;
            uint64_t page_bda = geomPageBda(cam, grp.resident_page_cluster);
            GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
            GpuMeshlet* page_meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
            uint first_local = geomPageLocalCluster(grp.resident_page_cluster);
            for (uint c = 0u; c < c_cnt; ++c) {
                uint packed = grp.resident_page_cluster + c;
                GpuMeshlet m = page_meshlets[first_local + c];
                if (root_near) {
                    emitShadowCluster(idx, packed, part_slot, m, true, args, local_shadow_tris, local_near_cnt, local_far_cnt, local_shadow_bricks);
                }
                if (root_far) {
                    emitShadowCluster(idx, packed, part_slot, m, false, args, local_shadow_tris, local_near_cnt, local_far_cnt, local_shadow_bricks);
                }
            }
        }
    }

    // 2B. ONE Unified O(log N) Stack-Based BVH8 Shadow Traversal (Triangles + Voxel Bricks!)
    bool bvh_near = want_near && !root_near;
    bool bvh_far  = want_far  && !root_far;
    if (bvh_near || bvh_far) {
        float min_err_thresh = bvh_near ? near_err : far_err;
        uint stack[64];
        uint sp = 0u;
        stack[sp++] = 0u;

        while (sp > 0u) {
            uint nid = stack[--sp];
            GpuBvhNode node = bvh[nid];

            if ((node.max_error * sc) <= min_err_thresh) {
                continue;
            }

            if (node.child_count > 0u) {
                for (uint ch = 0u; ch < node.child_count; ++ch) {
                    uint cid = node.first_child_or_group + ch;
                    GpuBvhNode cnode = bvh[cid];
                    if ((cnode.max_error * sc) <= min_err_thresh) continue;
                    float3 nc = mul(model, float4(cnode.bounds_sphere.xyz, 1.0)).xyz;
                    float nr = cnode.bounds_sphere.w * sc + 0.5;
                    bool in_n = bvh_near && sphereInOrtho(cam.shadow_view_proj, nc, nr, near_half);
                    bool in_f = bvh_far  && sphereInOrtho(cam.shadow_view_proj_far, nc, nr, far_half);
                    if ((in_n || in_f) && sp < 64u) {
                        stack[sp++] = cid;
                    }
                }
            } else if (node.first_child_or_group < asset.group_count) {
                GpuClusterGroup grp = groups[node.first_child_or_group];
                if (grp.resident_page_cluster == PHYS_PAGE_INVALID) continue;
                float eff_parent_err = grp.parent_error * sc;
                bool grp_near_ok = bvh_near && (eff_parent_err > near_err);
                bool grp_far_ok  = bvh_far  && (eff_parent_err > far_err);
                if (!grp_near_ok && !grp_far_ok) continue;

                uint c_cnt = grp.count_and_page & 0xFFFFu;
                uint64_t page_bda = geomPageBda(cam, grp.resident_page_cluster);
                GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
                GpuMeshlet* page_meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
                uint first_local = geomPageLocalCluster(grp.resident_page_cluster);
                bool used_page = false;

                for (uint c = 0u; c < c_cnt; ++c) {
                    uint packed = grp.resident_page_cluster + c;
                    GpuMeshlet m = page_meshlets[first_local + c];
                    float self_err = m.cluster_error * sc;
                    bool is_stream_leaf = (m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u;
                    if (grp_near_ok && (self_err <= near_err || is_stream_leaf)) {
                        emitShadowCluster(idx, packed, part_slot, m, true, args, local_shadow_tris, local_near_cnt, local_far_cnt, local_shadow_bricks);
                        used_page = true;
                    }
                    if (grp_far_ok && (self_err <= far_err || is_stream_leaf)) {
                        emitShadowCluster(idx, packed, part_slot, m, false, args, local_shadow_tris, local_near_cnt, local_far_cnt, local_shadow_bricks);
                        used_page = true;
                    }
                }
                if (used_page) {
                    markGeomPageUsed(cam, grp.resident_page_cluster);
                }
            }
        }
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    if (idx >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    if (instIsTombstone(inst)) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint flags = instFlags(inst);
    uint* args = (uint*)pc.cluster_args_bda;

    uint local_root_clusters = 0u;
    uint local_shadow_tris = 0u;
    uint local_near_cnt = 0u;
    uint local_far_cnt = 0u;
    uint local_shadow_bricks = 0u;

    if (inst.assembly_transform_count > 0u && cam.assembly_transforms_bda != 0) {
        // Coarse assembly-level frustum/shadow reject before expanding shared part sub-DAGs!
        float3 inst_c = instBoundsCenterRel(inst, cam);
        float inst_r = max(inst.bounds_sphere.w, 1.0) + 1.5;
        bool inst_main = sphereVisibleFrustum(cam, inst_c, inst_r);
        bool inst_near = ((flags & INST_FLAG_CAST_SHADOW_NEAR) != 0u)
            && sphereInOrtho(cam.shadow_view_proj, inst_c, inst_r, cam.shadow_cascade_params.x);
        bool inst_far  = ((flags & INST_FLAG_CAST_SHADOW_FAR) != 0u)
            && sphereInOrtho(cam.shadow_view_proj_far, inst_c, inst_r, cam.shadow_cascade_params.y);
        if (inst_main || inst_near || inst_far) {
            for (uint p = 0u; p < inst.assembly_transform_count; ++p) {
                uint part_slot = inst.assembly_transform_offset + p;
                processSubDag(
                    idx, part_slot, cam, inst, flags, args,
                    inst_main, inst_near, inst_far,
                    local_root_clusters, local_shadow_tris, local_near_cnt, local_far_cnt, local_shadow_bricks
                );
            }
        }
    } else {
        processSubDag(
            idx, ASSEMBLY_PART_NONE, cam, inst, flags, args,
            true, true, true,
            local_root_clusters, local_shadow_tris, local_near_cnt, local_far_cnt, local_shadow_bricks
        );
    }

    uint sum_root_clusters = WaveActiveSum(local_root_clusters);
    uint sum_tris   = WaveActiveSum(local_shadow_tris);
    uint sum_near   = WaveActiveSum(local_near_cnt);
    uint sum_far    = WaveActiveSum(local_far_cnt);
    uint sum_bricks = WaveActiveSum(local_shadow_bricks);
    if (WaveIsFirstLane()) {
        uint dummy;
        if (sum_root_clusters > 0u) InterlockedAdd(args[CARGS_STAT_ROOT_EARLY_TERM_CL], sum_root_clusters, dummy);
        if (sum_tris   > 0u) InterlockedAdd(args[CARGS_STAT_SHADOW_TRIS], sum_tris, dummy);
        if (sum_near   > 0u) InterlockedAdd(args[CARGS_STAT_SHADOW_NEAR_CL], sum_near, dummy);
        if (sum_far    > 0u) InterlockedAdd(args[CARGS_STAT_SHADOW_FAR_CL], sum_far, dummy);
        if (sum_bricks > 0u) InterlockedAdd(args[CARGS_STAT_SHADOW_BRICKS], sum_bricks, dummy);
    }
}
