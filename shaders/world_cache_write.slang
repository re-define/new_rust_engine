#include "sampling/probes.slang"
#include "sampling/budget.slang"

// A sample carrying an invalid slot can illuminate its predecessor, but
// cannot enter the world cache. Never wait on another lane's allocator.
static const uint WC_VERTEX_VALID=1u<<31;
static const uint WC_VERTEX_SCREEN=1u<<30;
static const uint WC_VERTEX_OWNER=1u<<29;
static const uint WC_SLOT_MASK=(1u<<28)-1u;
struct WorldVertex {
    SurfaceRecord surface;
    uint normal, outgoingDirect, info, lights;
};
struct WorldSum {
    uint4 incoming; // scene-linear sum and number of observations
    uint4 direct;   // direct plus emission, and second moment of incoming
};
uint vertexSlot(WorldVertex v) { return v.info & WC_SLOT_MASK; }

bool keepWorldRecord(GpuCamera cam,RadianceRecord light,uint ttl) {
    return light.samples!=0 && withinLifetime(cam.screen_and_counts.w,light.frame,ttl);
}
uint3 quantizeWorldLight(float3 v) { return uint3(round(limitRadiance(v)*512.0)); }
float3 meanWorldLight(uint3 value,uint samples) { return float3(value)/(512.0*samples); }
