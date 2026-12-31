// Wavefront RadianceTrace Stage 2 (Decode + Screen/WorldCache Resolve — Pure Compute):
// Zero RayQuery instructions. Evaluates hit surfaces, resolves screen hits,
// WorldCache hits, moving hits, and non-diffuse surfaces immediately, compacting
// only uncached diffuse hits into Stage 3 (radiance_shade_hits).
import core.common;
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "raytracing/surface_trace.slang"
#include "lighting/world_cache/world_cache.slang"
#include "lighting/radiance/probe_volume.slang"
#include "lighting/radiance/radiance_push.slang"
#define USE_RAY_QUERY 1
#define RAY_NO_CLOSEST_HIT 1
#define RAY_NO_SHADOW_RAY 1
#define PROBE_FAST_MATERIAL 1
#include "raytracing/ray_coverage.slang"
#include "material/material_eval.slang"
#include "raytracing/ray_surface.slang"
#define GI_DECODE_ONLY 1
#include "lighting/gi/gi_surface.slang"
#include "lighting/radiance/radiance_wavefront.slang"

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_decode_hits(uint3 id : SV_DispatchThreadID) {
    uint idx = linearThread64(id);
    if (idx >= min(((uint*)pc.probes)[3], pc.probeCount)) return;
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

    RayHit hit = (RayHit)0;
    hit.t = h.t;
    hit.diameter = max(0.002, h.t * PROBE_CONE);
    hit.instance = h.instance;
    hit.cluster = h.cluster;
    hit.primitive = h.primitive;
    hit.front = front;

    float3 p = origin + dir * hit.t;
    RcRay result = (RcRay)0;
    result.depthKey = rcDepthKey(cam, p, hit.t);
#ifdef IRRADIANCE_FIELD
    if (fieldThin) result.depthKey |= FIELD_THIN;
#endif

    // Check screen-projected surface BEFORE unpacking bary/objectToWorld or computing inverseTranspose3x3!
    Surface target = (Surface)0;
    float3 direct = 0;
    bool screen = screenSurface(cam, p, dir, target, direct);
    if (screen && matchesRayMaterial(pc.bindings, hit, target.material)) {
        // Screen hit resolved with zero matrix math or vertex/material fetch.
    } else {
        screen = false;
        direct = 0;
        // Radiance cache discards all dynamic/deformed hits (`depthKey = 65535u`). Reject them
        // BEFORE unpacking matrices or running `evaluateSurface` (skips full shading on NPCs/wind!).
        if (pc.bindings == 0 || hit.instance >= *(uint*)pc.bindings) {
            result = (RcRay)0;
            result.depthKey = 65535u;
            writeRcRaw(job, ray, fine, result);
            return;
        }
        RayBinding earlyRow = ((RayBinding*)pc.bindings)[hit.instance + 1];
        bool isDeformed = earlyRow.batch != 0ull && ((RayGeometry*)earlyRow.batch)->clusters > 0u;
        if (isDeformed || rayMotionRows(pc.bindings, hit.instance) != 0u) {
            result = (RcRay)0;
            result.depthKey = 65535u;
            writeRcRaw(job, ray, fine, result);
            return;
        }
        float2 bary = unpackUnorm16x2(h.baryPacked);
        hit.weights = float3(1.0 - bary.x - bary.y, bary);
        float2 o0 = unpackHalf2(h.obj0);
        float2 o1 = unpackHalf2(h.obj1);
        float2 o2 = unpackHalf2(h.obj2);
        float2 o3 = unpackHalf2(h.obj3);
        float2 o4 = unpackHalf2(h.obj4);
        hit.objectToWorld = float3x3(
            float3(o0.x, o0.y, o1.x),
            float3(o1.y, o2.x, o2.y),
            float3(o3.x, o3.y, o4.x)
        );
        hit.normalToWorld = inverseTranspose3x3(hit.objectToWorld);
        SurfaceData surface;
        target = (Surface)0;
        if (!hitSurfaceMotion(cam, pc.bindings, hit, p, dir, surface, target.speed, target.moving)) {
            result = (RcRay)0;
            result.depthKey = 65535u;
            writeRcRaw(job, ray, fine, result);
            return;
        }
        target.p = p;
        target.n = surface.n;
        target.ng = surface.ng;
        target.diffuse = diffuseResponse(surface);
        target.emission = surface.emission;
        target.material = surface.material;
        target.revision = ((GpuMaterial*)cam.cull_materials_bda)[surface.material].revision;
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
        if (!cached) result.sky = packRadiance(limitRadiance(target.diffuse * evalSkyLightSH(pc.skySh, target.n)));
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
        jobOut.ng = packDirection16(target.ng);
        jobOut.depthKey = result.depthKey;
        jobOut.n = packDirection16(target.n);
        jobOut.path = path;
        jobOut.diffuse = packRadiance(target.diffuse);
        jobOut.emission = packRadiance(target.emission);
        rcShadeJobs()[dst] = jobOut;
    } else {
        result = (RcRay)0;
        result.depthKey = 65535u;
        writeRcRaw(job, ray, fine, result);
    }
}
