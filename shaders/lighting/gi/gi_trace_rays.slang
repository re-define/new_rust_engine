// Wavefront GI Stage 1 (Primary, Resume & Bounce RayQuery Only):
// Zero Material VM, WorldCache, HZB screen march, or RadianceCache interpolation VGPRs.
// Emits exact FP32 `GiPendingHit` records for pure-compute Stage 2 (`gi_decode_hits.slang`)
// and compacts far-field primary misses into `GiFarMissQueue` for Stage 1b (`gi_eval_far.slang`).
import core.common;
#include "sampling/sequence.slang"
#include "sampling/storage.slang"
#include "sampling/metrics.slang"
#include "sampling/ray_origin.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/radiance/probe_volume.slang"
#include "lighting/radiance/probe_support.slang"
#include "lighting/radiance/probe_directions.slang"
#define USE_RAY_QUERY 1
#define RAY_TRACE_ONLY 1
#define RAY_NO_SHADOW_RAY 1
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "raytracing/ray_surface.slang"

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, sky, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

struct BounceJob {
    float3 origin;
    uint slot;
    uint direction;
    uint throughput;
};

struct GiPendingHit {
    uint slot;       // bit 31: continuation (index into `bounces`); low 31 bits: primary `work` slot
    float t;
    uint instance;
    uint cluster;
    uint primitive;
    uint flags;      // bit 0: front face
    float2 bary;
    float3x3 objectToWorld;
    uint _pad;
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

void writePendingHit(uint64_t queue, uint slotWord, RayHit hit) {
    GiPendingHit h;
    h.slot = slotWord;
    h.t = hit.t;
    h.instance = hit.instance;
    h.cluster = hit.cluster;
    h.primitive = hit.primitive;
    h.flags = hit.front ? 1u : 0u;
    h.bary = hit.weights.yz;
    h.objectToWorld = hit.objectToWorld;
    h._pad = 0u;
    giPendingHits(queue)[appendJob64((uint*)queue)] = h;
}

void loadPrimaryOriginDir(GpuCamera cam, uint slot, out Probe p, out float3 origin,
                          out float3 dir, out float area, out bool hasFar) {
    uint3 job = decodeJob(((uint*)pc.work)[4u + slot]);
    p = ((Probe*)pc.probes)[job.x];
    uint2 grid = probeGrid(cam.screen_and_counts.xy);
    float2 phase = probePhase(cam, p, grid, pc.noise);
    dir = probeRay(job.y, job.z, phase);
    bool skipScreen = foliageProbe(p) && dot(dir, p.normal) < 0.0;
    origin = offsetSurface(p.position, p.normal, skipScreen ? dir : p.normal);
    area = cellArea(job.z);
    hasFar = pc.directional != 0 && (p.flagsAndSpeed & PROBE_HAS_FAR) != 0u;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_trace_primary(uint3 id : SV_DispatchThreadID) {
    uint index = linearThread64(id);
    if (index >= ((uint*)pc.work)[3]) return;
    // Read spatially + directionally sorted ray slot produced by `gi_bin_rays.slang`.
    uint slot = (pc.historySrc != 0)
        ? ((uint*)(pc.historySrc + 4096ull))[index]
        : index;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    Probe p;
    float3 origin, dir;
    float area;
    bool hasFar;
    loadPrimaryOriginDir(cam, slot, p, origin, dir, area, hasFar);

    RcRegion region = (RcRegion)0;
    bool farField = hasFar && rcRegion(cam, p.position, region);
    float limit = farField ? rcNearEnd(region.level) : RC_EXTENT;

    uint64_t fb = viewFeedback(cam);
    incrementCounter(fb, FB_GI_HW_FIRST);

    RayHit hit;
    if (closestSurfaceFrom(cam, pc.bindings, pc.tlas, origin, dir, 0.008, limit, PROBE_CONE, hit)) {
        writePendingHit(pc.historyDst, slot, hit);
        return;
    }
    if (farField) {
        ((uint*)pc.scratch)[4u + appendJob64((uint*)pc.scratch)] = slot;
        return;
    }
    // Primary sky/environment miss with no directional radiance cache coverage.
    ((uint2*)pc.rayLights)[slot] = uint2(0u, packPair(float2(area, RC_EXTENT)));
    incrementCounter(fb, FB_GI_RAYS);
    incrementCounter(fb, FB_GI_ENVIRONMENT);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_trace_resume(uint3 id : SV_DispatchThreadID) {
    uint index = linearThread64(id);
    if (index >= ((uint*)pc.scratch)[3]) return;
    uint slot = ((uint*)pc.scratch)[4u + index];
    GpuCamera cam = *(GpuCamera*)pc.camera;
    Probe p;
    float3 origin, dir;
    float area;
    bool hasFar;
    loadPrimaryOriginDir(cam, slot, p, origin, dir, area, hasFar);

    RcRegion region = (RcRegion)0;
    float limit = rcRegion(cam, p.position, region) ? rcNearEnd(region.level) : 0.008;

    RayHit hit;
    if (closestSurfaceFrom(cam, pc.bindings, pc.tlas, origin, dir, limit, RC_EXTENT, PROBE_CONE, hit)) {
        writePendingHit(pc.historyDst, slot, hit);
        return;
    }
    ((uint2*)pc.rayLights)[slot] = uint2(0u, packPair(float2(area, RC_EXTENT)));
    uint64_t fb = viewFeedback(cam);
    incrementCounter(fb, FB_GI_RAYS);
    incrementCounter(fb, FB_GI_ENVIRONMENT);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_trace_bounce(uint3 id : SV_DispatchThreadID) {
    uint index = linearThread64(id);
    if (index >= ((uint*)pc.scratch)[3]) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    BounceJob job = bounceJobs(pc.scratch)[index];
    float3 dir = unpackDirection16(job.direction);

    uint64_t fb = viewFeedback(cam);
    incrementCounter(fb, FB_GI_BOUNCES);
    incrementCounter(fb, FB_GI_HW_BOUNCE);

    RayHit hit;
    if (closestSurfaceFrom(cam, pc.bindings, pc.tlas, job.origin, dir, 0.008, 64.0, PROBE_CONE, hit)) {
        writePendingHit(pc.historyDst, index | 0x80000000u, hit);
        return;
    }
    if (pc.sky != 0xffffffffu) {
        float3 sky = sampleSkyPrefilter(pc.sky, dir, 0.0);
        if (any(sky > 0.0)) {
            uint2* samples = (uint2*)pc.rayLights;
            float3 first = unpackRadiance(samples[job.slot].x);
            samples[job.slot].x = packRadiance(first + unpackRadiance(job.throughput) * sky);
        }
    }
}
