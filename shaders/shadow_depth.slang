// Modular Shadow Depth Pass (Directional Sun/Moon VSM/CSM depth rasterizer)
import common;

struct ShadowPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint base_instance;
    uint cascade_idx; // 0 = Near Cascade (±100m), 1 = Far Cascade (±720m covering HLOD proxies!)
};

[[vk::push_constant]] ConstantBuffer<ShadowPush> pc;

[shader("vertex")]
float4 vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) : SV_Position {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint inst_idx = pc.base_instance + inst_offset;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    VertexData v = ((VertexData*)inst.vertex_bda)[vertex_id];

    float3 local_pos = v.pos;
    if (inst.skin_offset != 0xFFFFFFFFu && pc.skin_mats_bda != 0) {
        float4x4* skins = (float4x4*)pc.skin_mats_bda;
        float wsum = v.weights.x + v.weights.y + v.weights.z + v.weights.w;
        if (wsum > 1e-4) {
            float4 w = v.weights / wsum;
            uint4 j = min(v.joints, uint4(inst.skin_count - 1u));
            float4x4 sm = skins[inst.skin_offset + j.x] * w.x
                        + skins[inst.skin_offset + j.y] * w.y
                        + skins[inst.skin_offset + j.z] * w.z
                        + skins[inst.skin_offset + j.w] * w.w;
            local_pos = mul(sm, float4(v.pos, 1.0)).xyz;
        }
    }
    if ((inst.flags & 1u) != 0u) {
        float t = cam.camera_world_pos.w;
        float wind = cam.moon_dir_and_wind.w;
        float height_w = saturate(local_pos.y * 0.18);
        float phase = t * 1.85 + inst.model[0][3] * 0.17 + inst.model[2][3] * 0.13 + local_pos.y * 0.5;
        local_pos.x += sin(phase) * 0.14 * wind * height_w;
        local_pos.z += cos(phase * 0.83) * 0.10 * wind * height_w;
    }

    float4 world4 = mul(inst.model, float4(local_pos, 1.0));
    float4x4 svp = (pc.cascade_idx == 0u) ? cam.shadow_view_proj : cam.shadow_view_proj_far;
    return mul(svp, world4);
}
