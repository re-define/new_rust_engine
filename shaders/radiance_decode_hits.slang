// Wavefront RadianceTrace Stage 2 (Decode + Screen/WorldCache Resolve — Pure Compute):
// Zero RayQuery instructions. Evaluates hit surfaces, resolves screen hits,
// WorldCache hits, moving hits, and non-diffuse surfaces immediately, compacting
// only uncached diffuse hits into Stage 3 (radiance_shade_hits).
import common;
#include "weather.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#include "probe_volume.slang"
#include "radiance_push.slang"
#define USE_RAY_QUERY 1
#define RAY_NO_CLOSEST_HIT 1
#define RAY_NO_SHADOW_RAY 1
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "gi_surface.slang"
#include "radiance_wavefront.slang"

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_decode_hits(uint3 id : SV_DispatchThreadID) {
    uint idx = linearThread64(id);
    if (idx >= ((uint*)pc.probes)[3]) return;
    RcPendingHit h = rcPendingHits()[idx];

    uint job = h.jobRay & 4095u;
    uint ray = (h.jobRay >> 12) & 1023u;
    bool fine = (h.jobRay & (1u << 22)) != 0u;
    bool front = (h.jobRay & (1u << 23)) != 0u;
    uint level = (h.jobRay >> 24) & 15u;
#ifdef IRRADIANCE_FIELD
    bool fieldThin = (h.jobRay & (1u << 28)) != 0u;
#endif

    uint slot = rcJobSlot(job);
    RcCell cell = rcCells(pc.data)[slot];
    GpuCamera cam = *(GpuCamera*)pc.camera;
    float3 origin = rcLocation(cam, cell.cell, level) + rcOffset(pc.data, cell.page);
    uint side = fine ? rcLayout.detailSide : rcLayout.baseSide;
    float3 dir = equalAreaCenter(ray, side);
    uint path = mixBits(slot) ^ (fine ? ray : RC_RAYS + ray);

    RayHit hit;
    hit.t = h.t;
    hit.diameter = max(0.002, h.t * PROBE_CONE);
    hit.instance = h.instance;
    hit.cluster = h.cluster;
    hit.primitive = h.primitive;
    hit.front = front;
    hit.weights = float3(1.0 - h.bary.x - h.bary.y, h.bary);
    hit.objectToWorld = float3x3(h.objRow0, h.objRow1, h.objRow2);
    hit.normalToWorld = inverseTranspose3x3(hit.objectToWorld);

    RcRay result = (RcRay)0;
    result.depthKey = rcDepthKey(cam, origin + dir * hit.t, hit.t);
#ifdef IRRADIANCE_FIELD
    if (fieldThin) result.depthKey |= FIELD_THIN;
#endif

    bool screen;
    Surface target;
    float3 direct;
    if (!decodeHit(cam, hit, origin, dir, target, screen, direct)) {
        writeRcRaw(job, ray, fine, result);
        return;
    }
    if (target.moving) {
        result.depthKey = 65535u;
        writeRcRaw(job, ray, fine, result);
        return;
    }

    SampleSequence filter = { cam.screen_and_counts.w, mixBits(path) };
    RadianceRecord l = (RadianceRecord)0;
    bool cached = pc.cache != 0 && any(target.diffuse > 0)
        && readFilteredCache(cam, pc.cache, describe(cam, target), l, filter.sobol(0));
    if (screen) {
        float3 value = direct;
        if (cached) value += target.diffuse * unpackRadiance(l.incoming);
        incrementCounter(pc.feedback, rcMetric(FB_RC_SCREEN));
        result.bounce = packRadiance(limitRadiance(value));
        if (!cached) result.sky = packRadiance(target.diffuse * evalSkyLightSH(pc.skySh, target.n));
        writeRcRaw(job, ray, fine, result);
        return;
    }
    if (cached) {
        float3 value = unpackRadiance(l.outgoing);
        incrementCounter(pc.feedback, rcMetric(FB_RC_WORLD));
        result.bounce = packRadiance(limitRadiance(value));
        writeRcRaw(job, ray, fine, result);
        return;
    }
    if (!any(target.diffuse > 0)) {
        result.bounce = packRadiance(limitRadiance(target.emission));
        writeRcRaw(job, ray, fine, result);
        return;
    }

    uint dst = appendJob64((uint*)pc.brdf);
    if (dst < pc.probeCount) {
        RcShadeJob jobOut;
        jobOut.p = target.p;
        jobOut.jobRay = h.jobRay;
        jobOut.ng = target.ng;
        jobOut.depthKey = result.depthKey;
        jobOut.n = target.n;
        jobOut.path = path;
        jobOut.diffuse = target.diffuse;
        jobOut.emission = target.emission;
        rcShadeJobs()[dst] = jobOut;
    } else {
        writeRcRaw(job, ray, fine, result);
    }
}
