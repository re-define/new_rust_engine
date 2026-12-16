#ifndef WORLD_CACHE_INCLUDED
#define WORLD_CACHE_INCLUDED
#include "world_lights.slang"

// Each bucket is one aligned 16-byte key load. Only a matching key
// dereferences the indirection and the two 32-byte payload columns.
// Zero denotes an empty key or an unassigned data index.
static const uint WC_SLOTS = WC_BUCKETS * WC_WAYS;
static const uint WC_UNUSED = ~0u;
static const uint WC_LEVELS = 8u;
struct SurfaceRecord {
    int3 cell;
    uint revision;
    uint normal, position, albedo, emission;
};
struct RadianceRecord {
    uint incoming, outgoing, moment, lights;
    uint frame, samples, slot, direct;
};
uint* worldKeys(uint64_t cache) { return (uint*)(cache+32); }
uint* worldRows(uint64_t cache) { return worldKeys(cache)+WC_SLOTS; }
SurfaceRecord* surfaceRecords(uint64_t cache) { return (SurfaceRecord*)(worldRows(cache)+WC_SLOTS); }
RadianceRecord* lightRecords(uint64_t cache) { return (RadianceRecord*)(surfaceRecords(cache)+WC_CAPACITY); }
uint* worldFreeList(uint64_t cache) { return (uint*)(lightRecords(cache)+WC_CAPACITY); }

void sumCache(uint64_t feedback,uint slot,uint value) {
    uint count=WaveActiveSum(value);
    if(WaveIsFirstLane() && count>0) InterlockedAdd(((uint*)feedback)[slot],count);
}
void countCache(uint64_t feedback,uint slot) {
    sumCache(feedback,slot,1u);
}
uint64_t viewFeedback(GpuCamera cam) {
    return (*(GpuVisFrameDesc*)cam.vis_frame_bda).feedback_bda;
}
uint cacheOct(float3 n) {
    uint2 xy=uint2(round(saturate(octEncode(n)*0.5+0.5)*65535.0));
    return xy.x|(xy.y<<16);
}
float3 cacheNormal(uint value) {
    return octDecode(float2(uint2(value,value>>16)&65535u)*(2.0/65535.0)-1.0);
}
uint cacheFace(float3 n) {
    float3 a=abs(n);
    uint axis=a.x>=a.y?(a.x>=a.z?0u:2u):(a.y>=a.z?1u:2u);
    return 2*axis + (n[axis]<0?1u:0u);
}
uint surfaceLevel(SurfaceRecord s) { return s.position>>27; }
float cellWidth(uint level) { return 0.125*float(1u<<level); }
uint cacheLevel(float3 p) {
    // A level spans a radius of 40 cells. At its outer edge continue
    // with a parent twice as wide in each dimension.
    return uint(clamp(1.0+floor(0.5*log2(max(1e-5,dot(p,p))/25.0)),0.0,float(WC_LEVELS-1u)));
}
SurfaceRecord moveToLevel(GpuCamera cam,SurfaceRecord s,float3 p,uint level) {
    // The CPU split the eye at a 4 m boundary using f64. Keep absolute
    // coordinates integral and use the same floor for negative positions.
    int3 base=cam.cacheAnchor*32;
    float3 fine=(p+cam.cacheFraction)*8.0;
    s.cell=(base+int3(floor(fine))) >> level;
    float3 within=(fine-float3((s.cell<<level)-base))/float(1u<<level);
    uint3 offset=uint3(round(saturate(within)*255.0));
    s.position=offset.x|(offset.y<<8)|(offset.z<<16)|(s.position&0x07000000u)|(level<<27);
    return s;
}
float3 recordPosition(GpuCamera cam,SurfaceRecord s) {
    uint level=surfaceLevel(s);
    int3 local=(s.cell<<level)-cam.cacheAnchor*32;
    float3 fraction=float3(uint3(s.position,s.position>>8,s.position>>16)&255u)/255.0;
    return float3(local)*0.125+fraction*cellWidth(level)-cam.cacheFraction;
}
SurfaceRecord makeSurface(GpuCamera cam,float3 p,float3 n,uint revision,float3 diffuse,float3 emission) {
    SurfaceRecord s=moveToLevel(cam,(SurfaceRecord)0,p,cacheLevel(p));
    s.normal=cacheOct(n);
    s.position|=cacheFace(n)<<24;
    s.revision=revision;
    s.albedo=packRadiance(diffuse);
    s.emission=packRadiance(emission);
    return s;
}
uint surfaceHash(SurfaceRecord s) {
    uint key=asuint(s.cell.x)*73856093u ^ asuint(s.cell.y)*19349663u ^
        asuint(s.cell.z)*83492791u ^ (s.position>>24)*0x9e3779b9u ^ s.revision*0x85ebca6bu;
    // Partition along the dominant normal to separate nearby parallel
    // surfaces without fragmenting a large flat wall along its tangent.
    uint axis=(s.position>>25)&3u;
    uint layer=((s.position>>(axis*8u))&255u)>>(surfaceLevel(s)>=2?6u:7u);
    return max(mixBits(key^(layer*0xc2b2ae35u)),1u);
}
uint bucketStart(uint hash) { return (hash & (WC_BUCKETS-1u))*WC_WAYS; }
bool sameSurface(GpuCamera cam,SurfaceRecord a,SurfaceRecord b) {
    uint level=surfaceLevel(a);
    if (any(a.cell!=b.cell) || level!=surfaceLevel(b) ||
        a.revision!=b.revision || a.emission!=b.emission) return false;
    float3 n=cacheNormal(a.normal);
    if (dot(n,cacheNormal(b.normal))<0.93 ||
        any(abs(unpackRadiance(a.albedo)-unpackRadiance(b.albedo))>0.09))return false;
    float3 d=recordPosition(cam,a)-recordPosition(cam,b);
    float w=cellWidth(level);
    return abs(dot(d,n))<min(0.08,0.10*w) && dot(d,d)<w*w;
}

// A hit has to identify a real surface. A 32-bit digest alone can never
// authorize reuse, even when two locations produce the exact same digest.
uint matchingSlot(uint4 keys,uint digest) {
    uint bits=select(keys.x==digest,1u,0u) | select(keys.y==digest,2u,0u)
             |select(keys.z==digest,4u,0u) | select(keys.w==digest,8u,0u);
    return bits==0 ? WC_UNUSED : uint(firstbitlow(bits));
}
bool lookupSurface(GpuCamera cam,uint64_t cache,SurfaceRecord s,float3 p,
                   float radius,out RadianceRecord l) {
    l=(RadianceRecord)0;
    uint hash=surfaceHash(s);
    uint start=bucketStart(hash);
    uint way=matchingSlot(((uint4*)worldKeys(cache))[start/WC_WAYS],hash);
    if(way==WC_UNUSED)return false;
    uint row=worldRows(cache)[start+way]-1u;
    if(row>=WC_CAPACITY)return false;
    SurfaceRecord saved=surfaceRecords(cache)[row];
    RadianceRecord candidate=lightRecords(cache)[row];
    if(candidate.samples==0 || candidate.lights!=incidentKey(cam,p) || !sameSurface(cam,s,saved)){
        countCache(viewFeedback(cam),FB_WC_REJECTED);
        return false;
    }
    if(radius>0) {
        float3 d=p-recordPosition(cam,saved);
        if(dot(d,d)>radius*radius || abs(dot(d,cacheNormal(s.normal)))>0.08*radius)return false;
    }
    l=candidate;
    return true;
}
bool readCache(GpuCamera cam,uint64_t cache,SurfaceRecord s,out RadianceRecord l) {
    l=(RadianceRecord)0;
    if(cache==0)return false;
    uint64_t feedback=viewFeedback(cam);
    float3 p=recordPosition(cam,s);
    bool ok=lookupSurface(cam,cache,s,p,0,l);
    uint level=surfaceLevel(s);
    float radius=cellWidth(level);
    bool parent=!ok && level+1<WC_LEVELS && dot(p,p)>900.0*radius*radius;
    if(parent) {
        ok=lookupSurface(cam,cache,moveToLevel(cam,s,p,level+1),p,radius,l);
        if(ok) {
            l.samples=min(l.samples,3u);
            countCache(feedback,FB_WC_PARENT);
        }
    }
    countCache(feedback,FB_WC_QUERIES);
    sumCache(feedback,FB_WC_PROBES,parent?2u:1u);
    sumCache(feedback,FB_WC_HITS,ok?1u:0u);
    return ok;
}
#endif
