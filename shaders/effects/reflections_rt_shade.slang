// Wavefront reflection Stage 3 (Shade Off-Screen Hits): runs exclusively on
// compacted off-screen hardware surface hits at 100% active warp occupancy.
import core.common;
#include "core/weather.slang"
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "raytracing/surface_trace.slang"
#define USE_RAY_QUERY 1
#define RAY_NO_CLOSEST_HIT 1
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "material/material_eval.slang"
#include "raytracing/ray_surface.slang"
#include "raytracing/hit_lighting.slang"
#include "raytracing/secondary_radiance.slang"
#include "lighting/world_cache/world_cache.slang"
#include "effects/specular_path.slang"
#include "effects/reflections_common.slang"

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_shade(uint3 id : SV_DispatchThreadID) {
    uint job = linearThread64(id);
    if (job >= ((uint*)pc.hits)[3]) return;
    ReflPendingHit pending = reflPendingHits()[job];
    uint w = reflWidth();
    uint index = pending.pixelIdx;
    uint2 pixel = uint2(index % w, index / w);
    GpuCamera cam = *(GpuCamera*)pc.camera;
    ReflSurface surf;
    if (!loadReflSurface(cam, pixel, surf)) {
        ((uint2*)pc.signal)[index] = 0;
        return;
    }

    bool glossy = (pending.packedMeta & 16u) != 0u;
    float2 diamDist = unpackHalf2(pending.diamSsrDist);
    float3 traceDir = unpackDirection16(pending.traceDirPacked);
    SpecularHit hit;
    hit.light = unpackRadiance(pending.ssrLightPacked);
    hit.distance = diamDist.y;
    hit.confidence = float(pending.packedMeta >> 16) * (1.0 / 65535.0);
    hit.source = (pending.packedMeta >> 1) & 7u;

    float3 start = offsetSurface(surf.p, surf.n, traceDir);
    float originW = asfloat(pending._pad);
    float3 point = start + pending.rayT * traceDir;

    float2 bary = unpackUnorm16x2(pending.baryPacked);
    float2 o0 = unpackHalf2(pending.obj0);
    float2 o1 = unpackHalf2(pending.obj1);
    float2 o2 = unpackHalf2(pending.obj2);
    float2 o3 = unpackHalf2(pending.obj3);
    float2 o4 = unpackHalf2(pending.obj4PropW);

    RayHit ray;
    ray.t = pending.rayT;
    ray.diameter = diamDist.x;
    ray.instance = pending.instance;
    ray.cluster = pending.cluster;
    ray.primitive = pending.primitive;
    ray.front = (pending.packedMeta & 1u) != 0u;
    ray.weights = float3(1.0 - bary.x - bary.y, bary);
    ray.objectToWorld = float3x3(
        float3(o0.x, o0.y, o1.x),
        float3(o1.y, o2.x, o2.y),
        float3(o3.x, o3.y, o4.x)
    );
    ray.normalToWorld = inverseTranspose3x3(ray.objectToWorld);

    SurfaceData s;
    float speed = 0.0;
    bool dynamic = false;
    bool wantCache = (pc.cache != 0 && surf.width > 0.15);
    bool validHit = wantCache
        ? hitSurfaceMotion(cam, pc.bindings, ray, point, traceDir, s, speed, dynamic)
        : hitSurface(cam, pc.bindings, ray, point, traceDir, s);
    if (validHit) {
        float3 value = 0;
        bool reused = false;
        if (wantCache && !dynamic && s.rough > 0.25) {
            float3 diffResp = diffuseResponse(s);
            if (any(diffResp > 0)) {
                uint rev = ((GpuMaterial*)cam.cull_materials_bda)[s.material].revision;
                SurfaceRecord key = makeSurface(cam, s.p, s.ng, rev, diffResp, s.emission);
                RadianceRecord old;
                if (readCache(cam, pc.cache, key, old)) {
                    value = unpackRadiance(old.outgoing);
                    reused = true;
                    incrementCounter(viewFeedback(cam), FB_CACHE_REFLECTED);
                }
            }
        }
        if (!reused) value = outgoingRadiance(cam, pc.tlas, pc.skySh, reflSky(), traceDir, s, index);

        const float nearRange = 2.0;
        float extent = reflExtent(surf.width);
        float farWeight = reflFarWeight(surf.width, surf.energy, originW);
        float weight = lerp(1.0, farWeight, smoothstep(0.5 * nearRange, nearRange, ray.t));
        float wBlend = (1.0 - hit.confidence) * weight
            * (1.0 - smoothstep(0.75 * extent, extent, ray.t));
        float total = wBlend + hit.confidence;
        if (wBlend > hit.confidence) {
            hit.source = 3;
            hit.distance = ray.t;
        }
        hit.light = lerp(hit.light, value, wBlend / max(total, 1e-6));
        hit.confidence = total;
    }

    hit.confidence *= 1.0 - smoothstep(60.0, 95.0, originW);
    if (glossy) {
        ((SpecularPath*)pc.current)[index].distance = hit.confidence < 0.002 ? 0 : hit.distance;
        hit.light *= o4.y;
    }
    ((uint2*)pc.signal)[index] = packReflResult(pixel, index, surf, hit);
}
