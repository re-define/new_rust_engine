// Modular Shadow Depth Pass (Directional Sun/Moon VSM/CSM depth rasterizer)
// Consumes slim 24-byte `VertexData` + optional 8-byte `GpuSkinVertex` + 96-byte `GpuDrawInstance`!
import common;
import skinning;

struct ShadowPush {
    VsmRaster raster;
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_indices_bda;
    uint base_instance;
    uint cascade_idx;
};

[[vk::push_constant]] ConstantBuffer<ShadowPush> pc;

struct ShadowVertex {
    float4 position : SV_Position;
    [[vk::location(0)]] nointerpolation uint view : LOC0;
};

[shader("vertex")]
ShadowVertex vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint inst_idx = (pc.visible_indices_bda != 0)
        ? ((uint*)pc.visible_indices_bda)[pc.base_instance + inst_offset]
        : (pc.base_instance + inst_offset);
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    ShadowVertex result;
    result.view = pc.cascade_idx | (vsmDynamic(inst) ? VSM_DYNAMIC : 0u);
    float4x4 svp = cam.shadow_view_proj_far;
    if (pc.raster.frame != 0) {
        GpuVsmFrame frame = *(GpuVsmFrame*)pc.raster.frame;
        uint64_t* masks = (uint64_t*)(pc.raster.mapping + uint64_t(VSM_TOTAL_PAGES * 4u));
        uint64_t dirty = masks[pc.cascade_idx + (vsmDynamic(inst) ? 10u : 5u)];
        float3 center = instBoundsCenterRel(inst, cam) + cam.camera_world_pos.xyz;
        float2 xy = mul(frame.world_to_sun, float4(center, 1.0)).xy;
        if ((dirty & vsmCoverage(frame, pc.cascade_idx, xy, max(inst.bounds_sphere.w, 0.5) + 0.75)) == 0ull) {
            result.position = float4(0.0, 0.0, -1.0, 1.0);
            return result;
        }
        svp = vsmProjection(cam, frame, pc.cascade_idx);
    }
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    VertexData v = ((VertexData*)mesh.vertex_bda)[vertex_id];

    float3 local_pos = skinnedPosition(inst, pc.skin_mats_bda, mesh.skin_verts_bda, vertex_id, v.pos);

    float4 world4 = mul(instModelRel(inst, cam), float4(local_pos, 1.0));
    result.position = mul(svp, world4);
    return result;
}
