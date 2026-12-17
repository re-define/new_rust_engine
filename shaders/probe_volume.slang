#ifndef PROBE_VOLUME_INCLUDED
#define PROBE_VOLUME_INCLUDED
#include "sampling/probes.slang"
#include "sampling/clipmap.slang"
// Snapped clipmaps use a dense toroidal directory and a bounded sparse
// atlas. Ready entries are one-based page numbers, zero means unavailable.
#ifdef IRRADIANCE_FIELD
static const ProbeClipmap rcVolume={FIELD_SIDE,FIELD_LEVELS,16};
static const uint RC_DETAIL=FIELD_RES;
static const uint RC_KEEP=FIELD_UNUSED_FRAMES;
static const uint RC_STRIDE=STRIDE_FIELD_PAGE;
static const uint RC_SOURCES=FB_FIELD_MARKED;
static const uint RC_WORK=FB_FIELD_COARSE;
#else
static const ProbeClipmap rcVolume={RC_SIDE,RC_LEVELS,24};
static const uint RC_DETAIL=RC_RES;
static const uint RC_KEEP=RC_UNUSED_FRAMES;
static const uint RC_STRIDE=STRIDE_RC_PAGE;
static const uint RC_SOURCES=FB_RC_MARKED;
static const uint RC_WORK=FB_RC_COARSE;
#endif
uint rcMetric(uint name) {
    return name>=FB_RC_COARSE?RC_WORK+(name-FB_RC_COARSE):RC_SOURCES+(name-FB_RC_MARKED);
}
static const float RC_EXTENT=float(GI_TRACE_METRES);
static const uint RC_CELLS=rcVolume.side*rcVolume.side*rcVolume.side;
static const uint RC_COUNT=RC_CELLS*rcVolume.levels;
static const ProbeLayout rcLayout={RC_DETAIL/2,RC_DETAIL};
static const uint RC_RAYS=RC_DETAIL*RC_DETAIL;
static const uint RC_BASE=RC_RAYS/4;
struct RcCell {
    int3 cell;
    uint frame;
    uint lights,updates,page,lastUse;
};
struct RcRay { uint bounce,sky,depthKey; };
struct RcPage {
    uint refined; // one bit per 8x8 parent tile on the half-rate sphere
    RcRay rays[RC_RAYS];
#ifdef IRRADIANCE_FIELD
    float4 relocation; // xyz is the world offset, w the filtered validity
    uint moments[RC_RAYS];
    uint2 irradiance[FIELD_IRR_RES*FIELD_IRR_RES];
#endif
};
static const uint RC_TILE_SIDE=RC_DETAIL/2/RC_TILE;
static const uint RC_TILE_COUNT=RC_TILE_SIDE*RC_TILE_SIDE;

uint* rcFreeCount(uint64_t data) {return (uint*)(data+16);}
uint* rcReady(uint64_t data) {return (uint*)(data+32);}
RcCell* rcCells(uint64_t data) {
    static_assert(sizeof(RcCell)==STRIDE_RC_CELL, "RcCell stride differs from host allocation");
    return (RcCell*)(rcReady(data)+RC_COUNT);
}
uint* rcFree(uint64_t data) {return (uint*)(rcCells(data)+RC_COUNT);}
RcPage* rcPage(uint64_t data,uint page) {
    static_assert(sizeof(RcRay)==STRIDE_RC_RAY, "RcRay stride differs from host allocation");
    static_assert(sizeof(RcPage)==RC_STRIDE, "RcPage stride differs from host allocation");
    return (RcPage*)(rcFree(data)+RC_PAGES)+(page-1u);
}
float rcStep(uint level) {return rcVolume.step(level);}
float rcMinimum(uint level) {
#ifdef IRRADIANCE_FIELD
    return 0.0;
#else
    return 1.732050808*rcStep(level);
#endif
}
float3 rcOffset(uint64_t data,uint page) {
#ifdef IRRADIANCE_FIELD
    return rcPage(data,page)->relocation.xyz;
#else
    return 0;
#endif
}
float rcNearEnd(uint level) {return rcMinimum(level)+1.732050808*rcStep(level);}
uint3 rcWrap(int3 cell) {return rcVolume.wrap(cell);}
uint rcIndex(int3 cell,uint level) {return rcVolume.index(cell,level);}
int3 rcOrigin(GpuCamera cam,uint level) {return rcVolume.origin(cam,level);}
int3 rcCoord(GpuCamera cam,uint slot) {return rcVolume.coord(cam,slot);}
float3 rcLocation(GpuCamera cam,int3 cell,uint level) {return rcVolume.location(cam,cell,level);}
bool rcRegion(GpuCamera cam,float3 p,out RcRegion region) {
    return probeRegion(rcVolume,cam,p,0,region);
}
uint rcParentTile(uint ray) {
    uint2 p=uint2(ray%rcLayout.detailSide,ray/rcLayout.detailSide)/(2u*RC_TILE);
    return p.x+RC_TILE_SIDE*p.y;
}
float3 rcDirection(uint mask,uint ray) {
    if((mask&(1u<<rcParentTile(ray)))!=0)return rcLayout.direction(ray);
    return rcLayout.baseDirection(rcLayout.parent(ray));
}
RcRay rcSample(RcPage* page,uint ray,out float3 direction) {
    direction=rcDirection(page->refined,ray);
    return page->rays[ray];
}
uint rcLightTag(GpuCamera cam,float3 p) {
    return mixBits(incidentKey(cam,p))>>16;
}
// Reserve the upper two depth bits in the field for surface properties.
// Use fine units through the near zone, then 3.125 cm units. Neither
// mode can collide with the sky (0) or transient geometry (65535).
uint fieldDistanceCode(float d) {
    return uint(clamp(round(d<=32.0?d*256.0:8192.0+(d-32.0)*32.0),1.0,16383.0));
}
float fieldDistance(uint code) {
    uint q=code&16383u;
    return q<=8192u?float(q)/256.0:32.0+float(q-8192u)/32.0;
}
#ifdef IRRADIANCE_FIELD
static const uint FIELD_BACK=0x4000u;
static const uint FIELD_THIN=0x8000u;
uint rcDepthKey(GpuCamera cam,float3 p,float distance) {
    return (rcLightTag(cam,p)<<16)|fieldDistanceCode(distance);
}
float rcDepth(RcRay ray) {return fieldDistance(ray.depthKey);}
bool rcBack(RcRay ray) {return (ray.depthKey&FIELD_BACK)!=0;}
#else
bool rcBack(RcRay ray) {return false;}
uint rcDepthKey(GpuCamera cam,float3 p,float distance) {
    static_assert(GI_TRACE_METRES<256,"GI trace distance exceeds the depth representation");
    return (rcLightTag(cam,p)<<16)|uint(clamp(round(distance*256.0),1.0,65534.0));
}
float rcDepth(RcRay ray) {return float(ray.depthKey&65535u)/256.0;}
#endif
// First trace has strict priority. Thereafter use elapsed demand divided
// by clipmap scale in the logarithmic 16-bin priority histogram.
uint rcRank(bool valid,uint level,uint age) {
    if(!valid)return 0;
    float importance=float(max(age,1u))/float(level+1u);
    return uint(15.0-clamp(log2(importance),0.0,14.0));
}
uint rcTraceCost(float3 p) { return dot(p,p)>=40.0*40.0?1u:4u; }
bool rcKeepUnused(uint now,uint stamp,bool pressure) {
    uint life=pressure?1u:RC_KEEP;
    return now-stamp<life;
}
// Only needed when the cold set cannot fit. Favor the largest projected
// footprints, irrespective of toroidal address or the GPU's execution order.
uint rcColdBucket(uint demand) {return 15u-min(15u,uint(firstbithigh(max(1u,demand))));}
// First coverage can exceed the nominal cost, never temporary capacity.
// Above the cost target all cold probes stay at half linear resolution.
bool rcCanUpgrade(uint cold,uint extras) {
    return cold+extras+3u<=RC_COST_BUDGET;
}
#endif
