// Modular Shadow Mask Compute Pass -> produces ShadowMaskSlot (R16F visibility in [0, 1])
// Uses 2-Cascade Shadow Maps (Cascade 0: crisp ±100m near shadows; Cascade 1: ±720m far shadows
// covering distant full-detail islands AND low-poly HLOD proxies!) with 12-tap Poisson PCF.
import common;

struct ShadowMaskPush {
    uint64_t camera_bda;
    uint gbuf_pos_slot;
    uint gbuf_nrm_slot;
    uint shadow_map_slot;
    uint shadow_map_far_slot;
    uint out_shadow_mask_slot;
    uint width;
    uint height;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<ShadowMaskPush> pc;

static const float2 POISSON_12[12] = {
    float2(-0.326, -0.406), float2(-0.840, -0.074),
    float2(-0.696,  0.457), float2(-0.203,  0.621),
    float2( 0.962, -0.195), float2( 0.473, -0.480),
    float2( 0.519,  0.767), float2( 0.185, -0.893),
    float2( 0.507,  0.064), float2( 0.896,  0.412),
    float2(-0.322, -0.933), float2(-0.792, -0.598)
};

float samplePcf12(uint smap_slot, float2 uv, float receiver_z, float2x2 rot, float radius) {
    float vis = 0.0;
    [unroll]
    for (int i = 0; i < 12; ++i) {
        float2 off = mul(rot, POISSON_12[i]) * radius;
        float d = gTextures[smap_slot].SampleLevel(gSamplers[1], uv + off, 0).r;
        vis += (receiver_z >= d) ? 1.0 : 0.0;
    }
    return vis / 12.0;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float4 pos_met = gTextures[pc.gbuf_pos_slot].Load(int3(tid.xy, 0));
    float4 nrm_rgh = gTextures[pc.gbuf_nrm_slot].Load(int3(tid.xy, 0));
    if (dot(nrm_rgh.xyz, nrm_rgh.xyz) < 0.01) {
        gStorageImages[pc.out_shadow_mask_slot][tid.xy] = float4(1.0, 1.0, 1.0, 1.0);
        return;
    }

    float3 N = normalize(nrm_rgh.xyz);
    float3 L = normalize(cam.sun_dir_and_hour.y >= 0.08 ? cam.sun_dir_and_hour.xyz : cam.moon_dir_and_wind.xyz);
    float ndotl = saturate(dot(N, L));

    // Time-invariant spatial blue-noise-like angle avoids banding without frame-to-frame flicker
    float ang = frac(sin(dot(float2(tid.xy), float2(12.9898, 78.233))) * 43758.5453) * 6.2831853;
    float s = sin(ang), c = cos(ang);
    float2x2 rot = float2x2(c, -s, s, c);

    // Cascade 0: crisp ±100m near shadows
    float bias_near = lerp(0.05, 0.22, 1.0 - ndotl);
    float4 sc0 = mul(cam.shadow_view_proj, float4(pos_met.xyz + N * bias_near, 1.0));
    float3 ndc0 = sc0.xyz / max(abs(sc0.w), 1e-5);
    float2 uv0 = ndc0.xy * 0.5 + 0.5;
    float edge0 = min(min(uv0.x, 1.0 - uv0.x), min(uv0.y, 1.0 - uv0.y));
    bool in_near = (edge0 > 0.015) && (ndc0.z > 0.001) && (ndc0.z < 0.999);

    // Cascade 1: ±720m far shadows (covers distant full-detail islands + low-poly HLOD proxies!)
    float bias_far = lerp(0.32, 1.35, 1.0 - ndotl);
    float4 sc1 = mul(cam.shadow_view_proj_far, float4(pos_met.xyz + N * bias_far, 1.0));
    float3 ndc1 = sc1.xyz / max(abs(sc1.w), 1e-5);
    float2 uv1 = ndc1.xy * 0.5 + 0.5;
    bool in_far = (uv1.x > 0.004) && (uv1.x < 0.996) && (uv1.y > 0.004) && (uv1.y < 0.996)
                  && (ndc1.z > 0.001) && (ndc1.z < 0.999);

    float vis = 1.0;
    if (in_near) {
        float vis0 = samplePcf12(pc.shadow_map_slot, uv0, ndc0.z - 0.00042, rot, 1.65 / 2048.0);
        if (edge0 < 0.08 && in_far) {
            float vis1 = samplePcf12(pc.shadow_map_far_slot, uv1, ndc1.z - 0.00055, rot, 1.85 / 2048.0);
            float blend = smoothstep(0.015, 0.08, edge0);
            vis = lerp(vis1, vis0, blend);
        } else {
            vis = vis0;
        }
    } else if (in_far) {
        vis = samplePcf12(pc.shadow_map_far_slot, uv1, ndc1.z - 0.00055, rot, 1.85 / 2048.0);
    }

    gStorageImages[pc.out_shadow_mask_slot][tid.xy] = float4(vis, vis, vis, 1.0);
}
