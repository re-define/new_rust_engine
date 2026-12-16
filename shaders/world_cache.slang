#include "world_lights.slang"

// Surface and radiance are parallel arrays, not a single color history.
// Four metre cell + fractional offset is generated in f64 on the CPU.
struct SurfaceRecord {
    int3 cell;
    uint revision;
    uint normal, position, albedo, emission;
};
struct RadianceRecord {
    uint incoming, outgoing, direction, lights;
    uint frame, samples, lifetime, moment;
};
struct Observation {
    SurfaceRecord surface;
    RadianceRecord light;
};

uint cacheOct(float3 n) {
    uint2 xy=uint2(round(saturate(octEncode(n)*0.5+0.5)*65535.0));
    return xy.x|(xy.y<<16);
}
float3 cacheNormal(uint value) {
    return octDecode(float2(uint2(value,value>>16)&65535u)*(2.0/65535.0)-1.0);
}
uint cacheLevel(float3 p) {
    float d2=dot(p,p);
    return d2<16*16?0u:(d2<56*56?1u:2u);
}
float cellWidth(uint level) {
    return 0.25*float(1u<<(2*level));
}
int3 worldCell(GpuCamera cam,float3 p,uint level,out float3 within) {
    float3 q=(p+cam.cacheFraction)/cellWidth(level);
    within=frac(q);
    return cam.cacheAnchor*int(16u>>(level*2))+int3(floor(q));
}
float3 recordPosition(GpuCamera cam,SurfaceRecord s) {
    uint level=s.position>>30;
    int3 local=s.cell-cam.cacheAnchor*int(16u>>(level*2));
    float3 fraction=float3(uint3(s.position,s.position>>10,s.position>>20)&1023u)/1023.0;
    return (float3(local)+fraction)*cellWidth(level)-cam.cacheFraction;
}
uint cellBucket(int3 cell,uint level) {
    return mixBits(asuint(cell.x)*73856093u ^ asuint(cell.y)*19349663u ^
        asuint(cell.z)*83492791u ^ level*0x9e3779b9u) & (RADIANCE_SLOTS-2u);
}
uint cellSide(float3 n) {
    float3 a=abs(n);
    float d=a.x>a.y?(a.x>a.z?n.x:n.z):(a.y>a.z?n.y:n.z);
    return d<0?1:0;
}
uint cellSlot(SurfaceRecord s) {
    return cellBucket(s.cell,s.position>>30)+cellSide(cacheNormal(s.normal));
}
SurfaceRecord makeSurface(GpuCamera cam,float3 p,float3 n,uint revision,float3 diffuse,float3 emission) {
    SurfaceRecord s;
    uint level=cacheLevel(p);
    float3 within;
    s.cell=worldCell(cam,p,level,within);
    uint3 offset=uint3(round(within*1023.0));
    s.position=offset.x|(offset.y<<10)|(offset.z<<20)|(level<<30);
    s.normal=cacheOct(n);
    s.revision=revision;
    s.albedo=packRadiance(diffuse);
    s.emission=packRadiance(emission);
    return s;
}
bool sameSurface(GpuCamera cam,SurfaceRecord s,SurfaceRecord b) {
    uint level=s.position>>30;
    if(any(s.cell!=b.cell) || level!=(b.position>>30) ||
        s.revision!=b.revision || s.emission!=b.emission) return false;
    float3 n=cacheNormal(s.normal);
    if(dot(n,cacheNormal(b.normal))<0.96 ||
       any(abs(unpackRadiance(s.albedo)-unpackRadiance(b.albedo))>0.09)) return false;
    float3 d=recordPosition(cam,s)-recordPosition(cam,b);
    float w=cellWidth(level);
    return abs(dot(d,n))<min(0.08,0.085*w) && dot(d,d)<0.5625*w*w;
}

void countCache(uint64_t feedback,uint slot) {
    uint count=WaveActiveCountBits(true);
    if(WaveIsFirstLane())InterlockedAdd(((uint*)feedback)[slot],count);
}
uint64_t viewFeedback(GpuCamera cam) {
    return (*(GpuVisFrameDesc*)cam.vis_frame_bda).feedback_bda;
}

uint4 cacheStamp(GpuCamera cam) {
    return uint4(cam.screen_and_counts.w,cam.surfaceEpoch,cam.skyRevision,0x43524144u);
}
bool validCache(GpuCamera cam,uint64_t address) {
    if(address==0 || (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0) return false;
    uint4 previous=*((uint4*)address);
    previous.x++;
    return all(previous==cacheStamp(cam));
}
SurfaceRecord* surfaceRecords(uint64_t address) {
    return (SurfaceRecord*)(address+16);
}
RadianceRecord* lightRecords(uint64_t address) {
    return (RadianceRecord*)(address+16+32*RADIANCE_SLOTS);
}
bool alive(GpuCamera cam,RadianceRecord l) {
    return l.samples!=0 && cam.screen_and_counts.w-l.frame<=l.lifetime;
}
bool readCache(GpuCamera cam,uint64_t address,SurfaceRecord s,out RadianceRecord l) {
    l=(RadianceRecord)0;
    if(!validCache(cam,address)) return false;
    uint slot=cellSlot(s);
    l=lightRecords(address)[slot];
    if(!alive(cam,l) || !sameSurface(cam,s,surfaceRecords(address)[slot])) return false;
    return l.lights==incidentKey(cam,recordPosition(cam,s));
}

void offerCache(GpuCamera cam,uint64_t claims,uint64_t candidates,uint candidate,
                SurfaceRecord s,float3 incoming,float3 outgoing,float3 direction,
                uint samples,bool moving,uint seed) {
    if(claims==0 || any(!isfinite(incoming)) || any(!isfinite(outgoing))) return;
    RadianceRecord l;
    l.frame=cam.screen_and_counts.w;
    l.samples=samples;
    l.incoming=packRadiance(incoming);
    l.outgoing=packRadiance(outgoing);
    l.direction=cacheOct(direction);
    l.lights=incidentKey(cam,recordPosition(cam,s));
    l.lifetime=moving?1u:(6u+3u*(s.position>>30));
    float intensity=dot(incoming,float3(0.2126,0.7152,0.0722));
    l.moment=asuint(intensity*intensity);
    Observation entry={s,l};
    ((Observation*)candidates)[candidate]=entry;
    // The low bits give a total order even when the hash priority ties.
    uint priority=(mixBits(seed)&127u)+(samples>1u?64u:0u);
    uint rank=(priority<<24)|(candidate+1u);
    InterlockedMax(((uint*)claims)[cellSlot(s)],rank);
    countCache(viewFeedback(cam),FB_CACHE_OFFERS);
}
