#ifndef DIRECTIONAL_CACHE_INCLUDED
#define DIRECTIONAL_CACHE_INCLUDED
#include "sampling/probes.slang"
#include "sampling/clipmap.slang"
// Snapped clipmaps use a dense toroidal directory and a bounded sparse
// atlas. Ready entries are one-based page numbers, zero means unavailable.
static const uint RC_CELLS=RC_SIDE*RC_SIDE*RC_SIDE;
static const uint RC_COUNT=RC_CELLS*RC_LEVELS;
static const uint RC_RAYS=RC_RES*RC_RES;
static const uint RC_BASE=RC_BASE_RES*RC_BASE_RES;
static const float RC_EXTENT=60.0;
struct RcCell {
    int3 cell;
    uint frame;
    uint lights,updates,page,lastUse;
};
struct RcRay { uint bounce,sky,depthKey; };
struct RcPage {
    uint refined; // one bit per 8x8 parent tile on the half-rate sphere
    RcRay rays[RC_RAYS];
};
static const ProbeClipmap rcVolume={RC_SIDE,RC_LEVELS,24};
static const ProbeLayout rcLayout={RC_BASE_RES,RC_RES};
static const uint RC_TILE_SIDE=RC_BASE_RES/RC_TILE;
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
    static_assert(sizeof(RcPage)==STRIDE_RC_PAGE, "RcPage stride differs from host allocation");
    return (RcPage*)(rcFree(data)+RC_PAGES)+(page-1u);
}
float rcStep(uint level) {return rcVolume.step(level);}
float rcMinimum(uint level) {return 1.732050808*rcStep(level);}
float rcNearEnd(uint level) {return rcMinimum(level)+1.732050808*rcStep(level);}
uint3 rcWrap(int3 cell) {return rcVolume.wrap(cell);}
uint rcIndex(int3 cell,uint level) {return rcVolume.index(cell,level);}
int3 rcOrigin(GpuCamera cam,uint level) {return rcVolume.origin(cam,level);}
int3 rcCoord(GpuCamera cam,uint slot) {return rcVolume.coord(cam,slot);}
float3 rcLocation(GpuCamera cam,int3 cell,uint level) {return rcVolume.location(cam,cell,level);}
bool rcRegion(GpuCamera cam,float3 p,out RcRegion region) {
    return probeRegion(rcVolume,cam,p,0,region);
}
bool rcCovered(GpuCamera cam,uint64_t data,float3 p,out RcRegion region) {
    region=(RcRegion)0;
    if(data==0 || !rcRegion(cam,p,region))return false;
    uint live=1;
    [unroll]for(uint i=0;i<8;i++)
        live&=uint(rcReady(data)[rcIndex(region.cell+rcCorner(i),region.level)]!=0);
    return live!=0;
}

uint rcParentTile(uint ray) {
    uint2 p=uint2(ray%RC_RES,ray/RC_RES)/(2u*RC_TILE);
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
uint rcDepthKey(GpuCamera cam,float3 p,float distance) {
    return (rcLightTag(cam,p)<<16)|uint(clamp(round(distance*512.0),1.0,65535.0));
}
float rcDepth(RcRay ray) {return float(ray.depthKey&65535u)/512.0;}

struct FarLighting {
    float3 radiance;
    float distance, hitWeight;
};
// Only used for the remainder of an unobstructed ray. Reject corners that
// project into the already tested segment or still contain edited lighting.
// Sky misses have a real interpolation weight, but the ambient pass already
// accounts for their energy. Reflection callers retain their own sky term.
// Reproject onto a sphere centered at the probe. This is a change of
// solid angle; only radiance gets the Jacobian, never distance/visibility.
float3 rcParallax(float3 bias,float3 dir,float radius,out float correction) {
    float b=dot(dir,bias);
    float h=sqrt(max(0.0,radius*radius-dot(bias,bias)+b*b));
    float t=h-b;
    correction=t*t/max(1.e-6,radius*h);
    return bias+dir*t;
}
// One border texel is implicit. Wrapping each bilinear tap across the
// octahedron costs no extra page memory and preserves the south-pole seam.
bool rcInterpolate(GpuCamera cam,uint64_t data,RcRegion region,float3 p,float3 dir,
                   float nearDistance,float extent,bool reflection,out FarLighting result) {
    result=(FarLighting)0;
    float total=0;
    float step=rcStep(region.level);
    [loop]for(uint i=0;i<8;i++) {
        int3 corner=rcCorner(i);
        float w=probeTrilinear(region.fraction,corner);
        if(w<0.001)continue;
        int3 coord=region.cell+corner;
        uint page=rcReady(data)[rcIndex(coord,region.level)];
        if(page==0)continue;
        RcPage* tile=rcPage(data,page);
        float3 origin=rcLocation(cam,coord,region.level);
        float correction;
        float3 projected=rcParallax(p-origin,dir,1.5*rcMinimum(region.level),correction);
        float2 q=equalAreaUV(projected)*RC_RES-0.5;
        int2 lower=int2(floor(q));
        float2 f=frac(q);
        [loop]for(uint j=0;j<4;j++) {
            int2 delta=int2(j,j>>1u)&1;
            float2 aw=1-abs(float2(delta)-f);
            float weight=w*aw.x*aw.y;
            uint ray=equalAreaNeighbor(lower+delta,RC_RES);
            RcRay sample=tile->rays[ray];
            if(sample.depthKey==65535u)continue;
            float d=rcDepth(sample);
            if(d<=0 || d>extent) {total+=weight;continue;}
            float3 hit=origin+d*rcDirection(tile->refined,ray);
            float dist=dot(hit-p,dir);
            if(dist<nearDistance-0.45*step || dist>extent ||
               rcLightTag(cam,hit)!=(sample.depthKey>>16))continue;
            float3 value=unpackRadiance(sample.bounce);
            if(reflection)value+=unpackRadiance(sample.sky);
            result.radiance+=weight*value*correction;
            result.distance+=weight*dist;
            result.hitWeight+=weight;
            total+=weight;
        }
    }
    if(total<0.45)return false;
    result.radiance/=reflection?max(result.hitWeight,0.0001):total;
    result.distance/=max(result.hitWeight,0.0001);
    result.hitWeight/=total;
    return true;
}
// First trace has strict priority. Thereafter use elapsed demand divided
// by clipmap scale in the logarithmic 16-bin priority histogram.
uint rcRank(bool valid,uint level,uint age) {
    if(!valid)return 0;
    float importance=float(max(age,1u))/float(level+1u);
    return uint(15.0-clamp(log2(importance),0.0,14.0));
}
uint rcTraceCost(float3 p) { return dot(p,p)>=40.0*40.0?1u:4u; }
bool rcCurrent(uint now,uint stamp) {return withinLifetime(now,stamp,RC_TTL);}
#endif
