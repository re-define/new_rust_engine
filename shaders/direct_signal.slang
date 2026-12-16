#ifndef STOCHASTIC_DIRECT_INCLUDED
#define STOCHASTIC_DIRECT_INCLUDED
// Independent RGB9E5 values retain small colored highlights. Zero radiance
// with a nonzero validity tag is a real sample of a blocked emitter.
struct DirectSignal {
    uint diffuse, specular, quality;
};
DirectSignal encodeDirect(float3 diffuse,float3 specular,float confidence) {
    DirectSignal result;
    result.diffuse=packRadiance(diffuse);
    result.specular=packRadiance(specular);
    result.quality=1u+uint(round(saturate(confidence)*65535));
    return result;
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
