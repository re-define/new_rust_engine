// Stage 1: Deadlock-Free 8-Way Level-by-Level Indirect BVH Traversal + Crack-Free Nanite DAG Cut
// (`cluster_bvh.slang`, inspired by UE 5.7 Nanite + `render_lab/shaders/geometry/bvh.slang`).
// - Dispatched via `vkCmdDispatchIndirect` for levels `0..3` (`8^4 = 4,096` DAG groups/mesh!)
// - `numthreads(64, 1, 1)` = 8 BVH nodes/workgroup × 8 parallel child lanes/node (zero divergence!)
// - Performs:
//   1. Child 5-plane Reverse-Z Frustum culling
//   2. Subtree LOD Error Pruning (`projectErrorPixels(node.max_error) <= threshold`)
//   3. Leaf `GpuClusterGroup` Residency Check + GPU 64 KiB Streaming Feedback emission
//   4. Exact Crack-Free Nanite DAG Cut + Smooth UE 5.7 Foliage Triangle<->Voxel Dither Weighting!
import common;

struct ClusterBvhPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t in_nodes_bda;          // uint2[] = (inst_idx, node_idx)
    uint64_t out_nodes_bda;         // uint2[] for next BVH level
    uint64_t out_candidates_bda;    // uint4[] = (inst_idx, meshlet_idx, packed_fade, 0)
    uint64_t cluster_args_bda;      // uint[64]
    uint64_t feedback_bda;          // uint[32] GPU page demand mask
    uint in_args_word;              // 0, 4, 8, or 12
    uint out_args_word;             // 4, 8, 12, or 0xFFFFFFFF if last level
    uint max_out_nodes;
    uint max_candidates;
    float error_threshold_px;       // e.g. 1.35 px for crisp high-precision DAG cut!
    uint _pad0;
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
    if (inst.cluster_asset_bda == 0) return;

    GpuClusterAsset asset = *(GpuClusterAsset*)inst.cluster_asset_bda;
    GpuBvhNode* bvh = (GpuBvhNode*)asset.bvh_bda;
    GpuBvhNode parent = bvh[job.y];
    uint child_count = max(parent.child_count, 1u);

    uint visit_sum = WaveActiveSum((lane == 0u) ? child_count : 0u);
    if (WaveIsFirstLane() && visit_sum > 0u) {
        uint dummy;
        InterlockedAdd(args[48], visit_sum, dummy); // bvh_nodes_visited
    }
    if (lane >= child_count) return;

    // Single-group asset has its leaf right at root (`parent.child_count == 0`)
    uint child_idx = (parent.child_count == 0u) ? job.y : (parent.first_child_or_group + lane);
    GpuBvhNode node = bvh[child_idx];

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float sc = modelMaxScale(inst.model);
    float3 world_c = mul(inst.model, float4(node.bounds_sphere.xyz, 1.0)).xyz;
    float world_r = node.bounds_sphere.w * sc + 0.35;

    // 1. Node-level Frustum Culling + 2. Subtree LOD Pruning
    bool is_foliage = (inst.flags & 1u) != 0u;
    float prune_thresh = is_foliage ? (pc.error_threshold_px * 0.80) : pc.error_threshold_px;
    bool alive = sphereVisibleFrustum(cam, world_c, world_r)
        && (projectErrorPixels(cam, inst.model, node.lod_sphere, node.max_error) > prune_thresh);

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

    // 4. Leaf Node -> Evaluate Crack-Free Nanite DAG Cut on `GpuClusterGroup`!
    if (node.first_child_or_group >= asset.group_count) return;
    GpuClusterGroup grp = ((GpuClusterGroup*)asset.groups_bda)[node.first_child_or_group];

    // Streaming Virtual Geometry page demand feedback & residency gate!
    if (grp.page_unit_id != 0xFFFFFFFFu && pc.feedback_bda != 0) {
        uint bit = grp.page_unit_id & 127u;
        uint* fb = (uint*)pc.feedback_bda;
        InterlockedOr(fb[28u + (bit / 32u)], 1u << (bit % 32u));
        uint dummy;
        InterlockedAdd(fb[11], 1u, dummy);
    }
    if ((grp.flags & GROUP_FLAG_RESIDENT) == 0u) return;

    // Exact Crack-Free Nanite DAG Cut (Karis SIGGRAPH 2021):
    // `parent_px` is evaluated on `grp.bounds_sphere` & `grp.parent_error` (shared bit-for-bit with
    // parent clusters' `(lod_sphere, cluster_error)`!), while `self_px` is evaluated per cluster `m`
    // on `m.lod_sphere` & `m.cluster_error` (shared bit-for-bit with child group's `(bounds_sphere, parent_error)`!)!
    float parent_px = projectErrorPixels(cam, inst.model, grp.bounds_sphere, grp.parent_error);
    float f_thresh = pc.error_threshold_px * 1.15;
    float hi_f = 1.0;
    if (is_foliage) {
        hi_f = (grp.parent_error >= 1e30) ? 1.0 : smoothstep(0.82 * f_thresh, 1.18 * f_thresh, parent_px);
        if (hi_f <= 0.002) return;
    } else {
        if (parent_px <= pc.error_threshold_px) return;
    }

    GpuMeshlet* meshlets = (GpuMeshlet*)asset.meshlets_bda;
    uint4* cands = (uint4*)pc.out_candidates_bda;
    bool selected_any = false;

    for (uint c = 0u; c < grp.cluster_count; ++c) {
        uint mid = grp.first_cluster + c;
        GpuMeshlet m = meshlets[mid];
        float self_px = projectErrorPixels(cam, inst.model, m.lod_sphere, m.cluster_error);

        uint packed_fade = 0xFFFF0000u; // opaque [0.0, 1.0]
        if (is_foliage) {
            float lo_f = (m.cluster_error <= 0.0) ? 0.0 : smoothstep(0.82 * f_thresh, 1.18 * f_thresh, self_px);
            if (lo_f >= 0.998 || lo_f >= hi_f) continue;
            uint lo_u = uint(saturate(lo_f) * 65535.0 + 0.5);
            uint hi_u = uint(saturate(hi_f) * 65535.0 + 0.5);
            packed_fade = (hi_u << 16u) | lo_u;
        } else {
            if (self_px > pc.error_threshold_px) continue;
        }

        selected_any = true;
        uint s = 0;
        InterlockedAdd(args[19], 1u, s);
        if (s < pc.max_candidates) {
            cands[s] = uint4(job.x, mid, packed_fade, 0u);
            publishComputeIndirect(args + 16u, s, 64u);
        }
    }

    if (selected_any) {
        uint dummy;
        InterlockedAdd(args[49], 1u, dummy); // dag_groups_selected
    }
}
