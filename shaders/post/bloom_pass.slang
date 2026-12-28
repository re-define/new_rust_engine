// 6-Level Dual-Kawase / Jimenez HDR Bloom Pyramid (`bloom_pass.slang`, ported from UE5 `PostProcessBloom.usf`).
// Three compute entry points:
// 1. `cs_prefilter_down`: 13-tap Karis-weighted soft-knee prefilter (eliminates specular fireflies!)
// 2. `cs_downsample`:     13-tap Jimenez tent filter (Mip N -> Mip N+1)
// 3. `cs_upsample`:       9-tap Dual-Kawase tent upsample + energy-preserving additive blend (Mip N+1 -> Mip N)
import core.common;
#include "core/lighting_exposure.slang"

struct BloomPush {
    uint64_t camera_bda;
    uint64_t exposure_bda;
    uint src_slot;
    uint dst_slot;
    uint dst_w;
    uint dst_h;
    float inv_src_w;
    float inv_src_h;
    float threshold;
    float knee;
    float blend_weight;
    float firefly_cap;
};

[[vk::push_constant]] ConstantBuffer<BloomPush> pc;

float luma(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

float3 softThreshold(float3 c, float thresh, float knee, float cap) {
    c = all(isfinite(c)) ? max(c, float3(0.0)) : float3(0.0);
    float br = max(c.r, max(c.g, c.b));
    float soft = clamp(br - thresh + knee, 0.0, 2.0 * knee);
    soft = (soft * soft) / max(4.0 * knee, 1e-4);
    float contrib = max(soft, br - thresh) / max(br, 1e-4);
    float3 out_c = c * max(contrib, 0.0);
    // Hue-preserving luminance cap (avoids desaturating colored neon/fireflies toward gray).
    float peak = max(out_c.r, max(out_c.g, out_c.b));
    if (peak > cap) {
        out_c *= cap / peak;
    }
    return out_c;
}

float karisWeight(float3 c) {
    return 1.0 / (1.0 + luma(c));
}

// Shared LDS grids for 13-tap Jimenez downsample: 10x10 outer grid + 9x9 inner half-step grid
// (181 fetches/WG instead of 64*13 = 832 fetches/WG — 4.6x texture bandwidth & prefilter ALU reduction!).
groupshared float3 sBloomOuter[100];
groupshared float3 sBloomInner[81];

// =============================================================================
// 1. Mip 0: 13-Tap Karis-Average Prefilter + Downsample (Full HDR -> 1/2 Res)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_prefilter_down(uint3 tid : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    float2 inv_dst = 1.0 / float2(pc.dst_w, pc.dst_h);
    float inv_exp = 1.0;
    if (pc.camera_bda != 0) {
        GpuCamera cam = *(GpuCamera*)pc.camera_bda;
        float ev = resolvedExposureEv(cam, pc.exposure_bda);
        inv_exp = 1.0 / max(exp2(clamp(ev, -12.0, 12.0)), 1e-4);
    }
    float thresh = pc.threshold * inv_exp;
    float knee = pc.knee * inv_exp;
    float cap = pc.firefly_cap * inv_exp;

    float2 base_px = float2(gid.xy * 8u);
    for (uint i = lane; i < 100u; i += 64u) {
        uint ly = i / 10u;
        uint lx = i - ly * 10u;
        float2 uv = (base_px + float2(float(lx) - 0.5, float(ly) - 0.5)) * inv_dst;
        sBloomOuter[i] = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv, 0).rgb, thresh, knee, cap);
    }
    for (uint i = lane; i < 81u; i += 64u) {
        uint ly = i / 9u;
        uint lx = i - ly * 9u;
        float2 uv = (base_px + float2(float(lx), float(ly))) * inv_dst;
        sBloomInner[i] = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv, 0).rgb, thresh, knee, cap);
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.dst_w || tid.y >= pc.dst_h) return;

    uint oRow0 = gtid.y * 10u + gtid.x;
    uint oRow1 = oRow0 + 10u;
    uint oRow2 = oRow0 + 20u;
    float3 a = sBloomOuter[oRow0 + 0u];
    float3 b = sBloomOuter[oRow0 + 1u];
    float3 c = sBloomOuter[oRow0 + 2u];
    float3 f = sBloomOuter[oRow1 + 0u];
    float3 g = sBloomOuter[oRow1 + 1u];
    float3 h = sBloomOuter[oRow1 + 2u];
    float3 k = sBloomOuter[oRow2 + 0u];
    float3 l = sBloomOuter[oRow2 + 1u];
    float3 m = sBloomOuter[oRow2 + 2u];

    uint iRow0 = gtid.y * 9u + gtid.x;
    float3 d = sBloomInner[iRow0 + 0u];
    float3 e = sBloomInner[iRow0 + 1u];
    float3 i = sBloomInner[iRow0 + 9u];
    float3 j = sBloomInner[iRow0 + 10u];

    // 5 sub-quads with Karis inverse-luminance weighting (suppresses single-pixel aliasing flicker!)
    float3 g0 = (d + e + i + j) * 0.25;
    float3 g1 = (a + b + f + g) * 0.25;
    float3 g2 = (b + c + g + h) * 0.25;
    float3 g3 = (f + g + k + l) * 0.25;
    float3 g4 = (g + h + l + m) * 0.25;

    float w0 = karisWeight(g0) * 0.5;
    float w1 = karisWeight(g1) * 0.125;
    float w2 = karisWeight(g2) * 0.125;
    float w3 = karisWeight(g3) * 0.125;
    float w4 = karisWeight(g4) * 0.125;
    float3 res = (g0 * w0 + g1 * w1 + g2 * w2 + g3 * w3 + g4 * w4) / max(w0 + w1 + w2 + w3 + w4, 1e-4);

    gStorageImages[pc.dst_slot][tid.xy] = float4(res, 1.0);
}

// =============================================================================
// 2. Mips 1..5: 13-Tap Jimenez Energy-Conserving Downsample
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_downsample(uint3 tid : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    float2 inv_dst = 1.0 / float2(pc.dst_w, pc.dst_h);
    float2 base_px = float2(gid.xy * 8u);
    for (uint i = lane; i < 100u; i += 64u) {
        uint ly = i / 10u;
        uint lx = i - ly * 10u;
        float2 uv = (base_px + float2(float(lx) - 0.5, float(ly) - 0.5)) * inv_dst;
        sBloomOuter[i] = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv, 0).rgb;
    }
    for (uint i = lane; i < 81u; i += 64u) {
        uint ly = i / 9u;
        uint lx = i - ly * 9u;
        float2 uv = (base_px + float2(float(lx), float(ly))) * inv_dst;
        sBloomInner[i] = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv, 0).rgb;
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.dst_w || tid.y >= pc.dst_h) return;

    uint oRow0 = gtid.y * 10u + gtid.x;
    uint oRow1 = oRow0 + 10u;
    uint oRow2 = oRow0 + 20u;
    float3 a = sBloomOuter[oRow0 + 0u];
    float3 b = sBloomOuter[oRow0 + 1u];
    float3 c = sBloomOuter[oRow0 + 2u];
    float3 f = sBloomOuter[oRow1 + 0u];
    float3 g = sBloomOuter[oRow1 + 1u];
    float3 h = sBloomOuter[oRow1 + 2u];
    float3 k = sBloomOuter[oRow2 + 0u];
    float3 l = sBloomOuter[oRow2 + 1u];
    float3 m = sBloomOuter[oRow2 + 2u];

    uint iRow0 = gtid.y * 9u + gtid.x;
    float3 d = sBloomInner[iRow0 + 0u];
    float3 e = sBloomInner[iRow0 + 1u];
    float3 i = sBloomInner[iRow0 + 9u];
    float3 j = sBloomInner[iRow0 + 10u];

    float3 res = g * 0.125
               + (a + c + k + m) * 0.03125
               + (b + f + h + l) * 0.0625
               + (d + e + i + j) * 0.125;
    gStorageImages[pc.dst_slot][tid.xy] = float4(res, 1.0);
}

// =============================================================================
// 3. Mips 5->0: 9-Tap Dual-Kawase Tent Upsample + Additive Combine
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_upsample(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.dst_w || tid.y >= pc.dst_h) return;
    float2 inv_dst = 1.0 / float2(pc.dst_w, pc.dst_h);
    float2 uv = (float2(tid.xy) + 0.5) * inv_dst;
    float2 r = inv_dst * 1.5;

    float3 s = float3(0.0);
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-r.x, -r.y), 0).rgb * 1.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 0.0, -r.y), 0).rgb * 2.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( r.x, -r.y), 0).rgb * 1.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-r.x,  0.0), 0).rgb * 2.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv,                      0).rgb * 4.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( r.x,  0.0), 0).rgb * 2.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-r.x,  r.y), 0).rgb * 1.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 0.0,  r.y), 0).rgb * 2.0;
    s += gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( r.x,  r.y), 0).rgb * 1.0;
    s *= (1.0 / 16.0);

    float3 base = gStorageImages[pc.dst_slot][tid.xy].rgb;
    gStorageImages[pc.dst_slot][tid.xy] = float4(base + s * pc.blend_weight, 1.0);
}
