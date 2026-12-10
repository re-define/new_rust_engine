// Stage 0: Unified Tri+Voxel Cluster DAG + 8-Way BVH Root Seeder, ProxyOnly Root-Voxel Fast-Path & Shadow Emitter
// (`cluster_instances.slang`) — Official UE Nanite Skinning + Unified DAG Voxels!
// - Uses `skinBvhNodeBounds` for exact skinned root frustum culling (zero swaying foliage clip!).
// - ProxyOnly Far-Chunk Fast-Path (`(inst.flags & 8u) != 0u && has_voxel_root`): skips ALL 4 BVH8
//   traversal levels and emits the DAG's root SGGX Voxel Clusters straight into `out_candidates_bda`!
// - Far Shadow (±720m): detects ALL unified DAG root Voxel Clusters (`GROUP_FLAG_VOXEL_REPLACEMENT`
//   + `MESHLET_FLAG_VOXEL_BRICKS`) directly -> emits into `shadow_far_bricks_buf` (`brick_shadow_mesh`)!
// - Near Shadow (±100m): emits crisp coarse triangle clusters just below the voxel transition!
import common;

struct ClusterInstPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t bvh_nodes_0_bda;        // uint2[MAX_BVH_QUEUE] = (inst_idx, node_idx)
    uint64_t out_candidates_bda;     // uint4[MAX_CLUSTERS] = (inst_idx, meshlet_idx, packed_fade, 0)
    uint64_t shadow_near_buf_bda;    // uint4[MAX_SHADOW_CLUSTERS] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t shadow_far_buf_bda;     // uint4[MAX_SHADOW_CLUSTERS]
    uint64_t shadow_far_bricks_bda;  // uint4[MAX_BRICK_JOBS] = (inst_idx, meshlet_idx, brick_base, 0)
    uint64_t cluster_args_bda;       // uint[128]
    uint instance_count;
    uint max_bvh_nodes;
    uint max_candidates;
    uint max_shadow_clusters;
    uint max_shadow_bricks;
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
    float3 center;
    float radius;
    skinBvhNodeBounds(pc.skin_mats_bda, inst, bvh[0], center, radius);
    float sc = modelMaxScale(inst.model);
    uint* args = (uint*)pc.cluster_args_bda;

    bool vis_main  = sphereVisibleFrustum(cam, center, radius);
    bool want_near = (inst.flags & 16u) != 0u && sphereInOrtho(cam.shadow_view_proj, center, radius, 100.0);
    bool want_far  = (inst.flags & 32u) != 0u && radius >= 5.0 && sphereInOrtho(cam.shadow_view_proj_far, center, radius, 720.0);

    GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;
    GpuMeshlet* meshlets = (GpuMeshlet*)asset.meshlets_bda;

    // Detect unified DAG root SGGX Voxel Clusters (used by BOTH ProxyOnly Main-Camera fast-path & Far-Cascade VSM!)
    bool is_proxy_inst = (inst.flags & 8u) != 0u;
    bool need_voxel_scan = (asset.voxel_cluster_count > 0u) && ((vis_main && is_proxy_inst) || want_near || want_far);
    bool has_voxel_root = false;
    float min_voxel_err = 1e30;
    if (need_voxel_scan) {
        for (uint g = 0u; g < asset.group_count; ++g) {
            GpuClusterGroup grp = groups[g];
            if ((grp.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0u) {
                min_voxel_err = min(min_voxel_err, grp.geometric_error);
                if (grp.parent_error >= 1e30 && (grp.flags & GROUP_FLAG_RESIDENT) != 0u) {
                    has_voxel_root = true;
                }
            }
        }
    }

    // 1A. ProxyOnly Far-Chunk Fast-Path: bypass ALL 4 BVH8 traversal levels and evaluate an exact
    //     screen-space SGGX Voxel DAG cut directly across `GROUP_FLAG_VOXEL_REPLACEMENT` groups!
    //     - At 660m–1100m (near ProxyOnly boundary): picks the fine SGGX voxel clusters (~1px conifer silhouettes!)
    //     - At 1400m–2050m (far horizon): cuts seamlessly up to the coarsest root SGGX voxel clusters!
    //     - Clamped to the finest voxel level (`is_finest_voxel`) so ProxyOnly NEVER drops to triangles!
    bool main_via_proxy_voxels = vis_main && is_proxy_inst && has_voxel_root && (pc.out_candidates_bda != 0);
    uint local_proxy_voxels = 0u;
    if (main_via_proxy_voxels) {
        const float PROXY_VOXEL_THRESH_PX = 1.65;
        uint4* cands = (uint4*)pc.out_candidates_bda;
        for (uint g = 0u; g < asset.group_count; ++g) {
            GpuClusterGroup grp = groups[g];
            if ((grp.flags & GROUP_FLAG_VOXEL_REPLACEMENT) == 0u
                || (grp.flags & GROUP_FLAG_RESIDENT) == 0u)
            {
                continue;
            }
            float parent_px = projectErrorPixels(cam, inst.model, grp.bounds_sphere, grp.parent_error);
            if (parent_px <= PROXY_VOXEL_THRESH_PX) continue;
            bool is_finest_voxel = (grp.geometric_error <= min_voxel_err * 1.05);
            for (uint c = 0u; c < grp.cluster_count; ++c) {
                uint mid = grp.first_cluster + c;
                GpuMeshlet vm = meshlets[mid];
                if ((vm.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0u) continue;
                float self_px = projectErrorPixels(cam, inst.model, vm.lod_sphere, vm.cluster_error);
                if (!is_finest_voxel && self_px > PROXY_VOXEL_THRESH_PX) continue;
                uint s = 0u;
                InterlockedAdd(args[19], 1u, s);
                if (s < pc.max_candidates) {
                    cands[s] = uint4(idx, mid, 0xFFFF0000u, 0u);
                    publishComputeIndirect(args + 16u, s, 64u);
                    local_proxy_voxels += 1u;
                }
            }
        }
    }
    uint sum_proxy_voxels = WaveActiveSum(local_proxy_voxels);
    if (WaveIsFirstLane() && sum_proxy_voxels > 0u) {
        uint dummy;
        InterlockedAdd(args[90], sum_proxy_voxels, dummy);
    }

    // 1B. Full-Detail & Non-Voxel Instances -> Seed Main Camera 8-Way BVH Traversal Queue (Level 0)!
    bool seed_bvh = vis_main && !main_via_proxy_voxels;
    uint w_cnt = WaveActiveCountBits(seed_bvh);
    uint w_off = WavePrefixCountBits(seed_bvh);
    uint w_base = 0u;
    if (WaveIsFirstLane() && w_cnt > 0u) {
        InterlockedAdd(args[3], w_cnt, w_base);
        if (w_base < pc.max_bvh_nodes) {
            uint last_s = min(w_base + w_cnt - 1u, pc.max_bvh_nodes - 1u);
            publishComputeIndirect(args, last_s, BVH_NODES_PER_WG);
        }
    }
    w_base = WaveReadLaneFirst(w_base);
    if (seed_bvh) {
        uint slot = w_base + w_off;
        if (slot < pc.max_bvh_nodes) {
            ((uint2*)pc.bvh_nodes_0_bda)[slot] = uint2(idx, 0u);
        }
    }

    // 2. Shadow Cascades
    if (!want_near && !want_far) return;

    // UE 5.7 VSM Nanite Voxels: Far-Cascade (±720m) foliage emits ALL root Voxel Clusters directly!
    bool far_via_voxels = want_far && has_voxel_root && pc.shadow_far_bricks_bda != 0;
    if (far_via_voxels) {
        for (uint g = 0u; g < asset.group_count; ++g) {
            GpuClusterGroup grp = groups[g];
            if ((grp.flags & GROUP_FLAG_VOXEL_REPLACEMENT) == 0u || grp.parent_error < 1e30) continue;
            for (uint c = 0u; c < grp.cluster_count; ++c) {
                uint mid = grp.first_cluster + c;
                GpuMeshlet vm = meshlets[mid];
                if ((vm.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0u) continue;
                uint brick_count = vm.vertex_count;
                uint wg_count = (brick_count + 7u) / 8u;
                uint bslot = 0u;
                InterlockedAdd(args[75], wg_count, bslot);
                uint4* sb = (uint4*)pc.shadow_far_bricks_bda;
                for (uint w = 0u; w < wg_count; ++w) {
                    uint s = bslot + w;
                    if (s < pc.max_shadow_bricks) {
                        sb[s] = uint4(idx, mid, w * 8u, 0u);
                    }
                }
                if (bslot < pc.max_shadow_bricks && wg_count > 0u) {
                    uint last_b = min(bslot + wg_count - 1u, pc.max_shadow_bricks - 1u);
                    publishMeshIndirect(args + 72u, last_b);
                }
                uint dummy;
                InterlockedAdd(args[59], brick_count, dummy);
            }
        }
    }

    bool need_tri_far = want_far && !far_via_voxels;
    if (!want_near && !need_tri_far) return;

    const float NEAR_SHADOW_ERR_M = 0.22;
    const float FAR_SHADOW_ERR_M  = 2.00;
    uint local_shadow_tris = 0u;
    uint local_near_cnt = 0u;
    uint local_far_cnt = 0u;

    for (uint g = 0u; g < asset.group_count; ++g) {
        GpuClusterGroup grp = groups[g];
        if ((grp.flags & GROUP_FLAG_VOXEL_REPLACEMENT) != 0u) continue;
        float eff_parent_err = (has_voxel_root && grp.parent_error >= min_voxel_err * 0.98)
            ? 1e30
            : (grp.parent_error * sc);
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
