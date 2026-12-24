// Wavefront reflection Stage 3 (Shade Off-Screen Hits): runs exclusively on
// compacted off-screen hardware surface hits at 100% active warp occupancy.
import common;
#include "weather.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#define USE_RAY_QUERY 1
#define RAY_NO_CLOSEST_HIT 1
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "hit_lighting.slang"
#include "secondary_radiance.slang"
#include "world_cache.slang"
#include "specular_path.slang"
#include "reflections_common.slang"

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
    SpecularHit hit;
    hit.light = unpackRadiance(pending.ssrLightPacked);
    hit.distance = pending.ssrDist;
    hit.confidence = float(pending.packedMeta >> 16) * (1.0 / 65535.0);
    hit.source = (pending.packedMeta >> 1) & 7u;

    float3 start = offsetSurface(surf.p, surf.n, pending.traceDir);
    float4 origin = mul(cam.view_proj, float4(start, 1));
    float3 point = start + pending.rayT * pending.traceDir;

    RayHit ray;
    ray.t = pending.rayT;
    ray.diameter = pending.diameter;
    ray.instance = pending.instance;
    ray.cluster = pending.cluster;
    ray.primitive = pending.primitive;
    ray.front = (pending.packedMeta & 1u) != 0u;
    ray.weights = float3(1.0 - pending.bary.x - pending.bary.y, pending.bary);
    ray.objectToWorld = float3x3(pending.objRow0, pending.objRow1, pending.objRow2);
    ray.normalToWorld = inverseTranspose3x3(ray.objectToWorld);

    SurfaceData s;
    float speed;
    bool dynamic;
    if (hitSurfaceMotion(cam, pc.bindings, ray, point, pending.traceDir, s, speed, dynamic)) {
        float3 value = 0;
        bool reused = false;
        if (pc.cache != 0 && surf.width > 0.15 && s.rough > 0.25 && any(diffuseResponse(s) > 0)) {
            uint rev = ((GpuMaterial*)cam.cull_materials_bda)[s.material].revision;
            SurfaceRecord key = makeSurface(cam, s.p, s.ng, rev, diffuseResponse(s), s.emission);
            RadianceRecord old;
            if (!dynamic && readCache(cam, pc.cache, key, old)) {
                value = unpackRadiance(old.outgoing);
                reused = true;
                incrementCounter(viewFeedback(cam), FB_CACHE_REFLECTED);
            }
        }
        if (!reused) value = outgoingRadiance(cam, pc.tlas, pc.bindings, pc.skySh, s);

        const float nearRange = 2.0;
        float extent = reflExtent(surf.width);
        float farWeight = reflFarWeight(surf.width, surf.energy, origin.w);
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

    hit.confidence *= 1.0 - smoothstep(60.0, 95.0, origin.w);
    if (glossy) {
        ((SpecularPath*)pc.current)[index].distance = hit.confidence < 0.002 ? 0 : hit.distance;
        hit.light *= pending.proposalWeight;
    }
    ((uint2*)pc.signal)[index] = packReflResult(pixel, index, surf, hit);
}
