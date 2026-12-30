#ifndef WORLD_CACHE_INCLUDED
#define WORLD_CACHE_INCLUDED
#include "lighting/world_cache/world_lights.slang"
#include "sampling/hash.slang"

// Four consecutive probes in a power-of-two directory. Zero is empty.
// Keep the full spatial identity behind a compact surface discriminator.
static const uint WC_SLOTS = 1u << WC_SLOT_BITS;
static const uint WC_UNUSED = ~0u;
static const uint WC_LEVELS = 24u;
static const float WC_FINE = 0.128;
static const float WC_BIAS = 0.0001;
struct SurfaceRecord {
    int3 cell;
    uint revision;
    uint normal, position, albedo, emission;
};
struct RadianceRecord {
    uint incoming, outgoing, moment, lights;
    uint frame, samples, slot, key;
};
uint* worldKeys(uint64_t cache) { return (uint*)(cache+WC_HEADER_BYTES); }
uint* worldRows(uint64_t cache) { return worldKeys(cache)+WC_SLOTS; }
SurfaceRecord* surfaceRecords(uint64_t cache) {
    static_assert(sizeof(SurfaceRecord)==STRIDE_WC_SURFACE, "SurfaceRecord stride differs from host allocation");
    return (SurfaceRecord*)(worldRows(cache)+WC_SLOTS);
}
RadianceRecord* lightRecords(uint64_t cache) {
    static_assert(sizeof(RadianceRecord)==STRIDE_WC_LIGHT, "RadianceRecord stride differs from host allocation");
    return (RadianceRecord*)(surfaceRecords(cache)+WC_CAPACITY);
}
uint* worldFreeList(uint64_t cache) { return (uint*)(lightRecords(cache)+WC_CAPACITY); }

#include "lighting/world_cache/cache_common.slang"
uint surfaceLevel(SurfaceRecord s) { return s.position>>27; }
float cellWidth(uint level) { return WC_FINE*float(1u<<level); }
uint cacheLevel(float3 p) {
    float3 q=p+WC_BIAS;
    return uint(clamp(0.5*log2(max(dot(q,q),1e-8)/(2.56*2.56)),0.0,float(WC_LEVELS-1u)));
}
// The CPU anchor is on a 4 m grid. Each group of four anchors spans
// exactly 125 fine cells. Split the remainder before converting to float,
// including for negative anchors, to preserve mm precision in large worlds.
int3 worldBase(GpuCamera cam) {
    return (cam.cacheAnchor>>2)*125 + (cam.cacheAnchor&3)*31;
}
float3 fineOffset(GpuCamera cam) {
    return float3(cam.cacheAnchor&3)*0.25 + cam.cacheFraction/WC_FINE;
}
int3 snappedCell(GpuCamera cam) {
    return worldBase(cam)+int3(floor(fineOffset(cam)));
}
SurfaceRecord moveToLevel(GpuCamera cam,SurfaceRecord s,float3 p,uint level) {
    int3 base=worldBase(cam);
    float3 fine=(p+WC_BIAS)/WC_FINE+fineOffset(cam);
    s.cell=(base+int3(floor(fine))) >> level;
    float3 within=(fine-float3((s.cell<<level)-base))/float(1u<<level);
    uint3 offset=uint3(round(saturate(within)*255.0));
    s.position=offset.x|(offset.y<<8)|(offset.z<<16)|(s.position&0x07000000u)|(level<<27);
    return s;
}
int3 surfaceOffset(SurfaceRecord s) {
    return int3(uint3(s.position,s.position>>8,s.position>>16)&255u);
}
float3 recordPosition(GpuCamera cam,SurfaceRecord s) {
    uint level=surfaceLevel(s);
    int3 local=(s.cell<<level)-worldBase(cam);
    float3 fraction=float3(surfaceOffset(s))/255.0;
    return (float3(local)-fineOffset(cam))*WC_FINE+fraction*cellWidth(level)-WC_BIAS;
}
SurfaceRecord makeSurface(GpuCamera cam,float3 p,float3 n,uint revision,float3 diffuse,float3 emission) {
    SurfaceRecord s=moveToLevel(cam,(SurfaceRecord)0,p,cacheLevel(p));
    s.normal=packDirection16(n);
    s.position|=cacheFace(n)<<24;
    s.revision=revision;
    s.albedo=packRadiance(diffuse);
    s.emission=packRadiance(emission);
    return s;
}
SurfaceRecord worldParent(SurfaceRecord s) {
    uint level=surfaceLevel(s);
    // Preserve the parity bit that is lost when the 8-bit address wraps.
    uint3 o=uint3(((s.cell&1)*255+surfaceOffset(s)+1)>>1);
    s.cell>>=1;
    s.position=(o.x|(o.y<<8)|(o.z<<16))|(s.position&0x07000000u)|((level+1u)<<27);
    return s;
}
uint worldKey(SurfaceRecord s) {
    uint3 c=uint3(s.cell)&255u;
    uint face=1u+((s.position>>24)&7u);
    return c.x|(c.y<<8)|(c.z<<16)|(surfaceLevel(s)<<24)|(face<<29);
}
// Single-word XXHash32 permutation. Take high bits, then walk across
// alignment boundaries. A hole after eviction never ends a search early.
uint worldStart(uint key) {
    return scalarHash32(key)>>(32u-WC_SLOT_BITS);
}
// The screen and hardware material paths can put several thin layers
// in one UE-style address. Give them distinct 32-bit CAS tags in the
// linear directory. Payload validation remains authoritative.
uint worldTag(SurfaceRecord s) {
    int3 normal=int3(round(unpackDirection16(s.normal)*2));
    int3 offset=surfaceOffset(s)*2-255;
    int plane=normal.x*offset.x+normal.y*offset.y+normal.z*offset.z;
    uint sector=asuint(normal.x+8*normal.y+64*normal.z);
    uint subkey=sector*0x93719819u^(asuint(plane)>>8u)*0xc2b2ae35u^s.revision*0x85ebca6bu;
    return max(1u,worldKey(s)^subkey);
}
uint worldSlot(uint start,uint step) { return (start+step)&(WC_SLOTS-1u); }
bool inWorldRange(GpuCamera cam,SurfaceRecord s) {
    int3 offset=s.cell-(snappedCell(cam)>>surfaceLevel(s));
    return all(abs(offset)<=49);
}
bool sameSurface(SurfaceRecord a,SurfaceRecord b) {
    uint level=surfaceLevel(a);
    if (any(a.cell!=b.cell) || level!=surfaceLevel(b) ||
        a.revision!=b.revision || a.emission!=b.emission) return false;
    float3 n=unpackDirection16(a.normal);
    if (dot(n,unpackDirection16(b.normal))<0.90 ||
        any(abs(unpackRadiance(a.albedo)-unpackRadiance(b.albedo))>0.16))return false;
    // Cell equality above lets us compare small integers before scaling.
    float w=cellWidth(level);
    float3 d=float3(surfaceOffset(a)-surfaceOffset(b))*(w/255.0);
    return abs(dot(d,n))<min(0.12,0.25*w) && dot(d,d)<w*w;
}

uint findWorldRow(uint64_t cache,SurfaceRecord s) {
    uint key=worldTag(s);
    uint start=worldStart(key);
    // Issue the independent tag loads together. No branch per miss in a
    // shader that can already diverge at every step of the ray traversal.
    uint mask=0;
    [unroll] for(uint i=0;i<WC_PROBE_STEPS;i++)
        mask|=worldKeys(cache)[worldSlot(start,i)]==key?1u<<i:0u;
    if(mask==0)return WC_UNUSED;
    return worldRows(cache)[worldSlot(start,uint(firstbitlow(mask)))]-1u;
}
// The key wraps every 256 cells. The full signed address, material,
// normal and plane test are necessary even on an exact key match.
bool lookupSurface(GpuCamera cam,uint64_t cache,SurfaceRecord s,float3 p,
                   float radius,uint incident,out RadianceRecord l) {
    l=(RadianceRecord)0;
    uint row=findWorldRow(cache,s);
    if(row>=WC_CAPACITY)return false;
    RadianceRecord candidate=lightRecords(cache)[row];
    if(candidate.samples==0 || candidate.lights!=incident){
        incrementCounter(viewFeedback(cam),FB_WC_REJECTED);
        return false;
    }
    SurfaceRecord saved=surfaceRecords(cache)[row];
    if(!sameSurface(s,saved)){
        incrementCounter(viewFeedback(cam),FB_WC_REJECTED);
        return false;
    }
    if(radius>0) {
        float3 d=p-recordPosition(cam,saved);
        if(dot(d,d)>radius*radius || abs(dot(d,unpackDirection16(s.normal)))>0.08*radius)return false;
    }
    l=candidate;
    return true;
}
float3 worldTangentOffset(float3 n,float2 random) {
    float3 tangent=normalize(cross(n,abs(n.y)<0.99?float3(0,1,0):float3(1,0,0)));
    return tangent*(random.x-0.5)+cross(n,tangent)*(random.y-0.5);
}
// Filter a measured hit in the tangent plane, then retry its actual
// position. Unfiltered lookups are used for path tails and initialization.
bool readFilteredCache(GpuCamera cam,uint64_t cache,SurfaceRecord s,out RadianceRecord l,
                       float2 random) {
    l=(RadianceRecord)0;
    if(cache==0)return false;
    uint64_t feedback=viewFeedback(cam);
    float3 p=recordPosition(cam,s);
    uint incident=structuralIncidentKey(cam,p);
    uint level=surfaceLevel(s);
    float radius=cellWidth(level);
    bool ok=false;
    uint queries=0;
    bool inBand=(level+1<WC_LEVELS && dot(p,p)>900.0*radius*radius);
    if(inBand) {
        // In a cascade transition band, query exact cell then parent consistently (2 probes)
        // instead of letting tangent jitter consume the probe budget and shimmer on 75% of pixels.
        ok=lookupSurface(cam,cache,s,p,0,incident,l);
        queries++;
        if(!ok) {
            ok=lookupSurface(cam,cache,worldParent(s),p,radius,incident,l);
            queries++;
            if(ok) {
                l.samples=min(l.samples,3u);
                incrementCounter(feedback,FB_WC_PARENT);
            }
        }
    } else {
        if(any(random!=0.5)) {
            float3 q=p+worldTangentOffset(unpackDirection16(s.normal),random)*radius;
            SurfaceRecord jitter=moveToLevel(cam,s,q,cacheLevel(q));
            if(any(jitter.cell!=s.cell) || surfaceLevel(jitter)!=level) {
                ok=lookupSurface(cam,cache,jitter,p,radius,incident,l);
                queries++;
            }
        }
        if(!ok) {
            ok=lookupSurface(cam,cache,s,p,0,incident,l);
            queries++;
        }
    }
    incrementCounter(feedback,FB_WC_QUERIES);
    accumulateCounter(feedback,FB_WC_PROBES,queries);
    accumulateCounter(feedback,FB_WC_HITS,ok?1u:0u);
    return ok;
}
// A sharp reflection requires the exact receiver. Avoid footprint jitter
// or coarser geometry on this path, even at a clipmap transition.
bool readCache(GpuCamera cam,uint64_t cache,SurfaceRecord s,out RadianceRecord l) {
    l=(RadianceRecord)0;
    if(cache==0)return false;
    float3 p=recordPosition(cam,s);
    bool ok=lookupSurface(cam,cache,s,p,0,structuralIncidentKey(cam,p),l);
    uint64_t feedback=viewFeedback(cam);
    incrementCounter(feedback,FB_WC_QUERIES);
    incrementCounter(feedback,FB_WC_PROBES);
    accumulateCounter(feedback,FB_WC_HITS,ok?1u:0u);
    return ok;
}
#endif
