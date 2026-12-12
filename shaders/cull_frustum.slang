// GPU-Driven Two-Pass Hi-Z Occlusion + Frustum + Dual-Cascade Shadow Culling + Cluster-LOD Demand Feedback!
// Consumes slim 96-byte persistent `GpuOnly` `GpuDrawInstance` + `GpuMeshTableEntry`!
import common;

struct IndirectDrawCmd {
    uint index_count;
    uint instance_count;
    uint first_index;
    int  vertex_offset;
    uint first_instance;
};

struct CullPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t indirect_main_bda;
    uint64_t indirect_near_bda;
    uint64_t indirect_far_bda;
    uint64_t visible_main_bda;
    uint64_t visible_near_bda;
    uint64_t visible_far_bda;
    uint64_t hiz_bda;
    uint64_t deferred_occ_bda;
    uint64_t stats_bda;
    uint instance_count;
    uint hiz_width;
    uint hiz_height;
    uint hiz_footer_offset;
    uint pass_mode;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<CullPush> pc;

bool sphereInOrthoCascade(float4x4 svp, float3 center, float radius, float half_extent) {
    float4 c = mul(svp, float4(center, 1.0));
    float margin = (radius / max(half_extent, 1.0)) + 0.04;
    return abs(c.x) <= (1.0 + margin) && abs(c.y) <= (1.0 + margin);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint* stats = (uint*)pc.stats_bda;
    uint* deferred = (uint*)pc.deferred_occ_bda;

    if (pc.pass_mode == 1u) {
        uint def_count = stats[5];
        if (tid.x >= def_count) return;
        uint idx = deferred[tid.x];
        GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
        float3 center = instBoundsCenterRel(inst, cam);
        float hiz_radius = max(inst.bounds_sphere.w, 1.0);

        if (!sphereOccludedByHiZ(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset,
            center, hiz_radius, false
        )) {
            IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_main_bda;
            uint* vis = (uint*)pc.visible_main_bda;
            uint slot = 0;
            InterlockedAdd(cmds[instBatchIdx(inst)].instance_count, 1u, slot);
            vis[instBatchBase(inst) + slot] = idx;
            uint dummy;
            InterlockedAdd(stats[2], 1u, dummy);
        }
        return;
    }

    uint idx = tid.x;
    if (idx >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    if (instIsTombstone(inst)) return;
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    uint flags = instFlags(inst);

    if (inst.assembly_transform_count > 0u || mesh.cluster_asset_bda != 0) return;

    float3 center = instBoundsCenterRel(inst, cam);
    float radius = max(inst.bounds_sphere.w, 1.5) + 1.25;
    uint b = instBatchIdx(inst);
    uint base_off = instBatchBase(inst);

    // 1. Main Camera Frustum + Pass-1 Hi-Z Occlusion Culling
    if (sphereVisibleFrustum(cam, center, radius)) {
        uint dummy;
        InterlockedAdd(stats[0], 1u, dummy);

        float hiz_radius = max(inst.bounds_sphere.w, 1.0);
        if (sphereOccludedByHiZ(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset,
            center, hiz_radius, true
        )) {
            uint dslot = 0;
            InterlockedAdd(stats[5], 1u, dslot);
            if (dslot < pc.instance_count) {
                deferred[dslot] = idx;
            }
            InterlockedAdd(stats[1], 1u, dummy);
        } else {
            IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_main_bda;
            uint* vis = (uint*)pc.visible_main_bda;
            uint slot = 0;
            InterlockedAdd(cmds[b].instance_count, 1u, slot);
            vis[base_off + slot] = idx;
        }
    }

    // 2. All VSM clipmaps, conservatively bounded by the distant cascade
    if ((flags & INST_FLAG_CAST_SHADOW_NEAR) != 0u
        && sphereInOrthoCascade(cam.shadow_view_proj_far, center, radius, cam.shadow_cascade_params.y)) {
        IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_near_bda;
        uint* vis = (uint*)pc.visible_near_bda;
        uint slot = 0;
        InterlockedAdd(cmds[b].instance_count, 1u, slot);
        vis[base_off + slot] = idx;
        uint dummy;
        InterlockedAdd(stats[3], 1u, dummy);
    }

    // 3. Shadow Cascade 1 (Far)
    if ((flags & INST_FLAG_CAST_SHADOW_FAR) != 0u
        && sphereInOrthoCascade(cam.shadow_view_proj_far, center, radius, cam.shadow_cascade_params.y)) {
        IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_far_bda;
        uint* vis = (uint*)pc.visible_far_bda;
        uint slot = 0;
        InterlockedAdd(cmds[b].instance_count, 1u, slot);
        vis[base_off + slot] = idx;
        uint dummy;
        InterlockedAdd(stats[4], 1u, dummy);
    }
}
