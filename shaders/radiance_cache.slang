#ifndef DIRECTIONAL_CACHE_INCLUDED
#define DIRECTIONAL_CACHE_INCLUDED
// A dense toroidal directory per level. The table is keyed by *cells of
// space*, independent of the sparse hash table keyed by opaque surfaces.
static const uint RC_CELLS=RC_SIDE*RC_SIDE*RC_SIDE;
static const uint RC_COUNT=RC_CELLS*RC_LEVELS;
static const uint RC_RAYS=RC_RES*RC_RES;
static const float RC_EXTENT=60.0;
struct RcCell {
    int3 cell;
    uint frame;
    uint lights,updates;
};
struct RcRay {
    uint bounce, sky, depthKey;
};
uint* rcReady(uint64_t data) {return (uint*)(data+16);}
RcCell* rcCells(uint64_t data) {return (RcCell*)(rcReady(data)+RC_COUNT);}
RcRay* rcTile(uint64_t data,uint slot) {
    return (RcRay*)(rcCells(data)+RC_COUNT)+slot*RC_RAYS;
}
float rcStep(uint level) {return float(1u<<level);}
float rcMinimum(uint level) {return 1.732051*rcStep(level);}
uint rcIndex(int3 coord,uint level) {
    uint3 v=asuint(coord)&(RC_SIDE-1u);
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
    uint3 ring=uint3(slot,slot/RC_SIDE,slot/(RC_SIDE*RC_SIDE));
    return origin+int3((ring-asuint(origin))&(RC_SIDE-1u));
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
        live&=rcReady(data)[rcIndex(region.cell+rcCorner(i),region.level)];
    return live!=0;
}

float3 rcDirection(uint ray) {
    float2 uv=(float2(ray%RC_RES,ray/RC_RES)+0.5)/float(RC_RES);
    return octDecode(2*uv-1);
}
uint rcDirectionIndex(float3 dir) {
    uint2 xy=min(uint2(saturate(0.5*octEncode(dir)+0.5)*float(RC_RES)),RC_RES-1u);
    return xy.x+RC_RES*xy.y;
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
        RcRay* tile=rcTile(data,rcIndex(coord,region.level));
        // One sphere-parallax correction. The initial depth provides the
        // radius. The corrected direction is relative to the probe center.
        float3 bias=p-origin;
        float d=rcDepth(tile[face]);
        float radius=d>0?d:extent;
        float b=dot(dir,bias);
        float t=sqrt(max(radius*radius-dot(bias,bias)+b*b,0.0))-b;
        uint ray=rcDirectionIndex(dir*max(t,step)+bias);
        RcRay sample=tile[ray];
        if(sample.depthKey==65535u)continue;
        d=rcDepth(sample);
        if(d<=0 || d>extent) {total+=w;continue;}
        float3 hit=origin+d*rcDirection(ray);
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
