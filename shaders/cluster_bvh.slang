// Stage 1: Adaptive Multi-Level 8-Way Indirect BVH Traversal + Node-Level Hi-Z Occlusion Culling
// + Live Streaming Page Residency Ancestor-Closed Gating + Crack-Free Unified Tri+Voxel DAG Cut!
// (`cluster_bvh.slang`) — Official UE Nanite Skinning (`SkinNodeBounds`) + Unified Mixed DAG!
import common;

struct ClusterBvhPush {
    uint64_t camera_bda;            // 0
    uint64_t instances_bda;         // 8
    uint64_t skin_mats_bda;         // 16
    uint64_t in_nodes_bda;          // 24: uint2[] = (inst_idx, node_idx)
    uint64_t out_nodes_bda;         // 32: uint2[] for next BVH level
    uint64_t out_candidates_bda;    // 40: uint4[] = (inst_idx, meshlet_idx, packed_fade, 0)
    uint64_t cluster_args_bda;      // 48: uint[128]
    uint64_t feedback_bda;          // 56: uint[32] GPU page demand mask
    uint64_t hiz_bda;               // 64: Flat Reverse-Z Hi-Z pyramid for Node-Level Hi-Z Culling!
    uint64_t deferred_nodes_bda;    // 72: uint2[] occluded internal/leaf BVH nodes deferred to Pass 2!
    uint in_args_word;              // 80
    uint out_args_word;             // 84 (0xFFFFFFFF if last level)
    uint max_out_nodes;             // 88
    uint max_candidates;            // 92
    float error_threshold_px;       // 96
    uint hiz_width;                 // 100
    uint hiz_height;                // 104
    uint hiz_footer_offset;         // 108
    uint pass_mode;                 // 112 (0 = Pass 1 Prev-Hi-Z, 1 = Pass 2 Cur-Hi-Z Recovery)
    uint _pad0;                     // 116 -> total 120B (<= 128B!)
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

    uint2 job = ((uint2*)pc.in_nodes_bda)[node_job_idx];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
    if (instIsTombstone(inst)) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    if (mesh.cluster_asset_bda == 0) return;

    GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    GpuBvhNode* bvh = (GpuBvhNode*)asset.bvh_bda;
    GpuBvhNode parent = bvh[job.y];
    uint child_count = max(parent.child_count, 1u);

    uint visit_sum = WaveActiveSum((lane == 0u) ? child_count : 0u);
    if (WaveIsFirstLane() && visit_sum > 0u) {
        uint dummy;
        InterlockedAdd(args[48], visit_sum, dummy);
    }
    if (lane >= child_count) return;

    uint child_idx = (parent.child_count == 0u) ? job.y : (parent.first_child_or_group + lane);
    GpuBvhNode node = bvh[child_idx];

    float4x4 model = instModelRel(inst, cam);
    float3 world_c;
    float world_r;
    skinBvhNodeBounds(pc.skin_mats_bda, cam, inst, node, world_c, world_r);

    // 1. Skinned Node-Level Frustum Culling + 2. Subtree LOD Pruning
    bool is_foliage = (instFlags(inst) & 1u) != 0u;
    float prune_thresh = is_foliage ? (pc.error_threshold_px * 0.80) : pc.error_threshold_px;
    bool alive = sphereVisibleFrustum(cam, world_c, world_r)
        && (projectErrorPixels(cam, model, node.lod_sphere, node.max_error) > prune_thresh);

    // 2B. Node-Level Two-Pass Reverse-Z Hi-Z Occlusion Culling!
    // Prunes entire occluded BVH8 subtrees before expanding children; Pass-1 occluded nodes defer
    // to `deferred_nodes_bda` and recover cleanly in Pass 2 against Current-Frame Hi-Z (ZERO popping!).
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
        InterlockedAdd(args[115], dn_cnt, dn_base);
        if (dn_base < pc.max_out_nodes) {
            uint last_dn = min(dn_base + dn_cnt - 1u, pc.max_out_nodes - 1u);
            publishComputeIndirect(args + 112u, last_dn, BVH_NODES_PER_WG);
        }
        uint dummy;
        InterlockedAdd(args[116], dn_cnt, dummy); // bvh_nodes_hiz_culled
    }
    dn_base = WaveReadLaneFirst(dn_base);
    if (defer_node) {
        uint slot = dn_base + dn_off;
        if (slot < pc.max_out_nodes) {
            ((uint2*)pc.deferred_nodes_bda)[slot] = uint2(job.x, child_idx);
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
            ((uint2*)pc.out_nodes_bda)[slot] = uint2(job.x, child_idx);
        }
        return;
    }
    if (!alive || node.child_count > 0u) return;

    // 4. Leaf Node -> Evaluate Crack-Free Unified Tri+Voxel Nanite DAG Cut + Streaming Residency Gating!
    if (node.first_child_or_group >= asset.group_count) return;
    GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;
    GpuClusterGroup grp = groups[node.first_child_or_group];

    if (grp.page_unit_id != 0xFFFFFFFFu && pc.feedback_bda != 0) {
        uint bit = grp.page_unit_id & 127u;
        uint* fb = (uint*)pc.feedback_bda;
        InterlockedOr(fb[28u + (bit / 32u)], 1u << (bit % 32u));
        uint dummy;
        InterlockedAdd(fb[11], 1u, dummy);
    }

    // Live `FFixupChunk`-style ancestor-closed streaming residency check:
    // - Root groups (`parent_error >= 1e30`) are ALWAYS resident.
    // - Non-root paged groups require BOTH static `GROUP_FLAG_RESIDENT` AND live page residency!
    // - If a finer child group is NOT resident yet, clamp this parent group as a leaf (`force_leaf`)
    //   so geometry NEVER develops holes while streaming pages from disk!
    bool is_root_group = (grp.parent_error >= 1e30);
    bool grp_resident = ((grp.flags & GROUP_FLAG_RESIDENT) != 0u)
        && (is_root_group || isPageUnitResident(cam, grp.page_unit_id));
    if (!grp_resident) return;

    bool finer_not_resident = false;
    if (grp.finer_group_hint < asset.group_count) {
        GpuClusterGroup finer = groups[grp.finer_group_hint];
        finer_not_resident = !isPageUnitResident(cam, finer.page_unit_id);
    }

    float parent_px = projectErrorPixels(cam, model, grp.bounds_sphere, grp.parent_error);
    float f_thresh = pc.error_threshold_px * 1.15;
    float hi_f = 1.0;
    if (is_foliage) {
        hi_f = is_root_group ? 1.0 : smoothstep(0.82 * f_thresh, 1.18 * f_thresh, parent_px);
        if (hi_f <= 0.002) return;
    } else {
        if (parent_px <= pc.error_threshold_px) return;
    }

    GpuMeshlet* meshlets = (GpuMeshlet*)asset.meshlets_bda;
    uint4* cands = (uint4*)pc.out_candidates_bda;
    uint out_cand_word = (pc.pass_mode == 0u) ? 16u : 20u;
    bool selected_any = false;

    for (uint c = 0u; c < grp.cluster_count; ++c) {
        uint mid = grp.first_cluster + c;
        GpuMeshlet m = meshlets[mid];
        float self_px = projectErrorPixels(cam, model, m.lod_sphere, m.cluster_error);

        uint packed_fade = 0xFFFF0000u;
        if (!finer_not_resident) {
            if (is_foliage) {
                float lo_f = (m.cluster_error <= 0.0) ? 0.0 : smoothstep(0.82 * f_thresh, 1.18 * f_thresh, self_px);
                if (lo_f >= 0.998 || lo_f >= hi_f) continue;
                uint lo_u = uint(saturate(lo_f) * 65535.0 + 0.5);
                uint hi_u = uint(saturate(hi_f) * 65535.0 + 0.5);
                packed_fade = (hi_u << 16u) | lo_u;
            } else {
                if (self_px > pc.error_threshold_px) continue;
            }
        }

        selected_any = true;
        uint s = 0;
        InterlockedAdd(args[out_cand_word + 3u], 1u, s);
        if (s < pc.max_candidates) {
            cands[s] = uint4(job.x, mid, packed_fade, 0u);
            publishComputeIndirect(args + out_cand_word, s, 64u);
        }
    }

    if (selected_any) {
        uint dummy;
        InterlockedAdd(args[49], 1u, dummy);
    }
}
