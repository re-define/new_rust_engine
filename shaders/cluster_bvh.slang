// Stage 1: Universal Multi-Level 8-Way Indirect BVH Traversal + Node-Level Two-Pass Hi-Z Occlusion
// + Crack-Free Watertight Unified Tri+Voxel DAG Cut (`cluster_bvh.slang`)!
// - Zero per-category error fudge factors (accurate voxel error `1.15 * voxel_size` baked in NDAG v9!)
// - Zero fake `.pages` residency checks!
import common;

struct ClusterBvhPush {
    uint64_t camera_bda;         // 0
    uint64_t instances_bda;      // 8
    uint64_t skin_mats_bda;      // 16
    uint64_t in_nodes_bda;       // 24: uint2[] = (inst_idx, node_idx)
    uint64_t out_nodes_bda;      // 32: uint2[] for next BVH level
    uint64_t out_candidates_bda; // 40: uint4[] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t cluster_args_bda;   // 48: uint[144]
    uint64_t hiz_bda;            // 56: Flat Reverse-Z Hi-Z pyramid for Node-Level Hi-Z Culling!
    uint64_t deferred_nodes_bda; // 64: uint2[] occluded internal/leaf BVH nodes deferred to Pass 2!
    uint in_args_word;           // 72
    uint out_args_word;          // 76 (0xFFFFFFFF if last level)
    uint max_out_nodes;          // 80
    uint max_candidates;         // 84
    float error_threshold_px;    // 88
    uint hiz_width;              // 92
    uint hiz_height;             // 96
    uint hiz_footer_offset;      // 100
    uint pass_mode;              // 104 (0 = Pass 1 Prev-Hi-Z, 1 = Pass 2 Cur-Hi-Z Recovery)
    uint _pad0;                  // 108 -> total 112B (<= 128B!)
};

[[vk::push_constant]] ConstantBuffer<ClusterBvhPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint in_count = min(args[pc.in_args_word + 3u], pc.max_out_nodes);
    uint node_job_idx = groupID.x * BVH_NODES_PER_WG + (gtid.x / BVH_FANOUT);
    uint lane = gtid.x % BVH_FANOUT;
    if (node_job_idx >= in_count) return;

    uint4 job = ((uint4*)pc.in_nodes_bda)[node_job_idx];
    uint part_slot = job.z;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
    if (instIsTombstone(inst)) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuMeshTableEntry mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, part_slot, mesh, eff_mat_idx, model, lod_model);
    if (mesh.cluster_asset_bda == 0) return;

    GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    GpuBvhNode* bvh = (GpuBvhNode*)asset.bvh_bda;
    GpuBvhNode parent = bvh[job.y];
    uint child_count = max(parent.child_count, 1u);

    uint visit_sum = WaveActiveSum((lane == 0u) ? child_count : 0u);
    if (WaveIsFirstLane() && visit_sum > 0u) {
        uint dummy;
        InterlockedAdd(args[CARGS_STAT_BVH_NODES_VISITED], visit_sum, dummy);
    }
    if (lane >= child_count) return;

    uint child_idx = (parent.child_count == 0u) ? job.y : (parent.first_child_or_group + lane);
    GpuBvhNode node = bvh[child_idx];

    float3 world_c;
    float world_r;
    skinBvhNodeBounds(pc.skin_mats_bda, inst, model, node, world_c, world_r);

    // 1. Universal Skinned Node-Level Frustum Culling + 2. Subtree LOD Pruning (unskinned `lod_model`!)
    float cut_thresh = pc.error_threshold_px;
    bool alive = sphereVisibleFrustum(cam, world_c, world_r)
        && (projectErrorPixels(cam, lod_model, node.lod_sphere, node.max_error) > cut_thresh);

    // 2B. Node-Level Two-Pass Reverse-Z Hi-Z Occlusion Culling!
    bool node_occluded = alive && (pc.hiz_bda != 0) && (node.child_count > 0u)
        && sphereOccludedByHiZ(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset,
            world_c, world_r, pc.pass_mode == 0u
        );
    bool defer_node = node_occluded && (pc.pass_mode == 0u) && (pc.deferred_nodes_bda != 0);
    uint dn_cnt = WaveActiveCountBits(defer_node);
    uint dn_off = WavePrefixCountBits(defer_node);
    uint dn_base = 0u;
    if (WaveIsFirstLane() && dn_cnt > 0u) {
        InterlockedAdd(args[CARGS_BVH_DEFERRED + 3u], dn_cnt, dn_base);
        if (dn_base < pc.max_out_nodes) {
            uint last_dn = min(dn_base + dn_cnt - 1u, pc.max_out_nodes - 1u);
            publishComputeIndirect(args + CARGS_BVH_DEFERRED, last_dn, BVH_NODES_PER_WG);
        }
        uint dummy;
        InterlockedAdd(args[CARGS_STAT_BVH_HIZ_CULLED], dn_cnt, dummy);
    }
    dn_base = WaveReadLaneFirst(dn_base);
    if (defer_node) {
        uint slot = dn_base + dn_off;
        if (slot < pc.max_out_nodes) {
            ((uint4*)pc.deferred_nodes_bda)[slot] = uint4(job.x, child_idx, part_slot, 0u);
        }
        return;
    }
    if (node_occluded) return;

    // 3. Internal Node -> subgroup-coalesced descend to next BVH level via indirect compute queue!
    bool descend = alive && (node.child_count > 0u) && (pc.out_args_word != 0xFFFFFFFFu);
    uint d_cnt = WaveActiveCountBits(descend);
    uint d_off = WavePrefixCountBits(descend);
    uint d_base = 0u;
    if (WaveIsFirstLane() && d_cnt > 0u) {
        InterlockedAdd(args[pc.out_args_word + 3u], d_cnt, d_base);
        if (d_base < pc.max_out_nodes) {
            uint last_d = min(d_base + d_cnt - 1u, pc.max_out_nodes - 1u);
            publishComputeIndirect(args + pc.out_args_word, last_d, BVH_NODES_PER_WG);
        }
    }
    d_base = WaveReadLaneFirst(d_base);
    if (descend) {
        uint slot = d_base + d_off;
        if (slot < pc.max_out_nodes) {
            ((uint4*)pc.out_nodes_bda)[slot] = uint4(job.x, child_idx, part_slot, 0u);
        }
        return;
    }
    if (!alive || node.child_count > 0u) return;

    // 4. Leaf Node -> Exact UE 5.7+ Paged Watertight DAG Cut + On-Demand Streaming Page Feedback!
    if (node.first_child_or_group >= asset.group_count) return;
    GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;
    GpuClusterGroup grp = groups[node.first_child_or_group];
    if (grp.resident_page_cluster == PHYS_PAGE_INVALID) return;

    bool is_root_group = (grp.parent_error >= 1e30);
    float parent_px = projectErrorPixels(cam, lod_model, grp.bounds_sphere, grp.parent_error);
    if (!is_root_group && parent_px <= cut_thresh) return;

    uint cluster_count = grp.count_and_page & 0xFFFFu;
    uint64_t page_bda = geomPageBda(cam, grp.resident_page_cluster);
    GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
    GpuMeshlet* page_meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
    uint first_local = geomPageLocalCluster(grp.resident_page_cluster);

    uint4* cands = (uint4*)pc.out_candidates_bda;
    uint out_cand_word = (pc.pass_mode == 0u) ? CARGS_CAND_PASS1 : CARGS_CAND_PASS2;
    bool selected_any = false;

    for (uint c = 0u; c < cluster_count; ++c) {
        uint packed = grp.resident_page_cluster + c;
        GpuMeshlet m = page_meshlets[first_local + c];
        float self_px = projectErrorPixels(cam, lod_model, m.lod_sphere, m.cluster_error);
        if (self_px > cut_thresh) {
            if ((m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u) {
                emitGeomPageRequest(cam, asset.runtime_asset_id, m.flags >> 16u, self_px, false);
                // Watertight fallback: draw this streaming-leaf cluster until child page installs!
            } else {
                continue;
            }
        }

        selected_any = true;
        uint s = 0u;
        InterlockedAdd(args[out_cand_word + 3u], 1u, s);
        if (s < pc.max_candidates) {
            cands[s] = uint4(job.x, packed, 0u, part_slot);
            publishComputeIndirect(args + out_cand_word, s, 64u);
        }
    }

    if (selected_any) {
        markGeomPageUsed(cam, grp.resident_page_cluster);
        uint dummy;
        InterlockedAdd(args[CARGS_STAT_GROUPS_SELECTED], 1u, dummy);
    }
}
