// Stage 0: Cluster DAG + 8-Way BVH Root Seeder & Coarse-LOD Triangle + Voxel-Brick Shadow Emitter!
// (`cluster_instances.slang`)
// - Seeds main camera BVH8 Level-0 traversal queue with subgroup coalescing.
// - Near Shadow (±100m): emits crisp coarse triangle meshlets (`shadow_near_buf`).
// - Far Shadow (±720m):
//     * Foliage assets with Multi-Level Voxel DAGs emit their coarsest `4×4×4` Voxel Brick root
//       directly into `shadow_far_bricks_buf` -> rasterized by `brick_shadow_mesh.slang` (UE 5.7 VSM Voxels!)
//     * Non-foliage structures/cliffs emit coarse triangle meshlets (`shadow_far_buf`).
import common;

struct ClusterInstPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t bvh_nodes_0_bda;        // uint2[MAX_BVH_QUEUE] = (inst_idx, node_idx)
    uint64_t shadow_near_buf_bda;    // uint4[MAX_SHADOW_CLUSTERS] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t shadow_far_buf_bda;     // uint4[MAX_SHADOW_CLUSTERS]
    uint64_t shadow_far_bricks_bda;  // uint4[MAX_BRICK_JOBS] = (inst_idx, meshlet_idx, brick_base, 0)
    uint64_t cluster_args_bda;       // uint[96]
    uint instance_count;
    uint max_bvh_nodes;
    uint max_shadow_clusters;
    uint max_shadow_bricks;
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

    // 2. Shadow Cascades
    bool want_near = (inst.flags & 16u) != 0u && sphereInOrtho(cam.shadow_view_proj, center, radius, 100.0);
    bool want_far  = (inst.flags & 32u) != 0u && radius >= 5.0 && sphereInOrtho(cam.shadow_view_proj_far, center, radius, 720.0);
    if (!want_near && !want_far) return;

    GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;
    GpuMeshlet* meshlets = (GpuMeshlet*)asset.meshlets_bda;

    // Detect Multi-Level Voxel DAG root (always stored at tail of `groups[]`)!
    bool has_voxel_root = false;
    uint coarsest_voxel_g = 0u;
    float voxel_cut_err = 1e30;
    if (asset.group_count > 0u) {
        GpuClusterGroup tail = groups[asset.group_count - 1u];
        if ((tail.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0u) {
            has_voxel_root = true;
            coarsest_voxel_g = asset.group_count - 1u;
            // Walk back across up to 3 voxel hierarchy levels to find fine-voxel handoff error!
            for (int k = int(asset.group_count) - 1; k >= max(0, int(asset.group_count) - 4); --k) {
                GpuClusterGroup vg = groups[uint(k)];
                if ((vg.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0u) {
                    voxel_cut_err = min(voxel_cut_err, vg.geometric_error);
                } else {
                    break;
                }
            }
        }
    }

    // UE 5.7 VSM Voxels: For Far Shadow Cascade (±720m), foliage with a Multi-Level Voxel DAG emits
    // its ultra-compact coarsest `4×4×4` Voxel Brick root directly into `brick_shadow_mesh.slang`!
    bool far_via_voxels = want_far && has_voxel_root && pc.shadow_far_bricks_bda != 0;
    if (far_via_voxels) {
        GpuClusterGroup vg = groups[coarsest_voxel_g];
        uint mid = vg.first_cluster;
        GpuMeshlet vm = meshlets[mid];
        uint brick_count = vm.vertex_count;
        uint wg_count = (brick_count + 7u) / 8u;
        uint bslot = 0u;
        InterlockedAdd(args[75], wg_count, bslot);
        uint4* sb = (uint4*)pc.shadow_far_bricks_bda;
        for (uint g = 0u; g < wg_count; ++g) {
            uint s = bslot + g;
            if (s < pc.max_shadow_bricks) {
                sb[s] = uint4(idx, mid, g * 8u, 0u);
            }
        }
        if (bslot < pc.max_shadow_bricks && wg_count > 0u) {
            uint last_b = min(bslot + wg_count - 1u, pc.max_shadow_bricks - 1u);
            publishMeshIndirect(args + 72u, last_b);
        }
        uint dummy;
        InterlockedAdd(args[59], brick_count, dummy); // shadow_far_bricks
    }

    bool need_tri_far = want_far && !far_via_voxels;
    if (!want_near && !need_tri_far) return;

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
        bool grp_far_ok  = need_tri_far && (eff_parent_err > FAR_SHADOW_ERR_M);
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
