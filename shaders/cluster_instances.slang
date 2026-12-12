// Main-view root cut and BVH queue seeding. Shadow views traverse after page allocation.
import common;

struct ClusterInstPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t bvh_nodes_0_bda;        // uint2[MAX_BVH_QUEUE] = (inst_idx, node_idx)
    uint64_t out_candidates_bda;     // uint4[MAX_CLUSTERS] = (inst_idx, meshlet_idx, 0, 0)
    uint64_t cluster_args_bda;       // uint[144]
    uint instance_count;
    uint max_bvh_nodes;
    uint max_candidates;
    float error_threshold_px;
};

[[vk::push_constant]] ConstantBuffer<ClusterInstPush> pc;

void processSubDag(
    uint idx,
    uint part_slot,
    GpuCamera cam,
    GpuDrawInstance inst,
    uint* args,
    inout uint local_root_clusters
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
    bool vis_main = sphereVisibleFrustum(cam, center, radius);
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

}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    if (idx >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    if (instIsTombstone(inst)) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint* args = (uint*)pc.cluster_args_bda;
    uint local_root_clusters = 0u;
    if (inst.assembly_transform_count > 0u && cam.assembly_transforms_bda != 0) {
        if (!sphereVisibleFrustum(cam, instBoundsCenterRel(inst, cam), max(inst.bounds_sphere.w, 1.0) + 1.5)) return;
        for (uint p = 0u; p < inst.assembly_transform_count; ++p) {
            processSubDag(idx, inst.assembly_transform_offset + p, cam, inst, args, local_root_clusters);
        }
    } else {
        processSubDag(idx, ASSEMBLY_PART_NONE, cam, inst, args, local_root_clusters);
    }
    uint roots = WaveActiveSum(local_root_clusters);
    if (WaveIsFirstLane() && roots > 0u) InterlockedAdd(args[CARGS_STAT_ROOT_EARLY_TERM_CL], roots);
}
