// Wavefront reflection Stage 2 (Trace Only): runs exclusively on active
// compacted pixels with zero material VM / WorldCache / light-grid register pressure.
// Resolves misses, SSR, directional-cache, and screen-projected hits directly,
// queuing only off-screen hardware surface hits to Stage 3 (reflections_rt_shade).
import common;
#include "weather.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#define USE_RAY_QUERY 1
#define RAY_TRACE_ONLY 1
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "ray_surface.slang"
#include "secondary_radiance.slang"
#include "world_lights.slang"
#include "radiance_cache.slang"
#include "reflection_filter.slang"
#include "reflections_common.slang"

float depthAt(float2 uv) {
    uint w = reflWidth(), h = reflHeight();
    uint2 sz = uint2(w, h);
    uint2 pixel = min(uint2(saturate(uv) * float2(sz)), sz - 1);
    uint64_t v = ((uint64_t*)pc.visibility)[pixel.y * w + pixel.x];
    return asfloat(uint(v >> 32ull));
}

float3 projectToScreen(float4 clip) {
    float3 ndc = clip.xyz / clip.w;
    return float3(ndc.xy * 0.5 + 0.5, ndc.z);
}

float coneRadius(float pixels, float rough) {
    return clamp(pixels * rough * rough * 0.38, 0.5, 5.5);
}

float3 traceSsr(float4 origin, float4 step, float rough, float2 size, out float cone) {
    cone = 0;
    float lengthLimit = lerp(94.0, 18.0, saturate(rough * rough * 4.0));
    if (step.w < 0.0)
        lengthLimit = min(lengthLimit, (origin.w - 0.12) / -step.w);
    if (lengthLimit <= 0.1) return 0;
    float3 p = projectToScreen(origin);
    float3 ray = projectToScreen(origin + step * lengthLimit) - p;
    float2 edge = lerp(p.xy, 1.0 - p.xy, float2(ray.x >= 0.0 ? 1.0 : 0.0, ray.y >= 0.0 ? 1.0 : 0.0));
    float2 limits = edge / max(abs(ray.xy), 1e-6);
    ray *= saturate(min(limits.x, limits.y));
    float pixels = length(ray.xy * size);
    if (pixels < 2) return 0;
    float previous = 0;
    bool inFront = false;
    uint count = clamp(uint(pixels * 0.52), 6u, 36u);
    [loop]
    for (uint i = 1; i <= count; ++i) {
        float f = float(i) / float(count);
        float s = f * (0.22 + 0.78 * f);
        float3 samplePos = p + ray * s;
        float surface = depthAt(samplePos.xy);
        if (surface <= samplePos.z) {
            previous = s;
            inFront = true;
            continue;
        }
        if (!inFront) continue;
        float low = previous, high = s;
        [unroll]
        for (uint j = 0; j < 5; ++j) {
            float mid = (low + high) * 0.5;
            float3 at = p + ray * mid;
            if (depthAt(at.xy) <= at.z) low = mid;
            else high = mid;
        }
        float3 hit = p + ray * high;
        float hitDepth = depthAt(hit.xy);
        float relativeError = (hitDepth - hit.z) / max(hitDepth, 1e-7);
        float thickness = 0.032 + 0.07 / max(origin.w, 0.5);
        inFront = false;
        if (relativeError > thickness || high * pixels < 1.8) continue;
        float2 border = min(hit.xy, 1.0 - hit.xy);
        float fade = smoothstep(0.002, 0.072, min(border.x, border.y));
        float confidence = fade * (1.0 - smoothstep(thickness * 0.35, thickness, relativeError));
        cone = coneRadius(high * pixels, rough);
        return float3(hit.xy, confidence);
    }
    return 0;
}

float3 radiance(float2 uv) {
    return gTextures[pc.lighting].SampleLevel(gSamplers[3], uv, 0).rgb;
}

float3 screenLight(float2 uv, float cone) {
    float2 dx = float2(cone / float(reflWidth()), 0);
    float2 dy = float2(0, cone / float(reflHeight()));
    return reflectionCone(radiance(uv), radiance(uv - dx), radiance(uv + dx),
                          radiance(uv - dy), radiance(uv + dy));
}

#include "restir_reflections.slang"

void traceCompacted<let reuse:bool>(uint3 id) {
    uint job = linearThread64(id);
    if (job >= ((uint*)pc.work)[3]) return;
    uint w = reflWidth();
    uint index = ((uint*)(pc.work + 16))[job];
    uint2 pixel = uint2(index % w, index / w);
    GpuCamera cam = *(GpuCamera*)pc.camera;
    ReflSurface s;
    if (!loadReflSurface(cam, pixel, s)) {
        ((uint2*)pc.signal)[index] = 0;
        return;
    }
    bool glossy = reuse && s.width > 0.20;
    GlossySample proposal = (GlossySample)0;
    if (glossy) proposal = resampleGlossy(cam, pixel, index, s.p, s.n, s.dir, s.width);
    float3 traceDir = glossy ? proposal.direction : s.dir;

    SpecularHit hit = (SpecularHit)0;
    float3 start = offsetSurface(s.p, s.n, traceDir);
    float4 origin = mul(cam.view_proj, float4(start, 1));
    if (origin.w < 0.12 || origin.w > 95.0) {
        if (glossy) {
            proposal.path.distance = 0;
            ((SpecularPath*)pc.current)[index] = proposal.path;
        }
        ((uint2*)pc.signal)[index] = 0;
        return;
    }
    float cone = 0;
    float3 ssr = 0;
    uint h = reflHeight();
    if ((cam.camera_flags & CAMERA_FLAG_HARDWARE_TRACE) == 0)
        ssr = traceSsr(origin, mul(cam.view_proj, float4(traceDir, 0)), s.width, float2(w, h), cone);
    float extent = reflExtent(s.width);
    if (ssr.z > 0) {
        float3 q;
        uint2 px = min(uint2(ssr.xy * cam.screen_and_counts.xy), cam.screen_and_counts.xy - 1);
        if (reconstructWorldPosFromVis64(cam, pc.visibility, px, cam.screen_and_counts.xy, q)) {
            float t = dot(q - start, traceDir);
            float error = length(q - start - t * traceDir);
            float limit = 0.035 + length(q) * 2.5 / float(h);
            if (t > 0.02 && error < limit) {
                hit.light = screenLight(ssr.xy, cone);
                hit.confidence = ssr.z * (1 - smoothstep(0.3 * limit, limit, error))
                    * (1 - smoothstep(0.6 * extent, extent, t));
                hit.distance = t;
                hit.source = 1;
            }
        }
    }

    const float nearRange = 2.0;
    float farWeight = reflFarWeight(s.width, s.energy, origin.w);
    if (hit.confidence < 0.94) {
        RayHit ray;
        RcRegion region = (RcRegion)0;
        bool clip = farWeight > 0.0 && s.width >= 0.265 && pc.directional != 0
            && rcCovered(cam, pc.directional, s.p, region);
        float limit = clip ? min(extent, max(10.0, rcNearEnd(region.level))) : extent;
        float rayLimit = farWeight > 0.0 ? limit : nearRange;
        float spread = max(1.0 / float(h), 0.25 * s.width * s.width);
        bool found = closestSurface(cam, pc.bindings, pc.tlas, start, traceDir, rayLimit, spread, ray);
        float fraction = 1;
        FarLighting far = (FarLighting)0;
        bool sampled = false;
        if (!found && limit < extent) {
            sampled = rcInterpolate(cam, pc.directional, region, s.p, traceDir, limit, extent, true, far);
            if (sampled) {
                incrementCounter(viewFeedback(cam), FB_RC_REFLECTED);
                fraction = far.hitWeight;
                ray.t = far.distance;
            } else {
                found = closestSurfaceFrom(cam, pc.bindings, pc.tlas, start, traceDir, limit, extent, spread, ray);
            }
        }
        if (found || (sampled && fraction > 0.001)) {
            float3 point = start + ray.t * traceDir;
            float3 value = far.radiance;
            bool onScreen = false;
            if (found) {
                uint2 px;
                float2 uv;
                onScreen = visibleProjection(cam, pc.visibility, reflNormal(), point, traceDir, px, uv);
                if (onScreen) onScreen = matchesRayMaterial(pc.bindings, ray, surfaceKey(cam, px) & 1023u);
                if (onScreen) {
                    float pixels = length((uv - projectToScreen(origin).xy) * cam.screen_and_counts.xy);
                    value = screenLight(uv, coneRadius(pixels, s.width));
                }
            }
            if (found && !onScreen) {
                if (glossy) {
                    proposal.path.distance = 0;
                    ((SpecularPath*)pc.current)[index] = proposal.path;
                }
                ReflPendingHit pending;
                pending.pixelIdx = index;
                pending.rayT = ray.t;
                pending.instance = ray.instance;
                pending.cluster = ray.cluster;
                pending.primitive = ray.primitive;
                uint conf16 = uint(round(saturate(hit.confidence) * 65535.0));
                pending.packedMeta = (ray.front ? 1u : 0u)
                    | ((hit.source & 7u) << 1)
                    | (glossy ? 16u : 0u)
                    | (conf16 << 16);
                pending.baryPacked = packUnorm16x2(ray.weights.yz);
                pending.traceDirPacked = packDirection16(traceDir);
                pending.ssrLightPacked = packRadiance(hit.light);
                pending.diamSsrDist = packHalf2(float2(ray.diameter, hit.distance));
                pending.obj0 = packHalf2(ray.objectToWorld[0].xy);
                pending.obj1 = packHalf2(float2(ray.objectToWorld[0].z, ray.objectToWorld[1].x));
                pending.obj2 = packHalf2(ray.objectToWorld[1].yz);
                pending.obj3 = packHalf2(ray.objectToWorld[2].xy);
                pending.obj4PropW = packHalf2(float2(ray.objectToWorld[2].z, glossy ? proposal.weight : 1.0));
                pending._pad = 0;
                reflPendingHits()[appendJob64((uint*)pc.hits)] = pending;
                return;
            }
            float weight = lerp(1.0, farWeight, smoothstep(0.5 * nearRange, nearRange, ray.t));
            float wBlend = fraction * (1 - hit.confidence) * weight
                * (1 - smoothstep(0.75 * extent, extent, ray.t));
            float total = wBlend + hit.confidence;
            if (wBlend > hit.confidence) {
                hit.source = onScreen ? 2 : 3;
                hit.distance = ray.t;
            }
            hit.light = lerp(hit.light, value, wBlend / max(total, 1e-6));
            hit.confidence = total;
        }
    }

    hit.confidence *= 1.0 - smoothstep(60.0, 95.0, origin.w);
    if (glossy) {
        proposal.path.distance = hit.confidence < 0.002 ? 0 : hit.distance;
        ((SpecularPath*)pc.current)[index] = proposal.path;
        hit.light *= proposal.weight;
    }
    ((uint2*)pc.signal)[index] = packReflResult(pixel, index, s, hit);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_trace(uint3 id : SV_DispatchThreadID) { traceCompacted<false>(id); }

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_trace_resampled(uint3 id : SV_DispatchThreadID) { traceCompacted<true>(id); }
