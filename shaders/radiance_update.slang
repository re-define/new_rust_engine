import common;
#include "air_segment.slang"
#include "sampling/sequence.slang"
#include "world_cache.slang"
#include "sampling/budget.slang"
#include "probe_support.slang"
#include "radiance_cache.slang"
#include "radiance_push.slang"

[shader("compute")]
[numthreads(128,1,1)]
void cs_begin(uint3 id:SV_DispatchThreadID) {
    uint i=id.x;
    if(i<RC_COUNT)rcDemand()[i]=0;
    if(i<32 && i>=4)((uint*)pc.work)[i]=0;
    if(i!=0)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint4 stamp=worldStamp(cam,true);
    uint4 old=*(uint4*)pc.data;
    old.x++;
    bool reset=any(old!=stamp) || (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0;
    if(reset)*rcFreeCount(pc.data)=RC_PAGES;
    *(uint4*)pc.data=stamp;
    *(uint4*)pc.work=uint4(0,1,1,reset?1u:0u);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_mark(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint index=linearThread64(id);
    if(index>=pc.probeCount)return;
    float3 position, direction;
    if(pc.probes!=0) {
        Probe p=((Probe*)pc.probes)[index];
        if(p.normal.w<=0)return;
        position=p.position.xyz;
        direction=p.normal.xyz;
    } else {
        // An independent view consumer may not have diffuse probe seeds.
        // Mark the eight corners touched by its visible reflection lobe.
        uint2 size=cam.screen_and_counts.xy;
        uint stride=probeGrid(size).x;
        uint2 px=min(size-1,uint2(index%stride,index/stride)*PROBE_SPACING+PROBE_SPACING/2);
        float3 n;
        float rough,alpha;
        bool foliage;
        if(!reconstructWorldPosFromVis64(cam,pc.vis,px,size,position) ||
            !unpackGbufNormal(gTextures[pc.gbuf>>16].Load(int3(px,0)),n,rough,foliage,alpha))return;
        direction=reflect(normalize(position),n);
    }
    RcRegion region;
    if(!rcRegion(cam,position,region))return;
    uint normalMask=1u<<equalAreaIndex(direction,4);
    [unroll]for(uint j=0;j<8;j++){
        uint slot=rcIndex(region.cell+rcCorner(j),region.level);
        InterlockedOr(rcDemand()[slot],normalMask);
    }
}

[shader("compute")]
[numthreads(128,1,1)]
void cs_rank(uint3 id:SV_DispatchThreadID) {
    uint slot=id.x;
    if(slot>=RC_COUNT)return;
    uint* control=(uint*)pc.work;
    rcReady(pc.data)[slot]=0;
    bool reset=control[3]!=0;
    if(reset) {
        if(slot<RC_PAGES)rcFree(pc.data)[slot]=slot+1u;
        rcCells(pc.data)[slot]=(RcCell)0;
    }
    uint demand=rcDemand()[slot];
    RcCell cell=rcCells(pc.data)[slot];
    if(demand==0 && cell.page==0)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint frame=cam.screen_and_counts.w;
    uint level=slot/RC_CELLS;
    int3 coord=rcCoord(cam,slot);
    // Even continually requested cells expire if they cannot win a
    // refresh. Before this frame's grants at most RC_BUDGET*RC_TTL
    // allocations can still be live. Never evict a newer owner's page.
    bool expire=!withinLifetime(frame,cell.frame,RC_TTL);
    bool retire=demand==0 && (any(cell.cell!=coord) || frame-cell.lastUse>12u);
    if(cell.page!=0 && (expire || retire)) {
        uint free;
        InterlockedAdd(*rcFreeCount(pc.data),1u,free);
        rcFree(pc.data)[free]=cell.page;
        cell=(RcCell)0;
        rcCells(pc.data)[slot]=cell;
    }
    if(demand==0) {
        if(cell.page!=0)incrementCounter(pc.feedback,FB_RC_OCCUPIED);
        return;
    }
    cell.lastUse=frame;
    rcCells(pc.data)[slot].lastUse=frame;
    if(cell.page!=0)incrementCounter(pc.feedback,FB_RC_OCCUPIED);
    uint key=incidentKey(cam,rcLocation(cam,coord,level));
    uint age=cam.screen_and_counts.w-cell.frame;
    bool valid=cell.page!=0 && cell.updates!=0 && all(cell.cell==coord) && cell.lights==key && age<=RC_TTL;
    incrementCounter(pc.feedback,FB_RC_MARKED);
    if(valid) {
        rcReady(pc.data)[slot]=cell.page;
        incrementCounter(pc.feedback,FB_RC_READY);
        // Stagger steady-state refresh. Invalid data bypasses the cadence.
        uint period=2u+level;
        if(age<period && (cam.screen_and_counts.w+mixBits(slot))%period!=0) {
            rcDemand()[slot]=0;
            return;
        }
    } else {
        cell.updates=0u;
        cell.cell=coord;
        cell.lights=key;
        rcCells(pc.data)[slot]=cell;
    }
    uint rank=rcRank(valid,level,age);
    rcDemand()[slot]=((rank+1u)<<16)|demand;
    InterlockedAdd(control[8+rank],1u);
}

// Resolve the budget on device. Selection inside the cutoff class does
// not require sorting the whole volume or copying a count to the CPU.
[shader("compute")]
[numthreads(1,1,1)]
void cs_budget() {
    uint* control=(uint*)pc.work;
    SampleBudget budget=allocateBudget(control+8,16,RC_BUDGET);
    control[24]=*rcFreeCount(pc.data);
    control[4]=budget.cutoff;
    control[5]=budget.remaining;
}
[shader("compute")]
[numthreads(128,1,1)]
void cs_compact(uint3 id:SV_DispatchThreadID) {
    uint slot=id.x;
    if(slot>=RC_COUNT)return;
    uint* control=(uint*)pc.work;
    uint rank=(rcDemand()[slot]>>16)-1u;
    SampleBudget budget={control[4],control[5]};
    uint order=0;
    if(rank==budget.cutoff)InterlockedAdd(control[6],1u,order);
    if(!budget.admits(rank,order))return;
    if(rcCells(pc.data)[slot].page==0) {
        uint ticket;
        InterlockedAdd(control[7],1u,ticket);
        if(ticket>=control[24]) {
            incrementCounter(pc.feedback,FB_RC_PAGE_STALL);
            return;
        }
        uint page=rcFree(pc.data)[control[24]-1u-ticket];
        InterlockedAdd(*rcFreeCount(pc.data),~0u);
        rcCells(pc.data)[slot].page=page;
        incrementCounter(pc.feedback,FB_RC_OCCUPIED);
    }
    uint prefix=WavePrefixSum(1u);
    uint count=WaveActiveSum(1u);
    uint base=0;
    if(WaveIsFirstLane())InterlockedAdd(control[0],count,base);
    rcQueue()[WaveReadLaneFirst(base)+prefix]=slot;
    incrementCounter(pc.feedback,FB_RC_TRACED);
    if(rcCells(pc.data)[slot].updates==0) incrementCounter(pc.feedback,FB_RC_NEW);
}
