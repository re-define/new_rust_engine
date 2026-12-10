// 6-Level Dual-Kawase / Jimenez HDR Bloom Pyramid (`bloom_pass.slang`, ported from UE5 `PostProcessBloom.usf`).
// Three compute entry points:
// 1. `cs_prefilter_down`: 13-tap Karis-weighted soft-knee prefilter (eliminates specular fireflies!)
// 2. `cs_downsample`:     13-tap Jimenez tent filter (Mip N -> Mip N+1)
// 3. `cs_upsample`:       9-tap Dual-Kawase tent upsample + energy-preserving additive blend (Mip N+1 -> Mip N)
import common;

struct BloomPush {
    uint src_slot;
    uint add_slot; // For upsample: existing mip N slot (or 0xFFFFFFFF)
    uint dst_slot;
    uint dst_w;
    uint dst_h;
    float threshold;
    float knee;
    float blend_weight;
};

[[vk::push_constant]] ConstantBuffer<BloomPush> pc;

float luma(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

float3 softThreshold(float3 c, float thresh, float knee) {
    float br = max(c.r, max(c.g, c.b));
    float soft = clamp(br - thresh + knee, 0.0, 2.0 * knee);
    soft = (soft * soft) / max(4.0 * knee, 1e-4);
    float contrib = max(soft, br - thresh) / max(br, 1e-4);
    return min(c * max(contrib, 0.0), float3(16.0)); // Clamp extreme fireflies
}

float karisWeight(float3 c) {
    return 1.0 / (1.0 + luma(c));
}

// =============================================================================
// 1. Mip 0: 13-Tap Karis-Average Prefilter + Downsample (Full HDR -> 1/2 Res)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_prefilter_down(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.dst_w || tid.y >= pc.dst_h) return;
    float2 inv_dst = 1.0 / float2(pc.dst_w, pc.dst_h);
    float2 uv = (float2(tid.xy) + 0.5) * inv_dst;
    float2 tx = inv_dst * 0.5; // 1 source pixel

    float3 a = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-2, -2) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 b = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 0, -2) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 c = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 2, -2) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 d = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-1, -1) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 e = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 1, -1) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 f = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-2,  0) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 g = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv,                         0).rgb, pc.threshold, pc.knee);
    float3 h = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 2,  0) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 i = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-1,  1) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 j = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 1,  1) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 k = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-2,  2) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 l = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 0,  2) * tx, 0).rgb, pc.threshold, pc.knee);
    float3 m = softThreshold(gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 2,  2) * tx, 0).rgb, pc.threshold, pc.knee);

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
void cs_downsample(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.dst_w || tid.y >= pc.dst_h) return;
    float2 inv_dst = 1.0 / float2(pc.dst_w, pc.dst_h);
    float2 uv = (float2(tid.xy) + 0.5) * inv_dst;
    float2 tx = inv_dst * 0.5;

    float3 a = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-2, -2) * tx, 0).rgb;
    float3 b = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 0, -2) * tx, 0).rgb;
    float3 c = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 2, -2) * tx, 0).rgb;
    float3 d = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-1, -1) * tx, 0).rgb;
    float3 e = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 1, -1) * tx, 0).rgb;
    float3 f = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-2,  0) * tx, 0).rgb;
    float3 g = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv,                         0).rgb;
    float3 h = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 2,  0) * tx, 0).rgb;
    float3 i = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-1,  1) * tx, 0).rgb;
    float3 j = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 1,  1) * tx, 0).rgb;
    float3 k = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2(-2,  2) * tx, 0).rgb;
    float3 l = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 0,  2) * tx, 0).rgb;
    float3 m = gTextures[pc.src_slot].SampleLevel(gSamplers[3], uv + float2( 2,  2) * tx, 0).rgb;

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
