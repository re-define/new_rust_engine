// Modular Shadow Depth Pass (Directional Sun/Moon VSM/CSM depth rasterizer)
// Consumes slim 24-byte `VertexData` + optional 8-byte `GpuSkinVertex` + 96-byte `GpuDrawInstance`!
import core.common;
import core.skinning;

struct ShadowPush {
    VsmRaster raster;
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_indices_bda;
    uint base_instance;
    uint padding;
};

[[vk::push_constant]] ConstantBuffer<ShadowPush> pc;

struct ShadowVertex {
    float4 position : SV_Position;
    [[vk::location(0)]] nointerpolation uint view : LOC0;
    [[vk::location(1)]] nointerpolation uint material : LOC1;
    [[vk::location(2)]] float2 uv : LOC2;
};

[shader("vertex")]
ShadowVertex vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint entry = ((uint*)pc.visible_indices_bda)[pc.base_instance + inst_offset];
    uint inst_idx = entry >> 3u;
    uint cascade = entry & 7u;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    ShadowVertex result;
    result.view = cascade | (vsmDynamic(inst) ? VSM_DYNAMIC : 0u);
    float4x4 svp = cam.shadow_view_proj_far;
    if (pc.raster.frame != 0) {
        GpuVsmFrame frame = *(GpuVsmFrame*)pc.raster.frame;
        svp = vsmProjection(cam, frame, cascade);
    }
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    VertexData v = ((VertexData*)mesh.vertex_bda)[vertex_id];

    float3 local_pos = skinnedPosition(inst, pc.skin_mats_bda, mesh.skin_verts_bda, vertex_id, v.pos);

    float4 world4 = mul(instModelRel(inst, cam), float4(local_pos, 1.0));
    result.position = mul(svp, world4);
    result.material = instMaterialIdx(inst);
    result.uv = v.uv;
    return result;
}
