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
#endif
