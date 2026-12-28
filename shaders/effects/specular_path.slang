#ifndef SPECULAR_PATH_INCLUDED
#define SPECULAR_PATH_INCLUDED
#include "sampling/storage.slang"

// A measured ray may be different from both the mirror direction and
// the temporal proposal. The denoiser only consumes the frame and ray.
struct SpecularPath {
    PhaseHistory temporal;
    uint2 guide;
    uint ray;
    float distance;
};
float3 measuredDirection(uint64_t paths,uint index,uint frame,float3 fallback) {
    static_assert(sizeof(SpecularPath)==STRIDE_SPECULAR_PATH, "SpecularPath stride differs from host allocation");
    if(paths==0)return fallback;
    SpecularPath path=((SpecularPath*)paths)[index];
    if(path.temporal.frame!=frame || path.distance<=0)return fallback;
    return unpackDirection16(path.ray);
}
#endif
