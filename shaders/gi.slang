// Screen probe gather reads the current resolved world lighting.
import common;
#include "weather.slang"
#include "lighting_exposure.slang"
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
#ifndef GI_WAVEFRONT_TRACE
#include "hit_lighting.slang"
#endif
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, _pad, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

#include "probe_support.slang"
#include "gi_control.slang"
#include "gi_surface.slang"

#include "gi_placement.slang"

uint traceMode(GpuCamera cam) {
    // The host validates the ray backend and cache layers for the entire
    // history channel. Some layers have not been published at BRDF time.
    // Never infer the signature from this pass's resource bindings.
    return 0x53504731u^mixBits(cam.surfaceEpoch);
}
bool historyValid(GpuCamera cam) {
    return pc.historySrc!=0 && validPixels(cam,pc.historySrc,traceMode(cam));
}


#include "probe_directions.slang"
#include "sampling/storage.slang"
#include "gi_history.slang"
#include "gi_temporal.slang"
#include "gi_brdf.slang"
#include "gi_schedule.slang"
#include "gi_trace.slang"
#include "gi_filter.slang"
#include "gi_integrate.slang"
#include "gi_resolve.slang"
