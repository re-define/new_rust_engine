// Wavefront GI Stage 1b (Far-Field Radiance Cache Interpolation — Pure Compute):
// Zero RayQuery VGPRs. Evaluates `rcInterpolate` at 100% active occupancy on compacted
// far-field primary misses, enqueueing only the rare (~5-8%) failed lookups into `GiResumeQueue`.
import core.common;
#include "sampling/sequence.slang"
#include "sampling/storage.slang"
#include "sampling/metrics.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/radiance/radiance_cache.slang"
#include "lighting/radiance/probe_support.slang"
#include "lighting/radiance/probe_directions.slang"

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, sky, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_eval_far(uint3 id : SV_DispatchThreadID) {
    uint index = linearThread64(id);
    if (index >= ((uint*)pc.historySrc)[3]) return;
    uint slot = ((uint*)pc.historySrc)[4u + index];
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint3 job = decodeJob(((uint*)pc.work)[4u + slot]);
    Probe p = ((Probe*)pc.probes)[job.x];
    uint2 grid = probeGrid(cam.screen_and_counts.xy);
    float2 phase = probePhase(cam, p, grid, pc.noise);
    float3 dir = probeRay(job.y, job.z, phase);
    float area = cellArea(job.z);

    RcRegion region = (RcRegion)0;
    uint64_t fb = viewFeedback(cam);
    if (rcRegion(cam, p.position, region)) {
        float limit = rcNearEnd(region.level);
        FarLighting far;
        if (rcInterpolate(cam, pc.directional, region, p.position, dir, limit, RC_EXTENT, false, far)) {
            float3 value = (far.hitWeight > 0.0) ? far.radiance : float3(0.0);
            float dist = (far.hitWeight > 0.0) ? far.distance : RC_EXTENT;
            ((uint2*)pc.rayLights)[slot] = uint2(packRadiance(value), packPair(float2(area, dist)));
            incrementCounter(fb, FB_GI_RAYS);
            incrementCounter(fb, FB_GI_RADIANCE);
            return;
        }
    }
    incrementCounter(fb, FB_GI_HW_RESUME);
    ((uint*)pc.scratch)[4u + appendJob64((uint*)pc.scratch)] = slot;
}
