#ifndef SAMPLING_PROBES_INCLUDED
#define SAMPLING_PROBES_INCLUDED
#include "equal_area.slang"

// A coarse cell owns a square block of detail cells. The caller decides
// whether the tile is screen-indexed or accessed through a sparse page.
struct ProbeLayout {
    uint baseSide,detailSide;
    uint subdivision() {return detailSide/baseSide;}
    uint parent(uint detail) {
        uint2 p=uint2(detail%detailSide,detail/detailSide)/subdivision();
        return p.x+p.y*baseSide;
    }
    uint child(uint base,uint local) {
        uint ratio=subdivision();
        uint2 p=uint2(base%baseSide,base/baseSide)*ratio+uint2(local%ratio,local/ratio);
        return p.x+p.y*detailSide;
    }
    uint directionIndex(float3 d) {return equalAreaIndex(d,detailSide);}
    float3 direction(uint index) {return equalAreaCenter(index,detailSide);}
    float3 baseDirection(uint index) {return equalAreaCenter(index,baseSide);}
    float3 jitteredBase(uint index,float2 phase) {
        return equalAreaDirection((float2(index%baseSide,index/baseSide)+phase)/baseSide);
    }
    float3 jittered(uint index,float2 phase) {
        return equalAreaDirection((float2(index%detailSide,index/detailSide)+phase)/detailSide);
    }
};

// The published sample always includes new evidence. A short lifetime,
// low confidence or a moving hit may limit the carried history.
struct ProbeUpdate {
    float measurements,history;
    float count() {return measurements+history;}
    float fraction() {return measurements/count();}
};
ProbeUpdate probeUpdate(float incoming,float prior,float limit,float confidence) {
    ProbeUpdate step={incoming,min(prior,limit)*saturate(confidence)};
    return step;
}
bool withinLifetime(uint frame,uint measured,uint ttl) {
    return frame-measured<=ttl;
}
#endif
