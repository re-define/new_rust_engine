// Modular Post-Processing Pass:
// - 5-Tap Catmull-Rom Sharpening History TAA (eliminates bilinear blur)
// - Unjittered Motion Vectors + Variance Clamping + Velocity-Adaptive Blend
// - Smooth 9-Tap Soft-Knee Gaussian Bloom on TAA-Resolved HDR (zero firefly crosses)
// - ACES Filmic Tone Mapping + Contrast Adaptive Sharpening (CAS) -> sRGB LDR
import common;

struct PostPush {
    uint64_t camera_bda;
    uint hdr_slot;
    uint history_slot;
    uint motion_slot;
    uint out_history_slot;
    uint out_ldr_slot;
    uint width;
    uint height;
    uint enable_taa;
};

[[vk::push_constant]] ConstantBuffer<PostPush> pc;

float3 reinhard(float3 c) {
    return c / (1.0 + max(c.r, max(c.g, c.b)));
}

float3 invReinhard(float3 c) {
    return c / max(1.0 - max(c.r, max(c.g, c.b)), 0.005);
}

// 5-tap Catmull-Rom bicubic history lookup (sharp, prevents repeated bilinear TAA blur)
float3 sampleHistoryCatmullRom(uint slot, float2 uv, float2 texSize) {
    float2 pos = uv * texSize;
    float2 center = floor(pos - 0.5) + 0.5;
    float2 f = pos - center;
    float2 f2 = f * f;
    float2 f3 = f2 * f;

    float2 w0 = f2 - 0.5 * (f3 + f);
    float2 w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    float2 w3 = 0.5 * (f3 - f2);
    float2 w2 = 1.0 - w0 - w1 - w3;

    float2 w12 = w1 + w2;
    float2 tc0 = (center - 1.0) / texSize;
    float2 tc3 = (center + 2.0) / texSize;
    float2 tc12 = (center + w2 / max(w12, 1e-4)) / texSize;

    float3 s0 = gTextures[slot].SampleLevel(gSamplers[3], float2(tc12.x, tc0.y), 0).rgb;
    float3 s1 = gTextures[slot].SampleLevel(gSamplers[3], float2(tc0.x, tc12.y), 0).rgb;
    float3 s2 = gTextures[slot].SampleLevel(gSamplers[3], float2(tc12.x, tc12.y), 0).rgb;
    float3 s3 = gTextures[slot].SampleLevel(gSamplers[3], float2(tc3.x, tc12.y), 0).rgb;
    float3 s4 = gTextures[slot].SampleLevel(gSamplers[3], float2(tc12.x, tc3.y), 0).rgb;

    float cw0 = w12.x * w0.y;
    float cw1 = w0.x * w12.y;
    float cw2 = w12.x * w12.y;
    float cw3 = w3.x * w12.y;
    float cw4 = w12.x * w3.y;
    float wsum = cw0 + cw1 + cw2 + cw3 + cw4;
    return max((s0 * cw0 + s1 * cw1 + s2 * cw2 + s3 * cw3 + s4 * cw4) / max(wsum, 1e-4), 0.0);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float4 curSample = gTextures[pc.hdr_slot].Load(int3(tid.xy, 0));
    float3 curHdr = curSample.rgb;
    bool isSky = curSample.a < 0.5;
    float3 resolvedHdr = curHdr;

    float2 texSize = float2(pc.width, pc.height);
    float2 uv = (float2(tid.xy) + 0.5) / texSize;

    // 3x3 neighborhood stats (also reused for subtle CAS sharpening)
    float3 m1 = float3(0.0);
    float3 m2 = float3(0.0);
    float3 nN = curHdr, nS = curHdr, nE = curHdr, nW = curHdr;
    float3 bloomAccum = float3(0.0);
    const float gw[3] = { 0.25, 0.5, 0.25 };

    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            int2 q = clamp(int2(tid.xy) + int2(dx, dy), int2(0, 0), int2(pc.width - 1, pc.height - 1));
            float3 raw = gTextures[pc.hdr_slot].Load(int3(q, 0)).rgb;
            if (dx == 0 && dy == -1) nN = raw;
            if (dx == 0 && dy ==  1) nS = raw;
            if (dx == 1 && dy ==  0) nE = raw;
            if (dx ==-1 && dy ==  0) nW = raw;

            float3 s = reinhard(raw);
            m1 += s;
            m2 += s * s;

            // Smooth 3x3 Gaussian soft-knee bloom (no sparse +2px blinking cross artifacts)
            float lum = dot(raw, float3(0.2126, 0.7152, 0.0722));
            float softKnee = saturate((lum - 1.4) / 2.0);
            bloomAccum += raw * (softKnee * softKnee) * (gw[dx + 1] * gw[dy + 1]);
        }
    }

    if (pc.enable_taa != 0u && cam.screen_and_counts.w > 1u) {
        float3 mean = m1 / 9.0;
        float3 sigma = sqrt(max(m2 / 9.0 - mean * mean, 0.0));
        float3 cmin = mean - sigma * 1.45;
        float3 cmax = mean + sigma * 1.45;

        float2 vel = isSky ? float2(0.0, 0.0) : gTextures[pc.motion_slot].Load(int3(tid.xy, 0)).rg;
        float2 prevUv = uv - vel;
        if (all(prevUv >= 0.001) && all(prevUv <= 0.999)) {
            float3 hist = sampleHistoryCatmullRom(pc.history_slot, prevUv, texSize);
            float3 clampedHist = clamp(reinhard(hist), cmin, cmax);
            float3 curTone = reinhard(curHdr);
            // Velocity-adaptive blend: rock-steady subpixel AA when still, crisp during motion
            float speed = length(vel * texSize);
            float baseAlpha = clamp(cam.jitter_and_flags.z * 0.65, 0.10, 0.24);
            float alpha = lerp(baseAlpha, 0.38, saturate(speed * 0.14));
            resolvedHdr = invReinhard(lerp(clampedHist, curTone, alpha));
        }
    }

    // Write Ping-Pong HDR history for next frame
    gStorageImages[pc.out_history_slot][tid.xy] = float4(resolvedHdr, 1.0);

    // Subtle Contrast Adaptive Sharpening (CAS) in linear space to keep carvings & foliage crisp
    float3 sharpHdr = resolvedHdr;
    if (!isSky) {
        float3 avgNb = 0.25 * (nN + nS + nE + nW);
        float3 hiPass = resolvedHdr - avgNb;
        float contrast = length(hiPass) / (length(resolvedHdr) + 0.25);
        float sharpenAmt = 0.22 * saturate(1.0 - contrast * 1.4);
        sharpHdr = max(resolvedHdr + hiPass * sharpenAmt, 0.0);
    }

    float exposure = exp2(cam.sky_and_exposure.w + 0.25);
    float3 mapped = acesFilmic((sharpHdr + bloomAccum * 0.16) * exposure);
    float3 srgb = linearToSrgb(mapped);
    gStorageImages[pc.out_ldr_slot][tid.xy] = float4(srgb, 1.0);
}
