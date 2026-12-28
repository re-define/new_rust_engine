// Wavefront GI Stage B (Shade Compacted Uncached Diffuse Hits):
// 100% active warp occupancy for WorldLightGrid + nested shadowRay,
// completely decoupled from primary/fallback traversal, Material VM, and WorldCache.
import core.common;
#include "core/weather.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "lighting/world_cache/world_lights.slang"
#include "sampling/dispatch_queue.slang"
#define USE_RAY_QUERY 1
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "raytracing/hit_lighting.slang"

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, _pad, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

struct GiShadeJob {
    float3 p;
    uint output; // bit 31 = continuation flag, bits 0..30 = ray.output
    uint ng;
    uint path;
    uint n;
    uint weight; // packed bounce throughput when continuation
    uint diffuse;
    uint emission;
};

GiShadeJob* giShadeJobs(uint64_t queue) {
    static_assert(sizeof(GiShadeJob) == STRIDE_GI_SHADE_JOB,
        "GiShadeJob stride differs from host allocation");
    return (GiShadeJob*)(queue + 16);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_shade(uint3 id : SV_DispatchThreadID) {
    uint idx = linearThread64(id);
    if (idx >= ((uint*)pc.historyDst)[3]) return;
    GiShadeJob j = giShadeJobs(pc.historyDst)[idx];
    GpuCamera cam = *(GpuCamera*)pc.camera;
    float3 value = diffuseHitLighting<true, true>(cam, pc.tlas, pc.bindings,
        j.p, unpackDirection16(j.ng), unpackDirection16(j.n),
        unpackRadiance(j.diffuse), unpackRadiance(j.emission), j.path);
    uint2* samples = (uint2*)pc.rayLights;
    bool continuation = (j.output & 0x80000000u) != 0u;
    uint slot = j.output & 0x7fffffffu;
    if (continuation) {
        float3 first = unpackRadiance(samples[slot].x);
        samples[slot].x = packRadiance(first + unpackRadiance(j.weight) * value);
    } else {
        samples[slot].x = packRadiance(value);
    }
}
