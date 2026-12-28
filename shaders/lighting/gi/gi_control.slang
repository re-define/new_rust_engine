#ifndef GATHER_CONTROL_INCLUDED
#define GATHER_CONTROL_INCLUDED

// GI stores the number of previous observations (zero on a camera cut).
// Neither this count nor the moving fraction is a direct-light confidence.
static const float GATHER_HISTORY_LIMIT=10.0;
static const float GATHER_FAST_LIMIT=0.9;

struct GatherState {
    float frames;
    float fast;
};
uint packGatherState(GatherState s) {
    uint frames=uint(round(saturate(s.frames/GATHER_HISTORY_LIMIT)*15.));
    return frames|(uint(ceil(15*saturate(s.fast)))<<4);
}
GatherState unpackGatherState(uint bits) {
    GatherState s={float(bits&15u)*(GATHER_HISTORY_LIMIT/15.),float((bits>>4)&15u)/15.};
    return s;
}
float gatherFastRate(float moving) {
    return clamp((moving/0.1-0.2)/0.8,0.0,GATHER_FAST_LIMIT);
}
GatherState advanceGather(GatherState previous,float moving) {
    GatherState s;
    s.fast=gatherFastRate(moving);
    // One frame of hysteresis. Never feed the maximum back into fast:
    // that would keep an entire receiver in fast mode after motion stops.
    float rate=max(s.fast,min(previous.fast,GATHER_FAST_LIMIT));
    s.frames=min(previous.frames+1,(1-rate)*GATHER_HISTORY_LIMIT);
    return s;
}
float gatherAlpha(float frames,bool measured) {
    return rcp(1+frames*(!measured && frames>=1?4:1));
}
float gatherDepthTolerance(float expectedZ,float noV,bool foliage,float jitter) {
    float scale=foliage?0.03:0.01;
    return expectedZ*scale*(0.5+jitter)/lerp(0.1,1.0,saturate(noV));
}
bool movingPath(float probeSpeed,float hitSpeed,float probeDepth) {
    return abs(probeSpeed-hitSpeed)>0.005*max(probeDepth,1.0);
}

// 16 bytes per pixel. RGB16F, the eight-bit gather state, linear depth,
// surface signature, backface class and structural lighting revision.
// The surface signature disambiguates overlapping geometry at similar Z.
uint4 encodeGatherPixel(float3 rgb,float depth,float tag,GatherState state,bool foliage,uint lights) {
    uint surface=packGuide(depth,tag,1);
    if(surface==0 || any(!isfinite(rgb)))return 0;
    float3 safe=clamp(rgb,0,65504);
    uint blue=packPair(float2(safe.z,0));
    return uint4(packPair(safe.xy),blue|(packGatherState(state)<<16),
                 surface|(uint(foliage)<<28),lights);
}
bool gatherSurfaceTap(uint4 tap,uint tag,bool foliage,float z,float threshold,uint lights) {
    // Irradiance history is stored pre-albedo; swaying multi-material foliage
    // leaves on the same canopy layer share incoming irradiance across sub-materials.
    return (tap.z>>27)==(1u+2u*uint(foliage)) && (foliage || (((tap.z>>16)&2047u)+1u)==tag) &&
        tap.w==lights && abs(unpackPair(tap.z).x-z)<threshold;
}
#endif
