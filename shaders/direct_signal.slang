#ifndef STOCHASTIC_DIRECT_INCLUDED
#define STOCHASTIC_DIRECT_INCLUDED
#include "sampling/storage.slang"
// The two nonnegative half floats below leave the top bit for the mode.
static const uint VISIBILITY_SIGNAL=0x80000000u;
// Independent RGB9E5 values retain small colored highlights. Zero radiance
// with a nonzero validity tag is a real sample of a blocked emitter.
struct DirectSignal {
    uint diffuse, specular, quality;
};
DirectSignal encodeDirect(float3 diffuse,float3 specular,float confidence) {
    static_assert(sizeof(DirectSignal)==STRIDE_DIRECT_SIGNAL, "DirectSignal stride differs from host allocation");
    DirectSignal result;
    result.diffuse=packRadiance(diffuse);
    result.specular=packRadiance(specular);
    result.quality=1u+uint(round(saturate(confidence)*65535));
    return result;
}
bool visibilityOnly(DirectSignal signal) {
    return (signal.quality&VISIBILITY_SIGNAL)!=0;
}
DirectSignal encodeVisibility(float3 diffuse,float3 specular,float2 possible) {
    DirectSignal result;
    result.diffuse=packRadiance(diffuse);
    result.specular=packRadiance(specular);
    result.quality=VISIBILITY_SIGNAL|packPair(clamp(possible,0,65504));
    return result;
}
float2 visibilityBounds(DirectSignal signal) {
    return unpackPair(signal.quality&~VISIBILITY_SIGNAL);
}
float maxDirectFrames(DirectSignal signal) {
    float confidence=float(signal.quality-1u)/65535;
    return min(12.0,2.0/max(confidence,1e-4));
}
float3 directChroma(float3 c) {
    return float3(dot(c,float3(.25,.5,.25)),.5*(c.r-c.b),.5*c.g-.25*(c.r+c.b));
}
float3 directColor(float3 v) {
    return float3(v.x+v.y-v.z,v.x+v.z,v.x-v.y-v.z);
}
#endif
