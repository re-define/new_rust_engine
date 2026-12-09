// Modular Virtual Shadow Map (VSM) + Far-Horizon Shadow Mask Compute Pass (`shadow_mask.slang`).
// 1. Samples the 5-Level Camera-Centered Virtual Shadow Map (VSM) Physical Page Pool (`2048×1024` R32F
//    backed by 128 cached `128×128` physical tiles!) via `vsm_mapping[320]` with smooth cross-level
//    continuous clipmap blending and 9-tap Poisson PCF — eliminating hard ±100m cascade edges!
// 2. Seamlessly blends into Far Cascade 1 (±720m) for distant alpine peaks and HLOD proxies!
import common;

struct ShadowMaskPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_mapping_bda;
    uint gbuf_pos_slot;
    uint gbuf_nrm_slot;
    uint shadow_map_slot;
    uint shadow_map_far_slot;
    uint vsm_pool_slot;
    uint out_shadow_mask_slot;
    uint width;
    uint height;
    uint _pad0;
    uint _pad1;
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

// Sample a single VSM clipmap level `l` from the cached Physical Shadow Page Pool (9-tap disk PCF inside physical tile!)
bool sampleVsmLevel(GpuVsmFrame f, uint* mapping, float3 q_sun, uint l, float2x2 rot, float ndotl, out float out_vis) {
    out_vis = 1.0;
    int2 lp;
    float2 puv;
    if (!vsmPageCoords(f, q_sun.xy, l, lp, puv)) return false;

    uint n = f.limits.x;
    uint vid = l * (n * n) + uint(lp.y) * n + uint(lp.x);
    uint slot = mapping[vid];
    if (slot == 0u) return false;

    uint phys = slot - 1u;
    int2 tile_origin = int2(int((phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS), int((phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS));
    float2 base_px = puv * float(VSM_PAGE_TEXELS) - 0.5;
    float texel_m = vsmPageWidth(f, l) / float(VSM_PAGE_TEXELS);
    float bias = lerp(0.18, 0.72, 1.0 - ndotl) * max(texel_m * 1.35, 0.14);

    float vis = 0.0;
    [unroll]
    for (int i = 0; i < 9; ++i) {
        float2 off = mul(rot, POISSON_12[i]) * 1.45;
        int2 tc = clamp(int2(round(base_px + off)), int2(0, 0), int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1));
        float occ_z = gTextures[pc.vsm_pool_slot].Load(int3(tile_origin + tc, 0)).r;
        vis += ((q_sun.z + bias) >= occ_z) ? 1.0 : 0.0;
    }
    out_vis = vis / 9.0;
    return true;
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

    float ang = frac(sin(dot(float2(tid.xy), float2(12.9898, 78.233))) * 43758.5453) * 6.2831853;
    float s = sin(ang), c = cos(ang);
    float2x2 rot = float2x2(c, -s, s, c);

    // 1. Far-Horizon Cascade 1 (±720m) fallback for outer VSM ring & distant alpine peaks
    float vis_far = 1.0;
    float bias_far = lerp(0.32, 1.35, 1.0 - ndotl);
    float4 sc1 = mul(cam.shadow_view_proj_far, float4(pos_met.xyz + N * bias_far, 1.0));
    float3 ndc1 = sc1.xyz / max(abs(sc1.w), 1e-5);
    float2 uv1 = ndc1.xy * 0.5 + 0.5;
    bool in_far = (uv1.x > 0.004) && (uv1.x < 0.996) && (uv1.y > 0.004) && (uv1.y < 0.996)
                  && (ndc1.z > 0.001) && (ndc1.z < 0.999);
    if (in_far) {
        vis_far = samplePcf12(pc.shadow_map_far_slot, uv1, ndc1.z - 0.00055, rot, 1.85 / 2048.0);
    }

    // 2. Continuous 5-Level Virtual Shadow Map (VSM) Physical Page Pool lookup with smooth blend into Far Cascade!
    float vis = vis_far;
    if (pc.vsm_frame_bda != 0 && pc.vsm_mapping_bda != 0 && pc.vsm_pool_slot != 0xFFFFFFFFu) {
        GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
        uint* mapping = (uint*)pc.vsm_mapping_bda;
        float3 abs_wp = pos_met.xyz + cam.camera_world_pos.xyz + N * lerp(0.08, 0.30, 1.0 - ndotl);
        float3 q_sun = mul(f.world_to_sun, float4(abs_wp, 1.0)).xyz;
        float2 offset = abs(q_sun.xy - f.view_center.xy);
        float dist_eye = max(offset.x, offset.y);
        float edge = float(f.limits.x) * 0.5 - 0.75;

        uint first_l = vsmFirstLevel(f, q_sun.xy);
        float accum = 0.0;
        float rem = 1.0;
        bool vsm_hit = false;
        for (uint l = first_l; l < VSM_LEVELS; ++l) {
            float lvl_vis;
            if (!sampleVsmLevel(f, mapping, q_sun, l, rot, ndotl, lvl_vis)) continue;
            vsm_hit = true;
            float w = 1.0 - smoothstep(edge - 0.9, edge, dist_eye / max(vsmPageWidth(f, l), 1.0));
            accum += rem * w * lvl_vis;
            rem *= (1.0 - w);
            if (rem <= 0.01) break;
        }
        if (vsm_hit) {
            vis = accum + rem * vis_far;
        }
    }

    gStorageImages[pc.out_shadow_mask_slot][tid.xy] = float4(vis, vis, vis, 1.0);
}
