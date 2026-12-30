// Wavefront GI Stage 2 (Decode Hits + Screen/WorldCache Resolve — Pure Compute):
// Zero RayQuery instructions. Evaluates screen hits before matrix inverse-transpose or
// vertex/material decoding, resolves WorldCache hits, runs unbiased Russian Roulette
// 2nd-bounce enqueueing, and compacts only uncached diffuse hits into Stage 3 (`Gi12ShadeHits`).
import core.common;
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "raytracing/surface_trace.slang"
#include "lighting/world_cache/world_cache.slang"
#include "lighting/radiance/probe_volume.slang"
#include "lighting/radiance/probe_support.slang"
#include "lighting/radiance/probe_directions.slang"
#include "lighting/gi/gi_control.slang"
#define USE_RAY_QUERY 1
#define RAY_NO_CLOSEST_HIT 1
#define RAY_NO_SHADOW_RAY 1
#define PROBE_FAST_MATERIAL 1
#include "raytracing/ray_coverage.slang"
#include "material/material_eval.slang"
#include "raytracing/ray_surface.slang"

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, sky, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

#define GI_DECODE_ONLY 1
#include "lighting/gi/gi_surface.slang"

struct BounceJob {
    float3 origin;
    uint slot;
    uint direction;
    uint throughput;
};

struct GiPendingHit {
    uint slot;
    float t;
    uint instance;
    uint cluster;
    uint primitive;
    uint flags;
    float2 bary;
    float3x3 objectToWorld;
    uint _pad;
};

struct GiShadeJob {
    float3 p;
    uint output;
    uint ng;
    uint path;
    uint n;
    uint weight;
    uint diffuse;
    uint emission;
};

GiPendingHit* giPendingHits(uint64_t queue) {
    static_assert(sizeof(GiPendingHit) == STRIDE_GI_PENDING_HIT,
        "GiPendingHit stride differs from host allocation");
    return (GiPendingHit*)(queue + 16);
}

BounceJob* bounceJobs(uint64_t queue) {
    static_assert(sizeof(BounceJob) == STRIDE_BOUNCE_JOB,
        "BounceJob stride differs from host allocation");
    return (BounceJob*)(queue + 16);
}

GiShadeJob* giShadeJobs(uint64_t queue) {
    static_assert(sizeof(GiShadeJob) == STRIDE_GI_SHADE_JOB,
        "GiShadeJob stride differs from host allocation");
    return (GiShadeJob*)(queue + 16);
}

void enqueueBounce(float3 origin, float3 direction, float3 weight, uint slot) {
    uint* queue = (uint*)pc.scratch;
    BounceJob job;
    job.origin = origin;
    job.slot = slot;
    job.direction = packDirection16(direction);
    job.throughput = packRadiance(weight);
    bounceJobs(pc.scratch)[appendJob64(queue)] = job;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_decode_hits(uint3 id : SV_DispatchThreadID) {
    uint idx = linearThread64(id);
    if (idx >= ((uint*)pc.historySrc)[3]) return;
    GiPendingHit h = giPendingHits(pc.historySrc)[idx];
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint64_t fb = viewFeedback(cam);

    bool continuation = (h.slot & 0x80000000u) != 0u;
    uint rawIndex = h.slot & 0x7fffffffu;

    float3 point = 0, origin = 0, dir = 0, weight = 1;
    uint output = 0;
    float area = 0, depth = 0, speed = 0;
    if (continuation) {
        BounceJob bjob = bounceJobs(pc.scratch)[rawIndex];
        output = bjob.slot;
        point = bjob.origin;
        origin = bjob.origin;
        dir = unpackDirection16(bjob.direction);
        weight = unpackRadiance(bjob.throughput);
    } else {
        output = rawIndex;
        uint3 job = decodeJob(((uint*)pc.work)[4u + rawIndex]);
        Probe p = ((Probe*)pc.probes)[job.x];
        uint2 grid = probeGrid(cam.screen_and_counts.xy);
        float2 phase = probePhase(cam, p, grid, pc.noise);
        dir = probeRay(job.y, job.z, phase);
        point = p.position;
        depth = p.depth;
        speed = probeSpeed(p);
        bool skipScreen = foliageProbe(p) && dot(dir, p.normal) < 0.0;
        origin = offsetSurface(point, p.normal, skipScreen ? dir : p.normal);
        area = cellArea(job.z);
    }

    RayHit hit = (RayHit)0;
    hit.t = h.t;
    hit.diameter = max(0.002, h.t * PROBE_CONE);
    hit.instance = h.instance;
    hit.cluster = h.cluster;
    hit.primitive = h.primitive;
    hit.front = (h.flags & 1u) != 0u;

    float3 pHit = origin + dir * hit.t;
    Surface target = (Surface)0;
    float3 direct = 0;
    bool screen = screenSurface(cam, pHit, dir, target, direct);
    if (screen && matchesRayMaterial(pc.bindings, hit, target.material)) {
        // Screen hit resolved with zero matrix inverse-transpose or vertex/material fetch!
    } else {
        screen = false;
        direct = 0;
        hit.weights = float3(1.0 - h.bary.x - h.bary.y, h.bary);
        hit.objectToWorld = h.objectToWorld;
        hit.normalToWorld = inverseTranspose3x3(h.objectToWorld);
        SurfaceData surface;
        target = (Surface)0;
        if (!hitSurfaceMotion(cam, pc.bindings, hit, pHit, dir, surface, target.speed, target.moving)) {
            if (!continuation) {
                ((uint2*)pc.rayLights)[output] = uint2(0u, packPair(float2(area, RC_EXTENT)));
                incrementCounter(fb, FB_GI_RAYS);
                incrementCounter(fb, FB_GI_ENVIRONMENT);
            }
            return;
        }
        target.p = pHit;
        target.n = surface.n;
        target.ng = surface.ng;
        target.diffuse = diffuseResponse(surface);
        target.emission = surface.emission;
        target.material = surface.material;
        target.revision = ((GpuMaterial*)cam.cull_materials_bda)[surface.material].revision;
    }
    if (!continuation && screen) incrementCounter(fb, FB_GI_HW_REPROJECT);

    bool moving = movingPath(speed, target.speed, depth);
    float hitDepth = length(target.p - point) * (moving ? -1.0 : 1.0);
    uint jobWord = ((uint*)pc.work)[4u + output];
    SampleSequence filter = { cam.screen_and_counts.w, mixBits(jobWord ^ 0x317b94d9u) };
    RadianceRecord l = (RadianceRecord)0;
    bool cached = pc.cache != 0 && !target.moving && any(target.diffuse > 0.0) &&
        readFilteredCache(cam, pc.cache, describe(cam, target), l, filter.sobol(0));
    uint source = screen ? FB_GI_SCREEN : (cached ? FB_GI_SURFACE : FB_GI_SHADED);

    float3 value = 0;
    if (cached) {
        value = screen ? direct + target.diffuse * unpackRadiance(l.incoming)
                       : unpackRadiance(l.outgoing);
        incrementCounter(fb, FB_GI_REUSE);
    } else {
        if (!continuation && any(target.diffuse > 0.0)) {
            uint seed = mixBits(jobWord ^ mixBits(cam.screen_and_counts.w));
            float rr = clamp(max(target.diffuse.r, max(target.diffuse.g, target.diffuse.b)), 0.0, 0.75);
            if (rr > 0.02 && unitSample(seed ^ 0x9e3779b9u) < rr) {
                float3 next = cosineDirection(target.n, seed ^ 0x5763b91du);
                enqueueBounce(offsetSurface(target.p, target.ng, next), next, target.diffuse / rr, output);
            }
        }
        if (screen) {
            value = direct;
        } else if (!any(target.diffuse > 0.0)) {
            value = target.emission;
        } else {
            uint path = jobWord ^ (continuation ? 0x5be0cd19u : 0u);
            GiShadeJob sjob;
            sjob.p = target.p;
            sjob.output = output | (continuation ? 0x80000000u : 0u);
            sjob.ng = packDirection16(target.ng);
            sjob.path = path;
            sjob.n = packDirection16(target.n);
            sjob.weight = continuation ? packRadiance(weight) : 0u;
            sjob.diffuse = packRadiance(target.diffuse);
            sjob.emission = packRadiance(target.emission);
            giShadeJobs(pc.historyDst)[appendJob64((uint*)pc.historyDst)] = sjob;
            value = 0;
        }
    }

    uint2* samples = (uint2*)pc.rayLights;
    if (continuation) {
        if (any(value > 0.0)) {
            float3 first = unpackRadiance(samples[output].x);
            samples[output].x = packRadiance(first + weight * value);
        }
        return;
    }
    samples[output] = uint2(packRadiance(value), packPair(float2(area, hitDepth)));
    incrementCounter(fb, FB_GI_RAYS);
    accumulateCounter(fb, FB_GI_SCREEN, uint(source == FB_GI_SCREEN));
    accumulateCounter(fb, FB_GI_SURFACE, uint(source == FB_GI_SURFACE));
    accumulateCounter(fb, FB_GI_SHADED, uint(source == FB_GI_SHADED));
}
