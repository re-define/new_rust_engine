// One entry per (indexed instance, dirty clipmap). Far casters use the
// identical receiver mask as the root test of the cluster hierarchy.
import core.common;
import shadow.shadow_views;

struct IndexedShadowPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t frame_bda;
    uint64_t mapping_bda;
    uint64_t wanted_bda;
    uint64_t indirect_near_bda;
    uint64_t indirect_far_bda;
    uint64_t visible_near_bda;
    uint64_t visible_far_bda;
    uint64_t draw_groups_bda;
    uint dyn_count;
    uint static_low;
};
[[vk::push_constant]] ConstantBuffer<IndexedShadowPush> pc;

[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint total = pc.dyn_count + (GPU_MAX_INSTANCES - pc.static_low);
    if (tid.x >= total) return;
    uint idx = (tid.x < pc.dyn_count) ? tid.x : (pc.static_low + (tid.x - pc.dyn_count));
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    if (inst.bounds_sphere.w < 0.0) return;
    uint flags = instFlags(inst);
    if (instAssemblyCount(inst) != 0u ||
        (flags & (INST_FLAG_CAST_SHADOW_NEAR | INST_FLAG_CAST_SHADOW_FAR)) == 0u) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    if (instMesh(inst,cam).cluster_asset_bda != 0) return;
    float3 center = instBoundsCenterRel(inst,cam);
    // Match the conservative deformation padding of the two raster paths.
    uint2 draw = indexedDraw(pc.draw_groups_bda,inst);
    uint batch = draw.x;
    uint base = draw.y;
    if ((flags & INST_FLAG_CAST_SHADOW_FAR) != 0u &&
        touchesFarReceiver(pc.wanted_bda,cam,center,(max(inst.bounds_sphere.w,1.5)+1.25).xx)) {
        uint dst;
        InterlockedAdd(((IndirectDrawCmd*)pc.indirect_far_bda)[batch].instance_count,1u,dst);
        ((uint*)pc.visible_far_bda)[base+dst] = idx << 3u;
    }
    if ((flags & INST_FLAG_CAST_SHADOW_NEAR) == 0u) return;
    GpuVsmFrame frame = *(GpuVsmFrame*)pc.frame_bda;
    uint64_t* masks = (uint64_t*)(pc.mapping_bda + uint64_t(VSM_TOTAL_PAGES * 4u));
    uint offset = vsmDynamic(inst) ? 2u*VSM_LEVELS : VSM_LEVELS;
    float2 xy = mul(frame.world_to_sun,float4(center + cam.camera_world_pos.xyz,1.0)).xy;
    float radius = max(inst.bounds_sphere.w,0.5)+0.75;
    uint views = 0u;
    [unroll] for (uint level=0u; level<VSM_LEVELS; ++level) {
        uint64_t dirty = masks[level+offset];
        if (dirty!=0ull && (dirty & vsmCoverage(frame,level,xy,radius.xx))!=0ull)
            views |= 1u << level;
    }
    if (views==0u) return;
    uint dst;
    InterlockedAdd(((IndirectDrawCmd*)pc.indirect_near_bda)[batch].instance_count,countbits(views),dst);
    for (;views!=0u;views&=views-1u) {
        ((uint*)pc.visible_near_bda)[base*VSM_LEVELS + dst++] = (idx << 3u) | firstbitlow(views);
    }
}
