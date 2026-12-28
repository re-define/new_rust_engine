// Wavefront RadianceTrace Stage 1 (Primary RayQuery Only):
// Zero material VM, WorldCache, light grid, or nested shadowRay VGPRs.
// Sky misses (~30%) and IrradianceField backfaces resolve immediately.
import core.common;
#include "sampling/metrics.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/radiance/probe_volume.slang"
#include "lighting/radiance/radiance_push.slang"
#define USE_RAY_QUERY 1
#define RAY_TRACE_ONLY 1
#define RAY_NO_SHADOW_RAY 1
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "raytracing/ray_surface.slang"
#include "lighting/radiance/radiance_wavefront.slang"

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_trace_rays(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID) {
    uint work = rcTiles()[4 + group.x];
    uint job = work >> 8;
    uint parent = (work >> 2) & 31u;
    bool fine = (work & 128u) != 0;
    uint slot = rcJobSlot(job);
    RcCell cell = rcCells(pc.data)[slot];
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint level = slot / RC_CELLS;
    float3 origin = rcLocation(cam, cell.cell, level) + rcOffset(pc.data, cell.page);
    uint2 tile = uint2(parent % RC_TILE_SIDE, parent / RC_TILE_SIDE);
    if (fine) tile = tile * 2 + (uint2(work, work >> 1) & 1u);
    uint2 pixel = tile * RC_TILE + local.xy;
    uint side = fine ? rcLayout.detailSide : rcLayout.baseSide;
    uint ray = pixel.x + pixel.y * side;
    float3 d = equalAreaCenter(ray, side);

    incrementCounter(pc.feedback, fine ? rcMetric(FB_RC_REFINED) : rcMetric(FB_RC_COARSE));

    RayHit hit;
    if (!closestSurfaceFrom(cam, pc.bindings, pc.tlas, origin, d, rcMinimum(level), RC_EXTENT, PROBE_CONE, hit)) {
        incrementCounter(pc.feedback, rcMetric(FB_RC_SKY));
        writeRcRaw(job, ray, fine, (RcRay)0);
        return;
    }

    bool fieldThin = false;
    if (pc.bindings == 0 || hit.instance >= *(uint*)pc.bindings) {
        RcRay invalid = (RcRay)0;
        invalid.depthKey = 65535u;
        writeRcRaw(job, ray, fine, invalid);
        return;
    }
    RayBinding binding = ((RayBinding*)pc.bindings)[hit.instance + 1];
    GpuMaterial material = ((GpuMaterial*)cam.cull_materials_bda)[binding.material];
    bool doubleSided = (material.extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
#ifdef IRRADIANCE_FIELD
    if (doubleSided) {
        fieldThin = true;
    } else if (!hit.front) {
        RcRay back = (RcRay)0;
        back.depthKey = rcDepthKey(cam, origin + d * hit.t, hit.t) | FIELD_BACK;
        writeRcRaw(job, ray, fine, back);
        return;
    }
#else
    if (!doubleSided && !hit.front) {
        // Reject single-sided interior backfaces in Directional RadianceCache too so probes
        // embedded inside walls never leak sky/sunlight into GI!
        RcRay invalid = (RcRay)0;
        invalid.depthKey = 65535u;
        writeRcRaw(job, ray, fine, invalid);
        return;
    }
#endif

    uint dst = appendJob64((uint*)pc.probes);
    if (dst < pc.probeCount) {
        RcPendingHit pending;
        pending.jobRay = packRcJobRay(job, ray, fine, hit.front, level, fieldThin);
        pending.t = hit.t;
        pending.instance = hit.instance;
        pending.cluster = hit.cluster;
        pending.primitive = hit.primitive;
        pending.baryPacked = packUnorm16x2(hit.weights.yz);
        pending.obj0 = packHalf2(hit.objectToWorld[0].xy);
        pending.obj1 = packHalf2(float2(hit.objectToWorld[0].z, hit.objectToWorld[1].x));
        pending.obj2 = packHalf2(hit.objectToWorld[1].yz);
        pending.obj3 = packHalf2(hit.objectToWorld[2].xy);
        pending.obj4 = packHalf2(float2(hit.objectToWorld[2].z, 0.0));
        pending._pad = 0;
        rcPendingHits()[dst] = pending;
    } else {
        RcRay invalid = (RcRay)0;
        invalid.depthKey = 65535u;
        writeRcRaw(job, ray, fine, invalid);
    }
}
