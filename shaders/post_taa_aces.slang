// Modular Post-Processing Pass (`post_taa_aces.slang`):
// - 5-Tap Catmull-Rom Sharpening History TAA with Variance Clamping & Velocity-Adaptive Blend
// - Analytic Sky Camera-Rotation Motion Vectors (ZERO ghosting on sky & clouds during camera rotation!)
// - 6-Level Dual-Kawase / Karis-Average HDR Bloom Pyramid Compositing!
// - 64-Bin Log-Luminance Histogram Auto-Exposure (`exposure_bda[64]`)!
// - Contrast Adaptive Sharpening (CAS) + ACES Filmic Tone Mapping -> sRGB LDR!
import common;

struct PostPush {
    uint64_t camera_bda;
    uint64_t exposure_bda;
    uint hdr_slot;
    uint bloom_slot;
    uint history_slot;
    uint motion_slot;
    uint out_history_slot;
    uint out_ldr_slot;
    uint width;
    uint height;
    uint enable_taa;
    uint _pad0;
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

    // 3x3 neighborhood stats (used for TAA variance clamp + subtle CAS sharpening)
    float3 m1 = float3(0.0);
    float3 m2 = float3(0.0);
    float3 nN = curHdr, nS = curHdr, nE = curHdr, nW = curHdr;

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
        }
    }

    if (pc.enable_taa != 0u && cam.screen_and_counts.w > 1u) {
        float3 mean = m1 / 9.0;
        float3 sigma = sqrt(max(m2 / 9.0 - mean * mean, 0.0));
        float3 cmin = mean - sigma * 1.45;
        float3 cmax = mean + sigma * 1.45;

        float2 vel;
        if (isSky) {
            // Analytic Sky Camera-Rotation Motion Vector (reprojects infinite sky ray via prev_view_proj!)
            float2 ndc = uv * 2.0 - 1.0;
            float4 farW = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
            float3 viewDir = normalize(farW.xyz / max(abs(farW.w), 1e-5));
            float4 curClip = mul(cam.view_proj, float4(viewDir * 2000.0, 1.0));
            float4 prevClip = mul(cam.prev_view_proj, float4(viewDir * 2000.0, 1.0));
            float2 curNdc = curClip.xy / max(abs(curClip.w), 1e-5) + cam.jitter_and_flags.xy;
            float2 prevNdc = prevClip.xy / max(abs(prevClip.w), 1e-5);
            vel = (curNdc - prevNdc) * 0.5;
        } else {
            vel = gTextures[pc.motion_slot].Load(int3(tid.xy, 0)).rg;
        }

        float2 prevUv = uv - vel;
        if (all(prevUv >= 0.001) && all(prevUv <= 0.999)) {
            float3 hist = sampleHistoryCatmullRom(pc.history_slot, prevUv, texSize);
            float3 clampedHist = clamp(reinhard(hist), cmin, cmax);
            float3 curTone = reinhard(curHdr);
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

    // 6-Level Dual-Kawase HDR Bloom Pyramid + 64-Bin Log-Luminance Histogram Auto-Exposure!
    float3 bloom = gTextures[pc.bloom_slot].SampleLevel(gSamplers[3], uv, 0).rgb;
    float ev = cam.sky_and_exposure.w + 0.25;
    if (pc.exposure_bda != 0) {
        uint* exp_buf = (uint*)pc.exposure_bda;
        if (exp_buf[67] != 0u) {
            ev = asfloat(exp_buf[64]);
        }
    }
    float exposure = exp2(ev);
    float3 mapped = acesFilmic((sharpHdr + bloom * 0.065) * exposure);
    float3 srgb = linearToSrgb(mapped);
    gStorageImages[pc.out_ldr_slot][tid.xy] = float4(srgb, 1.0);
}
