// Resolve scene-linear HDR before metering and bloom. History alpha carries
// a surface hint, clamp direction and contrast. Current alpha is the surface's
// candidate change signal and is consumed here, never copied to history.
import core.common;
#include "core/camera_response.slang"

struct PostPush {
    uint64_t camera_bda;
    uint64_t exposure_bda;
    uint64_t stylized_bda;
    uint hdr_slot;         // cs_taa: raw hdr_color | cs_tonemap: post-TAA taa_history_next
    uint bloom_slot;
    uint history_slot;
    uint motion_slot;
    uint out_history_slot;
    uint out_ldr_slot;
    uint gbuf_albedo_slot;
    uint width;
    uint height;
    uint enable_taa;
};

[[vk::push_constant]] ConstantBuffer<PostPush> pc;

// Bound HDR values while testing and blending temporal samples.
static const float kGCSPerceptionAdd = 0.17;

float3 linearToGCS(float3 c) {
    float3 x = max(c, 0.0);
    return x / (x + kGCSPerceptionAdd);
}

float3 gcsToLinear(float3 g) {
    // Allow up to ~850 linear HDR (matching FP16 highlights & physical exposure without per-channel 42.33 clip).
    float3 cg = clamp(g, 0.0, 0.9998);
    return (cg * kGCSPerceptionAdd) / max(1.0 - cg, 0.0002);
}

// 5-tap Catmull-Rom bicubic history lookup (sharp, prevents repeated bilinear TAA blur)
float3 sampleHistoryCatmullRom(uint slot, float2 uv, float2 texSize) {
    float2 minUv = 0.5 / texSize;
    float2 maxUv = 1.0 - minUv;
    float2 pos = clamp(uv, minUv, maxUv) * texSize;
    float2 center = floor(pos - 0.5) + 0.5;
    float2 f = pos - center;
    float2 f2 = f * f;
    float2 f3 = f2 * f;

    float2 w0 = f2 - 0.5 * (f3 + f);
    float2 w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    float2 w3 = 0.5 * (f3 - f2);
    float2 w2 = 1.0 - w0 - w1 - w3;

    float2 w12 = w1 + w2;
    float2 tc0 = clamp((center - 1.0) / texSize, minUv, maxUv);
    float2 tc3 = clamp((center + 2.0) / texSize, minUv, maxUv);
    float2 tc12 = clamp((center + w2 / max(w12, 1e-4)) / texSize, minUv, maxUv);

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

// Shared 10x10 LDS tile for [8,8,1] neighborhood kernels (`cs_taa` 3x3 & `cs_tonemap` 5-tap CAS).
groupshared float4 sPostTile[100];

// =============================================================================
// Pass 1: Pre-Bloom Temporal Anti-Aliasing Resolve (`cs_taa`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_taa(uint3 tid : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    // An external evaluation can fail after the graph has already been
    // recorded. Always cover the entire display, including upscaled edges.
    if (pc.enable_taa == 2u) {
        if (tid.x >= pc.width || tid.y >= pc.height) return;
        float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);
        gStorageImages[pc.out_history_slot][tid.xy] = gTextures[pc.hdr_slot].SampleLevel(gSamplers[3], uv, 0);
        return;
    }

    bool doTaa = (pc.enable_taa != 0u) && ((cam.camera_flags & CAMERA_FLAG_RESET_DISPLAY) == 0u);
    if (!doTaa) {
        if (tid.x >= pc.width || tid.y >= pc.height) return;
        float4 curSample = gTextures[pc.hdr_slot].Load(int3(tid.xy, 0));
        DisplayHistory empty = (DisplayHistory)0;
        gStorageImages[pc.out_history_slot][tid.xy] = float4(max(curSample.rgb, 0.0), packDisplayHistory(curSample.a < 0.5, empty));
        return;
    }

    // Cooperatively load 10x10 tile in perceptual GCS (`100` loads/WG vs `576` unshared loads = 5.76x reduction!).
    int2 maxPx = int2(int(pc.width) - 1, int(pc.height) - 1);
    int2 tileOrigin = int2(gid.xy * 8u) - int2(1, 1);
    for (uint i = lane; i < 100u; i += 64u) {
        uint ly = i / 10u;
        uint lx = i - ly * 10u;
        int2 q = clamp(tileOrigin + int2(lx, ly), int2(0, 0), maxPx);
        float4 tap = gTextures[pc.hdr_slot].Load(int3(q, 0));
        sPostTile[i] = float4(linearToGCS(tap.rgb), tap.a);
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.width || tid.y >= pc.height) return;

    float4 centerTile = sPostTile[(gtid.y + 1u) * 10u + (gtid.x + 1u)];
    bool isSky = centerTile.a < 0.5;
    DisplayHistory next = (DisplayHistory)0;

    float2 texSize = float2(pc.width, pc.height);
    float2 uv = (float2(tid.xy) + 0.5) / texSize;

    float2 vel;
    if (isSky) {
        // Analytic Sky Camera-Rotation Motion Vector (reprojects infinite sky ray via prev_view_proj!)
        float2 ndc = uv * 2.0 - 1.0;
        float4 farW = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
        float3 viewDir = normalize(farW.xyz / max(abs(farW.w), 1e-5));
        float4 curClip = mul(cam.view_proj, float4(viewDir, 0.0));
        float4 prevClip = mul(cam.prev_view_proj, float4(viewDir, 0.0));
        float2 curNdc = curClip.xy / max(abs(curClip.w), 1e-5) + cam.jitter_and_flags.xy;
        float2 prevNdc = prevClip.xy / max(abs(prevClip.w), 1e-5);
        vel = prevClip.w > 0 ? (curNdc - prevNdc) * 0.5 : float2(2.0);
    } else {
        float4 motion = gTextures[pc.motion_slot].Load(int3(tid.xy, 0));
        next.surface = displaySurface(motion.w);
        vel = motion.z > 0 ? motion.xy : float2(2.0);
    }

    float2 prevUv = uv - vel;
    float3 resolvedHdr;
    // Full-viewport check `[0, 1]` (fixes 2-pixel border shimmer caused by `0.001..0.999` cutoff!)
    if (all(prevUv >= 0.0) && all(prevUv <= 1.0)) {
        // 3x3 neighborhood stats from LDS tile in UE 5.7 perceptual GCS (`c / (c + 0.17)`).
        float2 phase = cam.jitter_and_flags.xy * (0.5 * texSize);
        float3 offsets = float3(-1, 0, 1);
        float3 wx = exp2(-6.75 * (offsets + phase.x) * (offsets + phase.x));
        float3 wy = exp2(-6.75 * (offsets + phase.y) * (offsets + phase.y));
        float3 filtered = 0;
        float changeSum = 0;
        float3 m1 = float3(0.0);
        float3 m2 = float3(0.0);
        float3 nbMin = float3(1e6);
        float3 nbMax = float3(-1e6);

        [unroll]
        for (int dy = -1; dy <= 1; ++dy) {
            uint row = uint(int(gtid.y) + 1 + dy) * 10u + uint(int(gtid.x) + 1);
            [unroll]
            for (int dx = -1; dx <= 1; ++dx) {
                float4 tap = sPostTile[uint(int(row) + dx)];
                changeSum += saturate(tap.a - 1.0);
                float3 s = tap.rgb;
                filtered += s * wx[dx + 1] * wy[dy + 1];
                m1 += s;
                m2 += s * s;
                nbMin = min(nbMin, s);
                nbMax = max(nbMax, s);
            }
        }

        float3 mean = m1 / 9.0;
        float3 sigma = sqrt(max(m2 / 9.0 - mean * mean, 0.0));

        float speed = length(vel * texSize);
        float stationary = 1.0 - saturate(speed * 1.5);
        float3 boxRange = nbMax - nbMin;
        float edgeContrast = max(boxRange.r, max(boxRange.g, boxRange.b));

        // Intersect variance AABB with `[nbMin, nbMax]` during motion to stop ghost trails;
        // relax gently only on stationary high-contrast thin features.
        float thinRelax = stationary * saturate((edgeContrast - 0.08) * 3.0);
        float clampGamma = lerp(1.25, lerp(1.65, 2.25, thinRelax), stationary);
        float3 varMin = mean - sigma * clampGamma;
        float3 varMax = mean + sigma * clampGamma;
        float3 cmin = lerp(max(nbMin, varMin), min(nbMin, varMin), thinRelax);
        float3 cmax = lerp(min(nbMax, varMax), max(nbMax, varMax), thinRelax);

        // A subpixel line can miss the entire neighborhood during one
        // Halton phase. Decay a local contrast bound across those misses.
        DisplayHistory prior = unpackDisplayHistory(gTextures[pc.history_slot].Load(int3(tid.xy, 0)).a);
        float previousRange = prior.contrast;
        float stillness = 1.0 - smoothstep(0.03, 0.4, speed);
        next.contrast = max(edgeContrast, 0.716 * previousRange) * stillness;
        float slack = saturate(previousRange - edgeContrast) * (0.74 * stillness);
        cmin -= slack;
        cmax += slack;
        float3 hist = sampleHistoryCatmullRom(pc.history_slot, prevUv, texSize);
        float3 histGcs = linearToGCS(hist);
        float3 clampedHist = clamp(histGcs, cmin, cmax);
        float3 curGcs = filtered / (dot(wx, float3(1)) * dot(wy, float3(1)));

        float baseAlpha = lerp(clamp(cam.jitter_and_flags.z * 0.50, 0.065, 0.14), 0.037, max(thinRelax, saturate(next.contrast * 2)));
        float reactive = resolveChange(centerTile.a, changeSum, histGcs, nbMin, nbMax);
        float alpha = max(reactive, lerp(baseAlpha, 0.38, saturate(speed * 0.18)));
        next.contrast *= 1 - reactive;
        float keep = deferDisplayClamp(prior, next, clampedHist - histGcs, speed, any(phase != 0), reactive);
        clampedHist = lerp(clampedHist, histGcs, keep);
        resolvedHdr = gcsToLinear(lerp(clampedHist, curGcs, alpha));
    } else {
        resolvedHdr = max(gTextures[pc.hdr_slot].Load(int3(tid.xy, 0)).rgb, 0.0);
    }

    // Tonemapping distinguishes sky from geometry at alpha 0.5.
    gStorageImages[pc.out_history_slot][tid.xy] = float4(resolvedHdr, packDisplayHistory(isSky, next));
}

// =============================================================================
// Pass 2: Post-TAA CAS + Dual-Kawase Bloom + Histogram Auto-Exposure + ACES (`cs_tonemap`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_tonemap(uint3 tid : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    // Cooperatively load 10x10 post-TAA HDR tile for 5-tap CAS (100 loads/WG vs 320 unshared!).
    int2 maxPx = int2(int(pc.width) - 1, int(pc.height) - 1);
    int2 tileOrigin = int2(gid.xy * 8u) - int2(1, 1);
    for (uint i = lane; i < 100u; i += 64u) {
        uint ly = i / 10u;
        uint lx = i - ly * 10u;
        int2 q = clamp(tileOrigin + int2(lx, ly), int2(0, 0), maxPx);
        float4 s = gTextures[pc.hdr_slot].Load(int3(q, 0));
        sPostTile[i] = float4(max(s.rgb, 0.0), s.a);
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.width || tid.y >= pc.height) return;

    uint cIdx = (gtid.y + 1u) * 10u + (gtid.x + 1u);
    float4 postSample = sPostTile[cIdx];
    float3 resolvedHdr = postSample.rgb;
    bool isSky = postSample.a < 0.5;

    float2 texSize = float2(pc.width, pc.height);
    float2 uv = (float2(tid.xy) + 0.5) / texSize;

    float ev = cam.camera_response.x;
    if (pc.exposure_bda != 0) {
        uint* exp_buf = (uint*)pc.exposure_bda;
        if (exp_buf[67] == cam.screen_and_counts.w + 1 && isfinite(asfloat(exp_buf[64]))) {
            ev = asfloat(exp_buf[64]);
        }
    }

    // True Post-TAA Contrast Adaptive Sharpening from LDS tile: exposure-normalized contrast +
    // clamped to local `[nbMin, nbMax]` to eliminate dark/bright ringing halos!
    float3 sharpHdr = resolvedHdr;
    if (!isSky && pc.enable_taa != 2u) {
        float3 nN = sPostTile[cIdx - 10u].rgb;
        float3 nS = sPostTile[cIdx + 10u].rgb;
        float3 nE = sPostTile[cIdx + 1u].rgb;
        float3 nW = sPostTile[cIdx - 1u].rgb;
        float3 nbMin = min(resolvedHdr, min(min(nN, nS), min(nE, nW)));
        float3 nbMax = max(resolvedHdr, max(max(nN, nS), max(nE, nW)));
        float3 avgNb = 0.25 * (nN + nS + nE + nW);
        float3 hiPass = resolvedHdr - avgNb;
        float invExp = rcp(max(exposeScene(float3(1.0), ev).r, 1e-4));
        float contrast = length(hiPass) / (length(resolvedHdr) + 0.25 * invExp);
        float sharpenAmt = 0.18 * saturate(1.0 - contrast * 1.8);
        sharpHdr = clamp(resolvedHdr + hiPass * sharpenAmt, nbMin, nbMax);
    }

    // Post-Process Saturated Penumbra (`M_PP_SaturatedPenumbra`, zero-cost skip when strength == 0!)
    // Isolates the shadow terminator band (`Center`, `AreaSize`, `AreaSoft`, `LightRange`) from
    // albedo-decoupled irradiance and injects saturated painterly hue/chroma instead of muddy gray.
    if (!isSky && pc.stylized_bda != 0) {
        GpuStylizedParams sty = *(GpuStylizedParams*)pc.stylized_bda;
        float strength = sty.penumbra_params.x;
        if (strength > 0.001) {
            // `GBuf_Albedo` is render-resolution (`cam.screen_and_counts.xy`) while `cs_tonemap` runs
            // at display resolution (`pc.width, pc.height`); map coordinates cleanly for DLSS / scaling.
            uint2 rSize = max(cam.screen_and_counts.xy, uint2(1u, 1u));
            uint2 rpx = min(uint2((float2(tid.xy) + 0.5) * float2(rSize) / texSize), rSize - 1u);
            float3 gAlbedo;
            uint gModel;
            float gMetal;
            unpackGbufAlbedo(gTextures[pc.gbuf_albedo_slot].Load(int3(rpx, 0)), gAlbedo, gModel, gMetal);
            if (gModel == SHADING_EMITTER) {
                gAlbedo = float3(1.0);
            }
            float lumHdr = dot(sharpHdr, float3(0.2126, 0.7152, 0.0722));
            float lumAlb = max(dot(gAlbedo, float3(0.2126, 0.7152, 0.0722)), 0.05);
            float lightRange = max(sty.penumbra_color_range.w, 0.08);
            float lightVal = saturate((lumHdr / lumAlb) / lightRange);

            float center = sty.penumbra_params.y;
            float areaSize = max(sty.penumbra_params.z, 0.02);
            float areaSoft = saturate(sty.penumbra_params.w);
            float dist = abs(lightVal - center);
            float penMask = 1.0 - smoothstep(areaSize * (1.0 - areaSoft), areaSize, dist);
            float shadowMask = 1.0 - smoothstep(max(center - areaSize * 0.65, 0.0), center + areaSize * 0.45, lightVal);

            // Boost local color saturation in the penumbra zone + rich cool shadow value/hue separation
            float3 gray = float3(lumHdr);
            float satBoost = 1.0 + penMask * min(strength, 2.8) * 0.48 + shadowMask * 0.18;
            float3 vivid = max(lerp(gray, sharpHdr, satBoost), 0.0);
            float3 penTint = lerp(float3(1.0), sty.penumbra_color_range.rgb, saturate(penMask * strength * 0.38));
            float3 shdTint = lerp(float3(1.0), sty.shadow_tint_sky.rgb, saturate(shadowMask * min(strength, 2.2) * 0.44));
            float shadowDeepen = lerp(1.0, 0.72, shadowMask * saturate(strength * 0.45));
            sharpHdr = vivid * penTint * shdTint * shadowDeepen;
        }
    }

    // Post-TAA 6-Level Dual-Kawase HDR Bloom Pyramid + 64-Bin Log-Luminance Histogram Auto-Exposure!
    float3 bloom = gTextures[pc.bloom_slot].SampleLevel(gSamplers[3], uv, 0).rgb;
    float3 mapped = acesFilmic(exposeScene(sharpHdr + bloom * 0.065, ev));
    float3 srgb = linearToSrgb(mapped);
    gStorageImages[pc.out_ldr_slot][tid.xy] = float4(srgb, 1.0);
}
