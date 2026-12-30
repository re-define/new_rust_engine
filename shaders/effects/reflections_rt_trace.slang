// Wavefront reflection Stage 2 (Trace Only): runs exclusively on active
// compacted pixels with zero material VM / WorldCache / light-grid register pressure.
// Resolves misses, SSR, directional-cache, and screen-projected hits directly,
// queuing only off-screen hardware surface hits to Stage 3 (reflections_rt_shade).
import core.common;
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "raytracing/surface_trace.slang"
#define USE_RAY_QUERY 1
#define RAY_TRACE_ONLY 1
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "raytracing/ray_surface.slang"
#include "raytracing/secondary_radiance.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/radiance/radiance_cache.slang"
#include "effects/reflections_common.slang"
#include "effects/restir_reflections.slang"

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
    uint h = reflHeight();
    float extent = reflExtent(s.width);
    const float nearRange = 2.0;
    float farWeight = reflFarWeight(s.width, s.energy, origin.w);
    if ((cam.camera_flags & CAMERA_FLAG_REFLECTION_SSR) != 0) {
        float2 ssrUv;
        float ssrCone;
        hit = evalSsrGeometry(cam, pixel, start, origin, traceDir, s.width, ssrUv, ssrCone);
        // A depth crossing can be a silhouette or a back face. Require the same
        // visible surface and distance budget as a projected hardware hit before 5-tap shading.
        if (hit.confidence > 0) {
            uint2 px;
            float2 uv;
            if (!visibleProjection(cam, pc.visibility, reflNormal(), start + hit.distance * traceDir, traceDir, px, uv))
                hit = (SpecularHit)0;
            else {
                hit.light = reflScreenLight(ssrUv, ssrCone);
                hit.confidence *= lerp(1.0, farWeight, smoothstep(0.5 * nearRange, nearRange, hit.distance));
            }
        }
    }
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
                    float pixels = length((uv - reflProjectToScreen(origin).xy) * cam.screen_and_counts.xy);
                    value = reflScreenLight(uv, reflConeRadius(pixels, s.width));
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
                pending._pad = asuint(origin.w);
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
