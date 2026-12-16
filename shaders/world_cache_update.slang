import common;
#include "air_segment.slang"
#include "sampling/sequence.slang"
#include "world_cache.slang"
#include "world_cache_write.slang"
#include "world_cache_push.slang"

[shader("compute")]
[numthreads(1,1,1)]
void cs_begin() {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint4 stamp=worldStamp(cam,pc.tlas!=0);
    uint4 old=*(uint4*)pc.cache;
    old.x++;
    bool reset=(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0 || any(old!=stamp);
    uint free=allocator()[0]-min(allocator()[0],allocator()[1]);
    uint ttl=reset?WC_MAX_AGE:worldRetention(allocator()[3],free,pc.paths);
    *(uint4*)pc.cache=stamp;
    *(uint4*)allocator()=uint4(0,0,reset?1:0,ttl);
}

// A path vertex needs at most one accumulator. A CAS elects one vertex
// per live cache row and other observations add to its already cleared sum.
// Only the first (row -> vertex) column scales with the persistent capacity.
uint vertexCount() { return pc.paths*WC_VERTICES; }
WorldSum* observations() {
    static_assert(sizeof(WorldSum)==STRIDE_WC_SUM, "WorldSum stride differs from host allocation");
    return (WorldSum*)pc.sums;
}
uint* rowClaims() { return (uint*)(observations()+vertexCount()); }
uint* claimedRows() { return rowClaims()+WC_CAPACITY; }

// Rebuild a compact list of available data rows. Live rows retain their
// index, so maintenance copies no surface or light data. A reset touches
// the directory and validity words only, never old geometry.
[shader("compute")]
[numthreads(128,1,1)]
void cs_retire(uint3 id:SV_DispatchThreadID) {
    uint row=id.x;
    if(row<vertexCount())observations()[row]=(WorldSum)0;
    if(row>=WC_CAPACITY)return;
    rowClaims()[row]=WC_UNUSED;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    bool reset=allocator()[2]!=0;
    bool free=true;
    if(reset) {
        [unroll] for(uint slot=row;slot<WC_SLOTS;slot+=WC_CAPACITY) {
            worldKeys(pc.cache)[slot]=0;
            worldRows(pc.cache)[slot]=0;
        }
        lightRecords(pc.cache)[row]=(RadianceRecord)0;
    } else {
        RadianceRecord old=lightRecords(pc.cache)[row];
        if(old.samples!=0) {
            SurfaceRecord s=surfaceRecords(pc.cache)[row];
            float3 p=recordPosition(cam,s);
            float extent=cellWidth(surfaceLevel(s))*50.0;
            free=!keepWorldRecord(cam,old,allocator()[3]) || dot(p,p)>extent*extent
                 || old.lights!=incidentKey(cam,p);
            if(free) {
                worldKeys(pc.cache)[old.slot]=0;
                worldRows(pc.cache)[old.slot]=0;
                lightRecords(pc.cache)[row]=(RadianceRecord)0;
                incrementCounter(pc.feedback,FB_WC_EXPIRED);
            }
        }
    }
    uint rank=WavePrefixSum(free?1u:0u);
    uint count=WaveActiveSum(free?1u:0u);
    uint base=0;
    if(WaveIsFirstLane() && count!=0) InterlockedAdd(allocator()[0],count,base);
    base=WaveReadLaneFirst(base);
    if(free) worldFreeList(pc.cache)[base+rank]=row;
}

// All entry indices, material hits and direct lighting have been published
// by now. Read only the last resolved generation. An indirect observation
// never feeds back to the same surface in the same update.
uint resolveVertex(WorldVertex v) {
    uint slot=vertexSlot(v);
    return slot<WC_SLOTS ? worldRows(pc.cache)[slot]-1u : WC_UNUSED;
}
float3 incidentFromVertex(WorldVertex v) {
    float3 direct=unpackRadiance(v.outgoingDirect);
    uint row=resolveVertex(v);
    if(row>=WC_CAPACITY)return direct;
    RadianceRecord old=lightRecords(pc.cache)[row];
    if(old.samples==0 || old.lights!=v.lights ||
       !sameSurface(v.surface,surfaceRecords(pc.cache)[row]))return direct;
    // Retain the new direct measurement. Propagate only the indirect
    // term of a different hit, with bounded diffuse reflectance.
    return direct+min(unpackRadiance(v.surface.albedo),0.95)*unpackRadiance(old.incoming);
}
[shader("compute")]
[numthreads(64,1,1)]
void cs_propagate(uint3 id:SV_DispatchThreadID) {
    uint i=id.x;
    if(i>=vertexCount())return;
    WorldVertex* vertices=(WorldVertex*)pc.vertices;
    WorldVertex v=vertices[i];
    if((v.info&WC_VERTEX_VALID)==0)return;
    uint row=resolveVertex(v);
    if(row>=WC_CAPACITY)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    SurfaceRecord cell=surfaceRecords(pc.cache)[row];
    if(!sameSurface(cell,v.surface) || incidentKey(cam,recordPosition(cam,cell))!=v.lights)return;
    float3 incoming=0;
    if(i%WC_VERTICES+1<WC_VERTICES) {
        WorldVertex next=vertices[i+1];
        if((next.info&WC_VERTEX_VALID)!=0 && resolveVertex(next)!=row) {
            float3 value=incidentFromVertex(next);
            float4 air=secondaryAir(cam,recordPosition(cam,v.surface),recordPosition(cam,next.surface));
            incoming=limitRadiance(throughAir(air,value));
        }
    }
    // Publication is consumed only by the next dispatch. Contributors
    // never spin on a different lane's store.
    uint slot;
    InterlockedCompareExchange(rowClaims()[row],WC_UNUSED,i,slot);
    if(slot==WC_UNUSED) {
        slot=i;
        claimedRows()[slot]=row;
    }
    // Saturate the observation count before fixed-point sums can wrap.
    WorldSum* sums=observations();
    uint prior;
    InterlockedAdd(sums[slot].incoming.w,1u,prior);
    if(prior>=65535u)return;
    uint3 a=quantizeWorldLight(incoming);
    uint3 b=quantizeWorldLight(unpackRadiance(v.outgoingDirect));
    float y=lightLuma(incoming);
    [unroll] for(uint k=0;k<3;k++) {
        if(a[k]!=0) InterlockedAdd(sums[slot].incoming[k],a[k]);
        if(b[k]!=0) InterlockedAdd(sums[slot].direct[k],b[k]);
    }
    if(y>0) InterlockedAdd(sums[slot].direct.w,uint(round(y*y*32.0)));
}
[shader("compute")]
[numthreads(128,1,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID) {
    if(id.x==0) {
        uint available=allocator()[0];
        uint allocated=min(available,allocator()[1]);
        accumulateCounter(pc.feedback,FB_WC_ACTIVE,WC_CAPACITY-available+allocated);
    }
    if(id.x>=vertexCount())return;
    WorldSum sum=observations()[id.x];
    uint count=min(sum.incoming.w,65535u);
    if(count==0)return;
    uint row=claimedRows()[id.x];
    RadianceRecord l=lightRecords(pc.cache)[row];
    GpuCamera cam=*(GpuCamera*)pc.camera;
    SurfaceRecord s=surfaceRecords(pc.cache)[row];
    float3 incoming=meanWorldLight(sum.incoming.xyz,count);
    float3 direct=meanWorldLight(sum.direct.xyz,count);
    float moment=float(sum.direct.w)/(32.0*count);
    uint age=cam.screen_and_counts.w-l.frame;
    ProbeUpdate step=probeUpdate(count,l.samples,WC_HISTORY/max(age,1u),1);
    float a=step.fraction();
    incoming=lerp(unpackRadiance(l.incoming),incoming,a);
    moment=lerp(asfloat(l.moment),moment,a);
    // Restrict hysteresis when a moving occluder changed the local light.
    float3 old=unpackRadiance(l.direct);
    float delta=lightLuma(abs(old-direct))/(0.02+lightLuma(old+direct));
    direct=lerp(old,direct,max(a,smoothstep(0.45,0.9,delta)));
    l.direct=packRadiance(direct);
    l.incoming=packRadiance(incoming);
    l.outgoing=packRadiance(direct+min(unpackRadiance(s.albedo),0.95)*incoming);
    l.moment=asuint(moment);
    l.samples=min(WC_HISTORY,uint(step.count()));
    l.frame=cam.screen_and_counts.w;
    lightRecords(pc.cache)[row]=l;
    incrementCounter(pc.feedback,FB_CACHE_STORED);
    accumulateCounter(pc.feedback,FB_CACHE_MERGED,count-1u);
}
