// Screen probe gather reads the current resolved world lighting.
import core.common;
#include "core/weather.slang"
#include "core/lighting_exposure.slang"
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "raytracing/surface_trace.slang"
#include "lighting/world_cache/world_cache.slang"
#include "lighting/radiance/radiance_cache.slang"
#ifdef USE_RAY_QUERY
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "material/material_eval.slang"
#include "raytracing/ray_surface.slang"
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, _pad, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

#include "lighting/radiance/probe_support.slang"
#include "lighting/gi/gi_control.slang"
#include "lighting/gi/gi_surface.slang"

#include "lighting/gi/gi_placement.slang"

uint traceMode(GpuCamera cam) {
    // The host validates the ray backend and cache layers for the entire
    // history channel. Some layers have not been published at BRDF time.
    // Never infer the signature from this pass's resource bindings.
    return 0x53504731u^mixBits(cam.surfaceEpoch);
}
bool historyValid(GpuCamera cam) {
    return pc.historySrc!=0 && validPixels(cam,pc.historySrc,traceMode(cam));
}


#include "lighting/radiance/probe_directions.slang"
#include "sampling/storage.slang"
#include "lighting/gi/gi_history.slang"
#include "lighting/gi/gi_temporal.slang"
#include "lighting/gi/gi_brdf.slang"
#include "lighting/gi/gi_schedule.slang"
#include "lighting/gi/gi_trace.slang"
#include "lighting/gi/gi_filter.slang"
#include "lighting/gi/gi_integrate.slang"
#include "lighting/gi/gi_resolve.slang"
