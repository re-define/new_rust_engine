// Frustum and two-phase Hi-Z for traditional indexed draws.
import core.common;

struct CullPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t indirect_main_bda;
    uint64_t visible_main_bda;
    uint64_t hiz_bda;
    uint64_t deferred_occ_bda;
    uint64_t stats_bda;
    uint64_t draw_groups_bda;
    uint dyn_count;
    uint hiz_width;
    uint hiz_height;
    uint hiz_footer_offset;
    uint pass_mode;
    uint static_low;
};

[[vk::push_constant]] ConstantBuffer<CullPush> pc;

void appendDraw(uint64_t draws, uint64_t visible, GpuDrawInstance inst, uint idx) {
    IndirectDrawCmd* cmds = (IndirectDrawCmd*)draws;
    uint slot;
    uint2 draw = indexedDraw(pc.draw_groups_bda, inst);
    InterlockedAdd(cmds[draw.x].instance_count, 1u, slot);
    // Count each indirect instance once. Wave-coalesce indexed triangle stats.
    uint tris = WaveActiveSum(cmds[draw.x].index_count / 3u);
    if (WaveIsFirstLane() && tris > 0u) InterlockedAdd(((uint*)pc.stats_bda)[FB_INDEXED_TRIS], tris);
    uint segments = 1u + (cmds[draw.x].index_count - 1u) / (3u << VIS_INDEXED_PRIM_BITS);
    uint first = draw.y + slot * segments;
    for (uint s=0u; s<segments; ++s)
        ((uint*)visible)[first+s] = idx | (s << (30u - VIS_DIRECT_PRIM_BITS));
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint* stats = (uint*)pc.stats_bda;
    uint* deferred = (uint*)pc.deferred_occ_bda;

    if (pc.pass_mode == 1u) {
        uint def_count = stats[FB_HIZ_DEFERRED];
        if (tid.x >= def_count) return;
        uint idx = deferred[tid.x];
        GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
        float3 center = instBoundsCenterRel(inst, cam);
        float hiz_radius = max(inst.bounds_sphere.w, 1.0);

        if (!sphereOccludedByHiZ(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset,
            center, hiz_radius, false
        )) {
            appendDraw(pc.indirect_main_bda, pc.visible_main_bda, inst, idx);
            uint n = WaveActiveCountBits(true);
            if (WaveIsFirstLane()) {
                uint dummy;
                InterlockedAdd(stats[FB_HIZ_RECOVERED], n, dummy);
            }
        }
        return;
    }

    uint static_count = GPU_MAX_INSTANCES - pc.static_low;
    uint total = pc.dyn_count + static_count;
    if (tid.x >= total) return;
    uint idx = (tid.x < pc.dyn_count) ? tid.x : (pc.static_low + (tid.x - pc.dyn_count));

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    if (inst.bounds_sphere.w < 0.0) return;
    GpuMeshTableEntry mesh = instMesh(inst, cam);

    if (instAssemblyCount(inst) > 0u || mesh.cluster_asset_bda != 0) return;

    float3 center = instBoundsCenterRel(inst, cam);
    float radius = max(inst.bounds_sphere.w, 1.5) + 1.25;

    // 1. Main Camera Frustum + Pass-1 Hi-Z Occlusion Culling (wave-coalesced stats & deferrals)
    if (sphereVisibleFrustum(cam, center, radius)) {
        uint vis_cnt = WaveActiveCountBits(true);
        if (WaveIsFirstLane()) {
            uint dummy;
            InterlockedAdd(stats[FB_FRUSTUM_VISIBLE], vis_cnt, dummy);
        }

        float hiz_radius = max(inst.bounds_sphere.w, 1.0);
        if (sphereOccludedByHiZ(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset,
            center, hiz_radius, true
        )) {
            uint def_cnt = WaveActiveCountBits(true);
            uint def_pref = WavePrefixCountBits(true);
            uint def_base = 0u;
            if (WaveIsFirstLane()) InterlockedAdd(stats[FB_HIZ_DEFERRED], def_cnt, def_base);
            uint dslot = WaveReadLaneFirst(def_base) + def_pref;
            if (dslot < total) {
                deferred[dslot] = idx;
            }
        } else {
            appendDraw(pc.indirect_main_bda, pc.visible_main_bda, inst, idx);
        }
    }
}
