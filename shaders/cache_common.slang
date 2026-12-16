#ifndef LIGHTING_CACHE_COMMON
#define LIGHTING_CACHE_COMMON
#include "sampling/metrics.slang"
uint cacheFace(float3 n) {
    float3 a=abs(n);
    uint axis=a.x>=a.y?(a.x>=a.z?0u:2u):(a.y>=a.z?1u:2u);
    return 2*axis + (n[axis]<0?1u:0u);
}
#endif
