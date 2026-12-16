#ifndef DIRECTIONAL_CACHE_INCLUDED
#define DIRECTIONAL_CACHE_INCLUDED
#include "equal_area.slang"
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
    RcRay coarse[RC_BASE];
    uint stamp[RC_BASE];
    RcRay fine[RC_RAYS];
};
uint* rcFreeCount(uint64_t data) {return (uint*)(data+16);}
uint* rcReady(uint64_t data) {return (uint*)(data+32);}
RcCell* rcCells(uint64_t data) {return (RcCell*)(rcReady(data)+RC_COUNT);}
uint* rcFree(uint64_t data) {return (uint*)(rcCells(data)+RC_COUNT);}
RcPage* rcPage(uint64_t data,uint page) {
    return (RcPage*)(rcFree(data)+RC_PAGES)+(page-1u);
}
float rcStep(uint level) {return float(1u<<level);}
float rcMinimum(uint level) {return 1.732051*rcStep(level);}
uint3 rcWrap(int3 v) {
    // SPIR-V signed remainder with a negative operand is not portable.
    // For v < 0, ~v == -v-1, including at INT_MIN. Reduce only unsigned
    // magnitudes, then reflect the result back into the toroidal tile.
    uint3 magnitude=asuint(v)^asuint(v>>31);
    uint3 m=magnitude%RC_SIDE;
    return select(v<0,RC_SIDE-1u-m,m);
}
uint rcIndex(int3 coord,uint level) {
    uint3 v=rcWrap(coord);
    return level*RC_CELLS+v.x+RC_SIDE*(v.y+RC_SIDE*v.z);
}
int3 rcFloor(GpuCamera cam) {
    return cam.cacheAnchor*4+int3(floor(cam.cacheFraction));
}
int3 rcOrigin(GpuCamera cam,uint level) {
    return (rcFloor(cam)>>level)-int(RC_SIDE/2);
}
int3 rcCoord(GpuCamera cam,uint slot) {
    int3 origin=rcOrigin(cam,slot/RC_CELLS);
    uint3 ring=uint3(slot,slot/RC_SIDE,slot/(RC_SIDE*RC_SIDE))%RC_SIDE;
    return origin+int3((ring+RC_SIDE-rcWrap(origin))%RC_SIDE);
}
float3 rcLocation(GpuCamera cam,int3 cell,uint level) {
    return float3((cell<<level)-cam.cacheAnchor*4)+rcStep(level)*0.5-cam.cacheFraction;
}
struct RcRegion {
    int3 cell;
    uint level;
    float3 fraction;
};
int3 rcCorner(uint i) {return int3(i,i>>1,i>>2)&1;}

// Use the same snapped origin for marking, reusing and tracing, even across
// a negative world-coordinate boundary. All float arithmetic stays local.
bool rcRegion(GpuCamera cam,float3 p,out RcRegion region) {
    float edge=max(abs(p.x),max(abs(p.y),abs(p.z)));
    uint level=uint(max(0.0,1.0+floor(log2(max(edge,0.01)/(RC_SIDE/2-2)))));
    region=(RcRegion)0;
    if(level>=RC_LEVELS)return false;
    int3 origin=rcOrigin(cam,level);
    float3 local=(p-rcLocation(cam,origin,level))/rcStep(level);
    region.cell=origin+int3(floor(local));
    region.level=level;
    region.fraction=frac(local);
    return all(local>=0) && all(local<float(RC_SIDE-1));
}

bool rcCovered(GpuCamera cam,uint64_t data,float3 p,out RcRegion region) {
    region=(RcRegion)0;
    if(data==0 || !rcRegion(cam,p,region))return false;
    uint live=1;
    [unroll]for(uint i=0;i<8;i++)
        live&=uint(rcReady(data)[rcIndex(region.cell+rcCorner(i),region.level)]!=0);
    return live!=0;
}

float3 rcDirection(uint ray) {
    return equalAreaCenter(ray,RC_RES);
}
uint rcDirectionIndex(float3 dir) {
    return equalAreaIndex(dir,RC_RES);
}
uint rcCoarseIndex(uint fine) {
    return (fine%RC_RES)/4u+RC_BASE_RES*((fine/RC_RES)/4u);
}
uint rcFineIndex(uint coarse,uint child) {
    uint x=(coarse%RC_BASE_RES)*4u+child%4u;
    uint y=(coarse/RC_BASE_RES)*4u+child/4u;
    return x+y*RC_RES;
}
bool rcCurrent(uint now,uint stamp) {
    return stamp!=0 && now+1u-stamp<=RC_TTL;
}
RcRay rcSample(RcPage* page,uint ray,uint now,out float3 direction) {
    uint parent=rcCoarseIndex(ray);
    if(rcCurrent(now,page->stamp[parent])) {
        direction=rcDirection(ray);
        return page->fine[ray];
    }
    direction=equalAreaCenter(parent,RC_BASE_RES);
    return page->coarse[parent];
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
bool rcInterpolate(GpuCamera cam,uint64_t data,RcRegion region,float3 p,float3 dir,
                   float nearDistance,float extent,bool reflection,out FarLighting result) {
    result=(FarLighting)0;
    float total=0;
    float step=rcStep(region.level);
    uint face=rcDirectionIndex(dir);
    [loop]for(uint i=0;i<8;i++) {
        int3 corner=rcCorner(i);
        int3 coord=region.cell+corner;
        float3 weight=1-abs(float3(corner)-region.fraction);
        float w=weight.x*weight.y*weight.z;
        if(w<0.001)continue;
        float3 origin=rcLocation(cam,coord,region.level);
        uint slot=rcIndex(coord,region.level);
        uint physical=rcReady(data)[slot];
        if(physical==0)continue;
        RcPage* tile=rcPage(data,physical);
        float3 rayDirection;
        // One sphere-parallax correction. The initial depth provides the
        // radius. The corrected direction is relative to the probe center.
        float3 bias=p-origin;
        float d=rcDepth(rcSample(tile,face,cam.screen_and_counts.w,rayDirection));
        float radius=d>0?d:extent;
        float b=dot(dir,bias);
        float t=sqrt(max(radius*radius-dot(bias,bias)+b*b,0.0))-b;
        uint ray=rcDirectionIndex(dir*max(t,step)+bias);
        RcRay sample=rcSample(tile,ray,cam.screen_and_counts.w,rayDirection);
        if(sample.depthKey==65535u)continue;
        d=rcDepth(sample);
        if(d<=0 || d>extent) {total+=w;continue;}
        float3 hit=origin+d*rayDirection;
        float3 v=hit-p;
        float distance=dot(dir,v);
        if(distance<nearDistance-0.45*step || distance>extent ||
           rcLightTag(cam,hit)!=(sample.depthKey>>16))continue;
        float angle=distance*rsqrt(max(dot(v,v),0.0001));
        w*=smoothstep(0.82,0.98,angle);
        float3 value=unpackRadiance(sample.bounce);
        if(reflection)value+=unpackRadiance(sample.sky);
        result.radiance+=w*value;
        result.distance+=w*distance;
        result.hitWeight+=w;
        total+=w;
    }
    if(total<0.45)return false;
    result.radiance/=reflection?max(result.hitWeight,0.0001):total;
    result.distance/=max(result.hitWeight,0.0001);
    result.hitWeight/=total;
    return true;
}
// Smaller classes run first. New probes have priority. Older samples
// gradually outrank younger probes, with slower refresh at coarse levels.
uint rcRank(bool valid,uint level,uint age) {
    if(!valid)return level;
    uint urgency=uint(firstbithigh(max(age/(level+1),1u)));
    return max(RC_LEVELS,15u-min(15u,2u*urgency));
}
#endif
