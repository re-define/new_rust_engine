#include "sampling/probes.slang"
#include "sampling/budget.slang"

// A sample carrying an invalid slot can illuminate its predecessor, but
// cannot enter the world cache. Never wait on another lane's allocator.
static const uint WC_VERTEX_VALID=1u<<31;
static const uint WC_VERTEX_SCREEN=1u<<30;
static const uint WC_VERTEX_OWNER=1u<<29;
static const uint WC_TERMINAL=1u<<28;
static const uint WC_SLOT_MASK=(1u<<28)-1u;
struct WorldVertex {
    SurfaceRecord surface;
    uint normal, outgoingDirect, info, lights;
};
struct WorldSum {
    uint4 incoming;  // pre-exposed sum and number of observations
    uint4 outgoing;  // direct + albedo * incoming, and second moment of incoming
    uint4 history;   // a stable snapshot before any row is published
};
uint vertexSlot(WorldVertex v) {
    static_assert(sizeof(WorldVertex)==STRIDE_WC_VERTEX, "WorldVertex stride differs from host allocation");
    return v.info & WC_SLOT_MASK;
}

// Lifetime is for capacity management only. A changed lighting stamp
// or an out-of-range cell always expires in this frame. Retire one extra
// age band under pressure, two if a full frame of new rows may not fit.
// The gap between the low and high thresholds prevents oscillation.
uint worldRetention(uint previous,uint freeRows,uint paths) {
    uint ttl=clamp(previous,4u,WC_MAX_AGE);
    if(freeRows<paths*(WC_BOUNCES-1u))return max(4u,ttl-2u);
    if(freeRows<=WC_CAPACITY/4u)return max(4u,ttl-1u);
    if(freeRows>WC_CAPACITY/3u)return min(WC_MAX_AGE,ttl+1u);
    return ttl;
}
bool keepWorldRecord(GpuCamera cam,RadianceRecord light,uint ttl) {
    return light.samples!=0 && withinLifetime(cam.screen_and_counts.w,light.frame,ttl);
}
// One observation is a direct and an indirect estimate. The fixed-point
// sum stays below 2^32 even if every path lands on a single entry.
static const uint WC_MAX_SAMPLES=50000u;
float3 clampWorldRay(float3 v) {
    v=all(isfinite(v))?max(v,0.0):float3(0);
    return v*(40.0/max(40.0,max(v.x,max(v.y,v.z))));
}
uint3 quantizeWorldLight(float3 v) { return uint3(round(clamp(v,0.0,80.0)*1000.0)); }
float3 meanWorldLight(uint3 value,uint samples) { return float3(value)/(1000.0*samples); }
float worldFrameWeight(uint history) { return rcp(float(min(WC_HISTORY,history+1u))); }
