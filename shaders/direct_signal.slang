#ifndef STOCHASTIC_DIRECT_INCLUDED
#define STOCHASTIC_DIRECT_INCLUDED
#include "sampling/storage.slang"

// Distinguish an unsupported sample from observed black (e.g. umbra).
static const uint DIRECT_HOLE=0x80000000u;
struct DirectSignal {
    uint diffuse, specular, quality;
};
DirectSignal encodeDirect(float3 diffuse,float3 specular,float confidence) {
    static_assert(sizeof(DirectSignal)==STRIDE_DIRECT_SIGNAL, "Direct signal layout");
    DirectSignal result;
    result.diffuse=packRadiance(diffuse);
    result.specular=packRadiance(specular);
    result.quality=1u+uint(round(saturate(confidence)*65535));
    return result;
}
bool supportedDirect(DirectSignal signal) {
    return signal.quality!=0 && signal.quality!=DIRECT_HOLE;
}
float directConfidence(DirectSignal signal) {
    return supportedDirect(signal)?float(signal.quality-1u)/65535:0;
}
float maxDirectFrames(float confidence) {
    return min(12.0,2.0/max(confidence,1e-4));
}
float3 directChroma(float3 c) {
    return float3(dot(c,float3(.25,.5,.25)),.5*(c.r-c.b),.5*c.g-.25*(c.r+c.b));
}
float3 directColor(float3 v) {
    return float3(v.x+v.y-v.z,v.x+v.z,v.x-v.y-v.z);
}
#endif
