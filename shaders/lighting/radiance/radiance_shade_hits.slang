// Wavefront RadianceTrace Stage 3 (Shade Compacted Uncached Diffuse Hits):
// 100% active warp utilization for WorldLightGrid + nested shadowRay with
// zero material VM, vertex fetch, or WorldCache register overhead.
import core.common;
#include "core/weather.slang"
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/radiance/probe_volume.slang"
#include "lighting/radiance/radiance_push.slang"
#define USE_RAY_QUERY 1
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "raytracing/hit_lighting.slang"
#include "lighting/radiance/radiance_wavefront.slang"

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_shade_hits(uint3 id : SV_DispatchThreadID) {
    uint idx = linearThread64(id);
    if (idx >= ((uint*)pc.brdf)[3]) return;
    RcShadeJob j = rcShadeJobs()[idx];

    uint job = j.jobRay & 4095u;
    uint ray = (j.jobRay >> 12) & 1023u;
    bool fine = (j.jobRay & (1u << 22)) != 0u;
    GpuCamera cam = *(GpuCamera*)pc.camera;

    float3 ng = unpackDirection16(j.ng);
    float3 n = unpackDirection16(j.n);
    float3 diffuse = unpackRadiance(j.diffuse);
    float3 emission = unpackRadiance(j.emission);
    float3 value = diffuseHitLighting<true, true>(cam, pc.tlas, pc.bindings,
        j.p, ng, n, diffuse, emission, j.path);
    RcRay result;
    result.bounce = packRadiance(limitRadiance(value));
    result.sky = packRadiance(diffuse * evalSkyLightSH(pc.skySh, n));
    result.depthKey = j.depthKey;
    writeRcRaw(job, ray, fine, result);
}
