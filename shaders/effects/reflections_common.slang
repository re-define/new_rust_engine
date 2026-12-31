#ifndef REFLECTIONS_COMMON_INCLUDED
#define REFLECTIONS_COMMON_INCLUDED

#include "sampling/dispatch_queue.slang"
#include "effects/reflection_filter.slang"

struct ReflectionPush {
    uint64_t camera, visibility, environment, signal;
    uint64_t tlas, bindings, skySh, cache, directional;
    uint64_t previous, current;
    uint64_t work, hits;
    uint lighting, gbuf, luts, temporal;
    uint output_motion, width_height;
};
[[vk::push_constant]] ConstantBuffer<ReflectionPush> pc;

uint reflWidth()  { return pc.width_height & 0xffffu; }
uint reflHeight() { return pc.width_height >> 16; }
uint reflNormal() { return pc.gbuf >> 16; }
uint reflAlbedo() { return pc.gbuf & 0xffffu; }
uint reflSky()    { return pc.luts >> 16; }
uint reflBrdf()   { return pc.luts & 0xffffu; }
uint reflMotion() { return pc.output_motion >> 16; }
uint reflOutput() { return pc.output_motion & 0xffffu; }

struct ReflPendingHit {
    uint pixelIdx;
    float rayT;
    uint instance;
    uint cluster;
    uint primitive;
    uint packedMeta; // bit 0: front, bits 1..3: ssrSource, bit 4: glossy, bits 16..31: ssrConf unorm16
    uint baryPacked;
    uint traceDirPacked;
    uint ssrLightPacked;
    uint diamSsrDist;
    uint obj0;
    uint obj1;
    uint obj2;
    uint obj3;
    uint obj4PropW;
    uint _pad;
};

ReflPendingHit* reflPendingHits() {
    static_assert(sizeof(ReflPendingHit) == STRIDE_REFL_PENDING_HIT,
        "ReflPendingHit stride differs from host allocation");
    return (ReflPendingHit*)(pc.hits + 16);
}

struct ReflSurface {
    float3 p, n, dir, base;
    float rough, width, coat, coatRough, energy;
};

bool loadReflSurface(GpuCamera cam, uint2 pixel, out ReflSurface s) {
    s = (ReflSurface)0;
    float4 rawN = gTextures[reflNormal()].Load(int3(pixel, 0));
    if (!hasGbufNormal(rawN) || rawN.w > 0.005) return false;
    s.rough = clamp(rawN.z, 0.08, 0.99);
    float4 coatParam = float4(0.0);
    bool hasCoatParam = false;
    if (s.rough >= TRACE_ROUGHNESS_LIMIT) {
        if ((pc.temporal & 2u) == 0u) return false;
        // Matte base when scene has clearcoat: check coat before GBuf_Albedo, Vis64, and octDecode.
        coatParam = ((GpuMaterial*)cam.cull_materials_bda)[surfaceKey(cam, pixel) & 1023u].coat;
        hasCoatParam = true;
        float coatRough = max(coatParam.y, 0.06);
        if (coatParam.x <= 0.0 || coatRough >= TRACE_ROUGHNESS_LIMIT) return false;
    }

    float3 color;
    float metal;
    uint shading;
    unpackGbufAlbedo(gTextures[reflAlbedo()].Load(int3(pixel, 0)), color, shading, metal);
    if (shading != SHADING_PBR && shading != SHADING_WATER && shading != SHADING_TERRAIN) return false;
    if (!reconstructWorldPosFromVis64(cam, pc.visibility, pixel, cam.screen_and_counts.xy, s.p)) return false;
    s.n = octDecode(rawN.xy);
    float3 view = normalize(-s.p);
    float nv = dot(s.n, view);
    if (nv < 0.015) return false;
    s.dir = reflect(-view, s.n);

    if (!hasCoatParam) {
        coatParam = ((GpuMaterial*)cam.cull_materials_bda)[surfaceKey(cam, pixel) & 1023u].coat;
    }
    Lobes l = (Lobes)0;
    float r = (coatParam.w - 1.0) / (coatParam.w + 1.0);
    l.f0 = r * r;
    l.coat = coatParam.x;
    l.coatRough = max(coatParam.y, 0.06);
    s.width = l.coat > 0.0 ? min(s.rough, l.coatRough) : s.rough;
    float t = coatTransmission(l, nv);
    uint brdfSlot = reflBrdf();
    float baseW = traceWeight(s.rough);
    s.base = baseW > 0.0
        ? layerSpecular(l, color, metal, nv, s.rough, brdfSlot) * (t * t * baseW)
        : float3(0.0);
    s.coat = 0.0;
    s.coatRough = l.coatRough;
    if (l.coat > 0.0) {
        float coatW = traceWeight(l.coatRough);
        if (coatW > 0.0) {
            float2 f = gTextures[brdfSlot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], float2(nv, l.coatRough), 0).rg;
            s.coat = (0.04 * f.x + f.y) * l.coat * coatW;
        }
    }
    s.energy = s.coat + max(s.base.r, max(s.base.g, s.base.b));
    return s.energy >= 0.001;
}

struct SpecularHit {
    float3 light;
    float distance, confidence;
    uint source;
};

uint2 packReflResult(uint2 pixel, uint index, ReflSurface s, SpecularHit hit) {
    if (hit.confidence < 0.002) return 0;
    float3 old = unpackRadiance(((uint*)pc.environment)[index]);
    float occlusion = gTextures[pc.lighting].Load(int3(pixel, 0)).a;
    // Replace each lobe in proportion to its own roughness. Rough substrates
    // under glossy clearcoat retain their broad environment response.
    uint skySlot = reflSky();
    float3 sky = sampleSkyPrefilter(skySlot, s.dir, s.rough) * s.base;
    if (s.coat > 0) sky += sampleSkyPrefilter(skySlot, s.dir, s.coatRough) * s.coat;
    float3 delta = (hit.light * (s.base + s.coat) - sky) * occlusion;
    float3 specular = max(old + delta, 0);
    // Distance in 1/64 m (clamped to 13 bits = 8191 so >=128m hits never corrupt bits 13..15!),
    // confidence, source and perceptual roughness.
    uint metadata = min(uint(round(max(hit.distance, 0.0) * 64.0)), 8191u)
        | (uint(round(saturate(hit.confidence) * 255.0)) << 16)
        | (hit.source << 24)
        | (uint(round(s.width * 63.0)) << 26);
    return uint2(packRadiance(specular), metadata);
}

float reflFarWeight(float rough, float energy, float originW) {
    return (1 - smoothstep(0.25, 0.36, rough))
        * smoothstep(0.012, 0.045, energy)
        * (1 - smoothstep(52.0, 82.0, originW));
}

float reflExtent(float rough) {
    return lerp(94.0, 18.0, saturate(rough * rough * 4.0));
}

// Blend a traced/directional/on-screen ray hit into the accumulated SSR hit (`reflections_rt_trace` & `reflections_rt_shade`).
void blendReflHit(
    inout SpecularHit hit,
    float3 value,
    float rayT,
    float fraction,
    float extent,
    float farWeight,
    uint sourceKind
) {
    const float nearRange = 2.0;
    float weight = lerp(1.0, farWeight, smoothstep(0.5 * nearRange, nearRange, rayT));
    float wBlend = fraction * (1.0 - hit.confidence) * weight
        * (1.0 - smoothstep(0.75 * extent, extent, rayT));
    float total = wBlend + hit.confidence;
    if (wBlend > hit.confidence) {
        hit.source = sourceKind;
        hit.distance = rayT;
    }
    hit.light = lerp(hit.light, value, wBlend / max(total, 1e-6));
    hit.confidence = total;
}

float reflDepthAt(float2 uv) {
    uint w = reflWidth(), h = reflHeight();
    uint2 sz = uint2(w, h);
    uint2 pixel = min(uint2(saturate(uv) * float2(sz)), sz - 1);
    return asfloat(((uint*)pc.visibility)[(pixel.y * w + pixel.x) * 2u + 1u]);
}

float3 reflProjectToScreen(float4 clip) {
    float3 ndc = clip.xyz / clip.w;
    return float3(ndc.xy * 0.5 + 0.5, ndc.z);
}

float reflConeRadius(float pixels, float rough) {
    return clamp(pixels * rough * rough * 0.38, 0.5, 5.5);
}

// Project once, then linearly interpolate reciprocal depth along the screen segment.
// Reject depth discontinuities instead of reflecting a foreground silhouette onto
// the surface behind it. Only read the G-buffer where the ray remains on screen.
float3 traceSsr(float4 origin, float4 step, float rough, float2 size, float jitter, out float cone) {
    cone = 0;
    float lengthLimit = reflExtent(rough);
    if (step.w < 0.0)
        lengthLimit = min(lengthLimit, (origin.w - 0.12) / -step.w);
    if (lengthLimit <= 0.1) return 0;
    float3 p = reflProjectToScreen(origin);
    float3 ray = reflProjectToScreen(origin + step * lengthLimit) - p;
    float2 edge = lerp(p.xy, 1.0 - p.xy, float2(ray.x >= 0.0 ? 1.0 : 0.0, ray.y >= 0.0 ? 1.0 : 0.0));
    float2 limits = edge / max(abs(ray.xy), 1e-6);
    ray *= saturate(min(limits.x, limits.y));
    float pixels = length(ray.xy * size);
    if (pixels < 2) return 0;
    float previous = 0;
    bool inFront = false;
    uint count = clamp(uint(pixels * 0.52), 6u, 36u);
    float invCount = 1.0 / float(count);
    float thickness = 0.032 + 0.07 / max(origin.w, 0.5);
    [loop]
    for (uint base = 1u; base <= count; base += 4u) {
        uint idx0 = base;
        uint idx1 = min(base + 1u, count);
        uint idx2 = min(base + 2u, count);
        uint idx3 = min(base + 3u, count);
        float4 f4 = saturate((float4(float(idx0), float(idx1), float(idx2), float(idx3)) - 0.5 + jitter) * invCount);
        float4 s4 = f4 * (0.22 + 0.78 * f4);
        float2 uv0 = p.xy + ray.xy * s4.x;
        float2 uv1 = p.xy + ray.xy * s4.y;
        float2 uv2 = p.xy + ray.xy * s4.z;
        float2 uv3 = p.xy + ray.xy * s4.w;
        float4 z4 = p.z + ray.z * s4;
        // Issue 4 independent 32-bit vis64 depth loads back-to-back for 4x MLP (UE5 SSRT_SAMPLE_BATCH_SIZE 4).
        float4 surf4 = float4(
            reflDepthAt(uv0),
            reflDepthAt(uv1),
            reflDepthAt(uv2),
            reflDepthAt(uv3)
        );
        // In reverse-Z a crossing is a front sample followed by a behind sample.
        // Carry the last sample across batches. The short tail repeats its last
        // index, so it cannot introduce any extra crossings.
        bool4 front = surf4 <= z4;
        uint mask = uint(front.x) | (uint(front.y) << 1) | (uint(front.z) << 2) | (uint(front.w) << 3);
        uint crossings = ((mask << 1) | uint(inFront)) & ~mask & 15u;
        float4 lower = float4(previous, s4.xyz);
        previous = s4.w;
        inFront = front.w;
        [loop]
        while (crossings != 0u) {
            uint k = firstbitlow(crossings);
            crossings &= crossings - 1u;
            // Static swizzles keep the three values in registers on Slang's SPIR-V path.
            float3 bracket = k == 0u ? float3(lower.x, s4.x, surf4.x) :
                             k == 1u ? float3(lower.y, s4.y, surf4.y) :
                             k == 2u ? float3(lower.z, s4.z, surf4.z) :
                                       float3(lower.w, s4.w, surf4.w);
            float low = bracket.x, high = bracket.y;
            float hitDepth = bracket.z;
            [unroll]
            for (uint j = 0; j < 5; ++j) {
                float mid = (low + high) * 0.5;
                float3 at = p + ray * mid;
                float d = reflDepthAt(at.xy);
                if (d <= at.z) low = mid;
                else { high = mid; hitDepth = d; }
            }
            float3 hit = p + ray * high;
            float relativeError = (hitDepth - hit.z) / max(hitDepth, 1e-7);
            if (relativeError > thickness || high * pixels < 1.8) continue;
            float2 border = min(hit.xy, 1.0 - hit.xy);
            float fade = smoothstep(0.002, 0.072, min(border.x, border.y));
            float confidence = fade * (1.0 - smoothstep(thickness * 0.35, thickness, relativeError));
            cone = reflConeRadius(high * pixels, rough);
            return float3(hit.xy, confidence);
        }
    }
    return 0;
}

float3 reflRadiance(float2 uv) {
    return gTextures[pc.lighting].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], uv, 0).rgb;
}

float3 reflScreenLight(float2 uv, float cone) {
    float2 dx = float2(cone / float(reflWidth()), 0);
    float2 dy = float2(0, cone / float(reflHeight()));
    return reflectionCone(
        reflRadiance(uv),
        reflRadiance(uv - dx),
        reflRadiance(uv + dx),
        reflRadiance(uv - dy),
        reflRadiance(uv + dy)
    );
}

// Shared SSR trace + world-space plane-error validation without shading
// so callers can run extra visibility checks before the 5-tap `reflScreenLight` cone filter.
SpecularHit evalSsrGeometry(
    GpuCamera cam, uint2 pixel, float3 start, float4 origin, float3 dir, float rough,
    out float2 outSsrUv, out float outCone
) {
    SpecularHit hit = (SpecularHit)0;
    outSsrUv = 0;
    outCone = 0;
    uint w = reflWidth(), h = reflHeight();
    float cone = 0;
    float jit = interleavedGradient(pixel, cam.screen_and_counts.w);
    float3 ssr = traceSsr(origin, mul(cam.view_proj, float4(dir, 0)), rough, float2(w, h), jit, cone);
    if (ssr.z > 0) {
        float extent = reflExtent(rough);
        float3 q;
        uint2 px = min(uint2(ssr.xy * cam.screen_and_counts.xy), cam.screen_and_counts.xy - 1);
        if (reconstructWorldPosFromVis64(cam, pc.visibility, px, cam.screen_and_counts.xy, q)) {
            float t = dot(q - start, dir);
            float error = length(q - start - t * dir);
            float limit = 0.035 + length(q) * 2.5 / float(h);
            if (t > 0.02 && error < limit) {
                outSsrUv = ssr.xy;
                outCone = cone;
                hit.confidence = ssr.z * (1 - smoothstep(0.3 * limit, limit, error))
                    * (1 - smoothstep(0.6 * extent, extent, t));
                hit.distance = t;
                hit.source = 1;
            }
        }
    }
    return hit;
}

SpecularHit evalSsrHit(GpuCamera cam, uint2 pixel, float3 start, float4 origin, float3 dir, float rough) {
    float2 ssrUv;
    float cone;
    SpecularHit hit = evalSsrGeometry(cam, pixel, start, origin, dir, rough, ssrUv, cone);
    if (hit.confidence > 0) {
        hit.light = reflScreenLight(ssrUv, cone);
    }
    return hit;
}

#endif
