// Screen probe gather reads the current resolved world lighting.
import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#include "radiance_cache.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "hit_lighting.slang"
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, history, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

#include "probe_support.slang"
#include "gi_surface.slang"

#include "gi_placement.slang"

uint traceMode(GpuCamera cam) {
    return (pc.history==0?8u:0u) ^ (pc.tlas!=0?1u:0u) ^ (pc.cache!=0?2u:0u) ^ (pc.directional!=0?4u:0u) ^ mixBits(cam.surfaceEpoch);
}
#include "sampling/validation.slang"
bool historyValid(GpuCamera cam) {
    return pc.history==2 && validPixels(cam,pc.historySrc,traceMode(cam));
}


#include "probe_directions.slang"
#include "sampling/storage.slang"
#include "gi_history.slang"
#include "gi_brdf.slang"
#include "gi_schedule.slang"
#include "gi_trace.slang"
#include "gi_filter.slang"
#include "gi_resolve.slang"
