#ifndef WORLD_GUIDE_INCLUDED
#define WORLD_GUIDE_INCLUDED
#include "cache_common.slang"
#include "visibility_mask.slang"

// Cache probabilities only. The full hit and the shadow ray are evaluated
// on the current frame, including for a lamp marked visible in every cell.
uint receiverKey(GpuCamera cam,float3 p,float3 n,uint localStamp) {
    float d2=dot(p,p);
    uint level=uint(d2>24*24)+uint(d2>48*48)+uint(d2>96*96);
    int3 cell=(cam.cacheAnchor*8+int3(floor((p+cam.cacheFraction)*2)))>>level;
    uint face=cacheFace(n);
    uint value=asuint(cell.x)*0x8da6b343u ^ asuint(cell.y)*0xd8163841u ^ asuint(cell.z)*0xcb1ab31fu;
    value^=(face+level*6u)*0xc2b2ae35u ^ cam.surfaceEpoch*0x9e3779b9u;
    return max(1u,mixBits(value^localStamp));
}
uint guideAddress(uint key) {return key&(GUIDE_CELLS-1u);}
bool recentGuide(uint2 stamp,uint key,uint frame) {
    uint age=frame-stamp.y;
    return stamp.x==key && age>0 && age<=GUIDE_TTL;
}

// Prefer the newest copy when a colliding receiver migrated to its
// neighbor and an earlier record has not yet expired. Handle u32 wrap.
uint selectGuideSlot(uint key,uint frame,uint4 pair) {
    uint slot=guideAddress(key);
    uint2 main=(slot&1u)!=0?pair.zw:pair.xy;
    uint2 other=(slot&1u)!=0?pair.xy:pair.zw;
    bool newer=other.x==key && (main.x!=key || frame-other.y<frame-main.y);
    return newer?slot^1u:slot;
}

// Structure of arrays. Both keys and dates fit in one 16-byte load.
// Producers and readers never access the same column concurrently.
uint* pendingKeys(uint64_t table){return (uint*)(table+8*GUIDE_CELLS);}
VisibilityGuide* knownVotes(uint64_t table){return (VisibilityGuide*)(table+12*GUIDE_CELLS);}
VisibilityGuide* pendingVotes(uint64_t table){return knownVotes(table)+GUIDE_CELLS;}

VisibilityGuide lookupWorldGuide(GpuCamera cam,uint64_t table,uint key,VisibilityGuide screen) {
    uint64_t fb=viewFeedback(cam);
    incrementCounter(fb,FB_GUIDE_QUERIES);
    uint slot=guideAddress(key);
    uint4 pair=((uint4*)table)[slot>>1];
    slot=selectGuideSlot(key,cam.screen_and_counts.w,pair);
    uint2 stamp=(slot&1u)!=0?pair.zw:pair.xy;
    // A disocclusion can invalidate both the world proposal and the
    // reprojected screen tile even though the receiver itself stayed put.
    // Relearn with a neutral prior until there is matching local evidence.
    if(!recentGuide(stamp,key,cam.screen_and_counts.w))return (VisibilityGuide)0;
    incrementCounter(fb,FB_GUIDE_HITS);
    VisibilityGuide extra=knownVotes(table)[slot];
    accumulateCounter(fb,FB_GUIDE_EXTRA,any((extra.tested&~screen.tested)!=0)?1u:0u);
    return supplementGuide(screen,extra);
}

// At most one owner for each staging bin. Never spin on a hash conflict.
void stageWorldGuide(GpuCamera cam,uint64_t table,uint key,VisibilityGuide votes) {
    if(!any(votes.tested!=0))return;
    uint slot=guideAddress(key);
    uint existing;
    InterlockedCompareExchange(pendingKeys(table)[slot],0u,key,existing);
    if(existing!=0u && existing!=key){
        slot^=1u;
        InterlockedCompareExchange(pendingKeys(table)[slot],0u,key,existing);
        if(existing!=0u && existing!=key) {
            incrementCounter(viewFeedback(cam),FB_GUIDE_CONFLICTS);
            return;
        }
    }
    mergeVotes((uint*)(pendingVotes(table)+slot),votes);
}
#endif
