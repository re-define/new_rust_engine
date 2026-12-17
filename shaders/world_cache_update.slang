import common;
#include "air_segment.slang"
#include "sampling/sequence.slang"
#include "sampling/dispatch_queue.slang"
#include "world_cache.slang"
#include "world_cache_write.slang"
#include "world_cache_push.slang"

// Use only a contiguous, completed exposure estimate. The cache itself
// stays in scene-linear units across changes of camera exposure.
float worldExposure(GpuCamera cam,bool reset) {
    float ev=cam.camera_response.x;
    if(!reset && pc.exposure!=0) {
        uint* exposure=(uint*)pc.exposure;
        float adapted=asfloat(exposure[64]);
        if(exposure[67]!=0 && exposure[67]==cam.screen_and_counts.w && isfinite(adapted))
            ev=adapted;
    }
    return exp2(clamp(ev,-12.0,12.0));
}
[shader("compute")]
[numthreads(1,1,1)]
void cs_begin() {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint4 stamp=worldStamp(cam,pc.tlas!=0);
    uint4 old=*(uint4*)pc.cache;
    old.x++;
    bool reset=(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0 || any(old!=stamp);
    uint last=min(allocator()[WORLD_HEAD],WC_CAPACITY);
    uint free=WC_CAPACITY-min(allocator()[WORLD_LIVE],WC_CAPACITY);
    uint ttl=reset?WC_MAX_AGE:worldRetention(allocator()[WORLD_TTL],free,pc.paths);
    *(uint4*)pc.cache=stamp;
    uint4* state=(uint4*)allocator();
    state[0]=0;
    state[1]=uint4(last,uint(reset),ttl,asuint(worldExposure(cam,reset)));
    uint groups=(max(last,vertexCount())+127u)/128u;
    *(uint4*)pc.sums=uint4(min(groups,DISPATCH_ROW_GROUPS),
        (groups+DISPATCH_ROW_GROUPS-1)/DISPATCH_ROW_GROUPS,1,0);
}

// Only scan the previous high-water range. Append holes in reverse row
// order to favor reuse of the lower end, and truncate any empty suffix.
[shader("compute")]
[numthreads(128,1,1)]
void cs_retire(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint index=linearGroup(group)*128u+lane;
    if(index<vertexCount())observations()[index]=(WorldSum)0;
    uint last=allocator()[WORLD_PREVIOUS];
    if(index>=last)return;
    uint row=last-1u-index;
    rowClaims()[row]=WC_UNUSED;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    RadianceRecord old=lightRecords(pc.cache)[row];
    bool reset=allocator()[WORLD_RESET]!=0;
    bool live=false;
    if(old.key!=0) {
        SurfaceRecord s=surfaceRecords(pc.cache)[row];
        live=!reset && keepWorldRecord(cam,old,allocator()[WORLD_TTL]) &&
             inWorldRange(cam,s) && old.lights==incidentKey(cam,recordPosition(cam,s));
        if(!live) {
            worldKeys(pc.cache)[old.slot]=0;
            worldRows(pc.cache)[old.slot]=0;
            lightRecords(pc.cache)[row]=(RadianceRecord)0;
            if(!reset)incrementCounter(pc.feedback,FB_WC_EXPIRED);
        }
    }
    if(reset)return;
    uint rank=WavePrefixSum(uint(!live));
    uint holes=WaveActiveSum(uint(!live));
    uint used=WaveActiveSum(uint(live));
    uint high=WaveActiveMax(live?row+1u:0u);
    uint base=0;
    if(WaveIsFirstLane()) {
        if(holes!=0)InterlockedAdd(allocator()[WORLD_HOLES],holes,base);
        if(used!=0) {
            InterlockedAdd(allocator()[WORLD_LIVE],used);
            InterlockedMax(allocator()[WORLD_HEAD],high);
        }
    }
    base=WaveReadLaneFirst(base);
    if(!live)worldFreeList(pc.cache)[base+rank]=row;
}

// A single bounded group owns the entire tail. Destinations are strictly
// below the source interval, so moves cannot overwrite other lanes' reads.
groupshared uint tailBegin,tailEnd,compactedEnd,available;
[shader("compute")]
[numthreads(WC_DEFRAG,1,1)]
void cs_defrag(uint lane:SV_GroupIndex) {
    if(lane==0) {
        tailEnd=allocator()[WORLD_HEAD];
        tailBegin=tailEnd-min(tailEnd,WC_DEFRAG);
        compactedEnd=tailBegin;
        available=allocator()[WORLD_HOLES];
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane<tailEnd && available>0) {
        uint src=tailEnd-1u-lane;
        RadianceRecord l=lightRecords(pc.cache)[src];
        if(l.key!=0) {
            uint ticket;
            InterlockedAdd(allocator()[WORLD_HOLES],~0u,ticket);
            uint dst=src;
            if(int(ticket)>0) {
                uint hole=worldFreeList(pc.cache)[ticket-1u];
                if(hole<tailBegin)dst=hole;
            }
            if(dst!=src) {
                worldRows(pc.cache)[l.slot]=dst+1u;
                surfaceRecords(pc.cache)[dst]=surfaceRecords(pc.cache)[src];
                lightRecords(pc.cache)[dst]=l;
                lightRecords(pc.cache)[src]=(RadianceRecord)0;
            }
            InterlockedMax(compactedEnd,dst+1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        uint high=available>0?compactedEnd:tailEnd;
        allocator()[WORLD_FREE_END]=high;
        allocator()[WORLD_HEAD]=high;
    }
}

uint resolveVertex(WorldVertex v) {
    uint slot=vertexSlot(v);
    return slot<WC_SLOTS ? worldRows(pc.cache)[slot]-1u : WC_UNUSED;
}
// Read only entries from the previous generation. A material vertex
// with no history contributes current direct. A terminal ray never
// inserts a new surface or contributes a fabricated black observation.
float3 continuationRadiance(GpuCamera cam,WorldVertex next,uint row) {
    if((next.info&WC_VERTEX_VALID)==0)return unpackRadiance(next.outgoingDirect);
    uint other=resolveVertex(next);
    if((next.info&WC_TERMINAL)!=0 && vertexSlot(next)!=WC_SLOT_MASK)
        other=findWorldRow(pc.cache,next.surface);
    if(other==row)return 0;
    float3 value=unpackRadiance(next.outgoingDirect);
    if(other<WC_CAPACITY) {
        RadianceRecord old=lightRecords(pc.cache)[other];
        if(old.samples!=0 && old.lights==next.lights && old.outgoing!=0 &&
           sameSurface(next.surface,surfaceRecords(pc.cache)[other]))
            value=unpackRadiance(old.outgoing);
    }
    float4 air=secondaryAir(cam,recordPosition(cam,surfaceRecords(pc.cache)[row]),
                                 recordPosition(cam,next.surface));
    return throughAir(air,value);
}
// Parent lookup must complete before Publish writes a new generation.
// Use full signed cells rather than right-shifting a truncated address.
uint4 historyFor(GpuCamera cam,RadianceRecord l,SurfaceRecord s) {
    if(l.samples==0 && surfaceLevel(s)+1u<WC_LEVELS) {
        float3 p=recordPosition(cam,s);
        SurfaceRecord parent=worldParent(s);
        RadianceRecord prior;
        if(lookupSurface(cam,pc.cache,parent,p,cellWidth(surfaceLevel(s)+1u),prior))l=prior;
    }
    return uint4(l.incoming,l.outgoing,l.moment,l.samples);
}
[shader("compute")]
[numthreads(64,1,1)]
void cs_propagate(uint3 id:SV_DispatchThreadID) {
    uint i=linearThread64(id);
    if(i>=vertexCount())return;
    WorldVertex* vertices=(WorldVertex*)pc.vertices;
    WorldVertex v=vertices[i];
    if((v.info&(WC_VERTEX_VALID|WC_TERMINAL))!=WC_VERTEX_VALID)return;
    uint row=resolveVertex(v);
    if(row>=WC_CAPACITY || i%WC_BOUNCES+1u>=WC_BOUNCES)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    SurfaceRecord cell=surfaceRecords(pc.cache)[row];
    RadianceRecord priorLight=lightRecords(pc.cache)[row];
    if(!sameSurface(cell,v.surface) || priorLight.lights!=v.lights)return;
    float pre=asfloat(allocator()[WORLD_EXPOSURE]);
    float3 incoming=clampWorldRay(continuationRadiance(cam,vertices[i+1],row)*pre);
    float3 direct=clampWorldRay(unpackRadiance(v.outgoingDirect)*pre);
    float3 outgoing=direct+saturate(unpackRadiance(v.surface.albedo))*incoming;
    WorldSum* sums=observations();
    uint slot;
    InterlockedCompareExchange(rowClaims()[row],WC_UNUSED,i,slot);
    if(slot==WC_UNUSED) {
        slot=i;
        claimedRows()[slot]=row;
        sums[slot].history=historyFor(cam,priorLight,cell);
    }
    uint prior;
    InterlockedAdd(sums[slot].incoming.w,1u,prior);
    if(prior>=WC_MAX_SAMPLES)return;
    uint3 a=quantizeWorldLight(incoming);
    uint3 b=quantizeWorldLight(outgoing);
    float y=lightLuma(incoming);
    [unroll] for(uint k=0;k<3;k++) {
        if(a[k]!=0)InterlockedAdd(sums[slot].incoming[k],a[k]);
        if(b[k]!=0)InterlockedAdd(sums[slot].outgoing[k],b[k]);
    }
    if(y>0) InterlockedAdd(sums[slot].outgoing.w,uint(round(y*y*32.0)));
}

[shader("compute")]
[numthreads(128,1,1)]
void cs_resolve(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint index=linearGroup(group)*128u+lane;
    if(index==0)accumulateCounter(pc.feedback,FB_WC_ACTIVE,allocator()[WORLD_LIVE]);
    if(index>=vertexCount())return;
    WorldSum sum=observations()[index];
    uint count=min(sum.incoming.w,WC_MAX_SAMPLES);
    if(count==0)return;
    uint row=claimedRows()[index];
    RadianceRecord l=lightRecords(pc.cache)[row];
    float pre=asfloat(allocator()[WORLD_EXPOSURE]);
    float3 incoming=meanWorldLight(sum.incoming.xyz,count)/pre;
    float3 outgoing=meanWorldLight(sum.outgoing.xyz,count)/pre;
    float moment=float(sum.outgoing.w)/(32.0*count*pre*pre);
    // First average all observations within the frame. Every frame then
    // contributes exactly one sample, independent of path multiplicity.
    float a=worldFrameWeight(sum.history.w);
    l.incoming=packRadiance(lerp(unpackRadiance(sum.history.x),incoming,a));
    l.outgoing=packRadiance(lerp(unpackRadiance(sum.history.y),outgoing,a));
    l.moment=asuint(lerp(asfloat(sum.history.z),moment,a));
    l.samples=min(WC_HISTORY,sum.history.w+1u);
    l.frame=(*(GpuCamera*)pc.camera).screen_and_counts.w;
    lightRecords(pc.cache)[row]=l;
    incrementCounter(pc.feedback,FB_CACHE_STORED);
    accumulateCounter(pc.feedback,FB_CACHE_MERGED,count-1u);
}
