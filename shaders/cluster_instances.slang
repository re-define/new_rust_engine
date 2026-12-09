// Stage 0: Cluster DAG + 8-Way BVH Root Seeder & Coarse-LOD Shadow Cluster Emitter (`cluster_instances.slang`).
// - For each `GpuDrawInstance` backed by a baked `GpuClusterAsset` (`cluster_asset_bda != 0`):
//   1. Tests root BVH sphere against main 5-plane Reverse-Z frustum -> seeds `bvh_nodes_0[]` + `bvh_args_0`!
//   2. Tests root sphere against Near (±100m) & Far (±720m) shadow cascades -> emits LOD-appropriate
//      coarse triangle clusters directly into `shadow_near_clusters[]` / `shadow_far_clusters[]` for
//      `cluster_shadow_mesh.slang` (`VK_EXT_mesh_shader`)!
import common;

struct ClusterInstPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t bvh_nodes_0_bda;      // uint2[MAX_BVH_QUEUE] = (inst_idx, node_idx)
    uint64_t shadow_near_buf_bda;  // uint4[MAX_SHADOW_CLUSTERS] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t shadow_far_buf_bda;   // uint4[MAX_SHADOW_CLUSTERS]
    uint64_t cluster_args_bda;     // uint[64] unified indirect dispatch/draw args + telemetry!
    uint instance_count;
    uint max_bvh_nodes;
    uint max_shadow_clusters;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<ClusterInstPush> pc;

bool sphereInOrtho(float4x4 svp, float3 center, float radius, float half_extent) {
    float4 c = mul(svp, float4(center, 1.0));
    float margin = (radius / max(half_extent, 1.0)) + 0.04;
    return abs(c.x) <= (1.0 + margin) && abs(c.y) <= (1.0 + margin);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    if (idx >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    if (inst.cluster_asset_bda == 0) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuClusterAsset asset = *(GpuClusterAsset*)inst.cluster_asset_bda;
    if (asset.bvh_node_count == 0u) return;

    GpuBvhNode* bvh = (GpuBvhNode*)asset.bvh_bda;
    float4 root_local = bvh[0].bounds_sphere;
    float sc = modelMaxScale(inst.model);
    float3 center = mul(inst.model, float4(root_local.xyz, 1.0)).xyz;
    float radius = root_local.w * sc + 0.5;
    uint* args = (uint*)pc.cluster_args_bda;

    // 1. Seed Main Camera 8-Way BVH Traversal Queue (Level 0) with subgroup coalescing!
    bool vis_main = sphereVisibleFrustum(cam, center, radius);
    uint w_cnt = WaveActiveCountBits(vis_main);
    uint w_off = WavePrefixCountBits(vis_main);
    uint w_base = 0u;
    if (WaveIsFirstLane() && w_cnt > 0u) {
        InterlockedAdd(args[3], w_cnt, w_base);
        if (w_base < pc.max_bvh_nodes) {
            uint last_s = min(w_base + w_cnt - 1u, pc.max_bvh_nodes - 1u);
            publishComputeIndirect(args, last_s, BVH_NODES_PER_WG);
        }
    }
    w_base = WaveReadLaneFirst(w_base);
    if (vis_main) {
        uint slot = w_base + w_off;
        if (slot < pc.max_bvh_nodes) {
            ((uint2*)pc.bvh_nodes_0_bda)[slot] = uint2(idx, 0u);
        }
    }

    // 2. Shadow Cascades: pick coarse triangle DAG LOD (vastly fewer shadow triangles than LOD 0!)
    bool want_near = (inst.flags & 16u) != 0u && sphereInOrtho(cam.shadow_view_proj, center, radius, 100.0);
    bool want_far  = (inst.flags & 32u) != 0u && radius >= 5.0 && sphereInOrtho(cam.shadow_view_proj_far, center, radius, 720.0);
    if (!want_near && !want_far) return;

    GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;
    GpuMeshlet* meshlets = (GpuMeshlet*)asset.meshlets_bda;

    // O(1) check: if this asset has a foliage voxel-brick root, it is ALWAYS stored at `groups[group_count - 1]`!
    float voxel_cut_err = 1e30;
    if (asset.group_count > 0u) {
        GpuClusterGroup last_g = groups[asset.group_count - 1u];
        if ((last_g.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0u) {
            voxel_cut_err = last_g.geometric_error;
        }
    }

    // Exact world-space error cut matching Near (±100m @ 2048²) and Far (±720m @ 2048²)
    const float NEAR_SHADOW_ERR_M = 0.20;
    const float FAR_SHADOW_ERR_M  = 2.00;

    uint local_shadow_tris = 0u;
    uint local_near_cnt = 0u;
    uint local_far_cnt = 0u;

    for (uint g = 0u; g < asset.group_count; ++g) {
        GpuClusterGroup grp = groups[g];
        if ((grp.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0u) continue;
        float eff_parent_err = (grp.parent_error >= voxel_cut_err * 0.999) ? 1e30 : (grp.parent_error * sc);
        bool grp_near_ok = want_near && (eff_parent_err > NEAR_SHADOW_ERR_M);
        bool grp_far_ok  = want_far  && (eff_parent_err > FAR_SHADOW_ERR_M);
        if (!grp_near_ok && !grp_far_ok) continue;

        for (uint c = 0u; c < grp.cluster_count; ++c) {
            uint mid = grp.first_cluster + c;
            GpuMeshlet m = meshlets[mid];
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) continue;
            float self_err = m.cluster_error * sc;
            bool emit_near = grp_near_ok && (self_err <= NEAR_SHADOW_ERR_M);
            bool emit_far  = grp_far_ok  && (self_err <= FAR_SHADOW_ERR_M);

            if (emit_near) {
                uint s = 0;
                InterlockedAdd(args[43], 1u, s);
                if (s < pc.max_shadow_clusters) {
                    ((uint4*)pc.shadow_near_buf_bda)[s] = uint4(idx, mid, 0u, 0u);
                    publishMeshIndirect(args + 40u, s);
                    local_shadow_tris += m.triangle_count;
                    local_near_cnt += 1u;
                }
            }
            if (emit_far) {
                uint s = 0;
                InterlockedAdd(args[47], 1u, s);
                if (s < pc.max_shadow_clusters) {
                    ((uint4*)pc.shadow_far_buf_bda)[s] = uint4(idx, mid, 0u, 0u);
                    publishMeshIndirect(args + 44u, s);
                    local_shadow_tris += m.triangle_count;
                    local_far_cnt += 1u;
                }
            }
        }
    }

    uint sum_tris = WaveActiveSum(local_shadow_tris);
    uint sum_near = WaveActiveSum(local_near_cnt);
    uint sum_far  = WaveActiveSum(local_far_cnt);
    if (WaveIsFirstLane()) {
        uint dummy;
        if (sum_tris > 0u) InterlockedAdd(args[55], sum_tris, dummy);
        if (sum_near > 0u) InterlockedAdd(args[56], sum_near, dummy);
        if (sum_far  > 0u) InterlockedAdd(args[57], sum_far, dummy);
    }
}
