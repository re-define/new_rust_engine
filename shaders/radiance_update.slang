import common;
#include "air_segment.slang"
#include "sampling/sequence.slang"
#include "world_cache.slang"
#include "sampling/budget.slang"
#include "probe_support.slang"
#include "radiance_cache.slang"
#include "radiance_push.slang"

// 0..2 dispatch, 3 reset, 4..6 priority cutoff/remaining/used, 7 page
// tickets, 8..23 cost histogram, 24 free count, 25..27 cold reservations.
[shader("compute")]
[numthreads(128,1,1)]
void cs_begin(uint3 id:SV_DispatchThreadID) {
    uint i=id.x;
    if(i<RC_COUNT)rcDemand()[i]=0;
    if(i<RC_MAX_UPDATES*RC_PDF_WORDS)rcBrdf(0)[i]=0;
    if(i<32 && i>=4)rcControl()[i]=0;
    if(i!=0)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint4 stamp=worldStamp(cam,true);
    uint4 old=*(uint4*)pc.data;
    old.x++;
    bool reset=any(old!=stamp) || (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0;
    if(reset)*rcFreeCount(pc.data)=RC_PAGES;
    *(uint4*)pc.data=stamp;
    *(uint4*)pc.work=uint4(0,1,1,reset?1u:0u);
    *(uint4*)pc.tiles=uint4(0,1,1,0);
}

// Both scatter passes must resolve exactly the same receiver and clipmap.
// A reflection-only request does not require a screen-probe GI provider.
bool rcReceiver(GpuCamera cam,uint index,out RcRegion region,out float3 direction) {
    region=(RcRegion)0;
    direction=0;
    if(index>=pc.probeCount)return false;
    float3 position;
    if(pc.probes!=0) {
        Probe p=((Probe*)pc.probes)[index];
        if(p.normal.w<=0)return false;
        position=p.position.xyz;
        direction=p.normal.xyz;
    } else {
        uint2 size=cam.screen_and_counts.xy;
        uint stride=probeGrid(size).x;
        uint2 px=min(size-1,uint2(index%stride,index/stride)*PROBE_SPACING+PROBE_SPACING/2);
        float3 n;
        float rough,alpha;
        bool foliage;
        if(!reconstructWorldPosFromVis64(cam,pc.vis,px,size,position) ||
           !unpackGbufNormal(gTextures[pc.gbuf>>16].Load(int3(px,0)),n,rough,foliage,alpha))return false;
        direction=reflect(normalize(position),n);
    }
    return rcRegion(cam,position,region);
}
[shader("compute")]
[numthreads(64,1,1)]
void cs_mark(uint3 id:SV_DispatchThreadID) {
    RcRegion region;
    float3 direction;
    if(!rcReceiver(*(GpuCamera*)pc.camera,linearThread64(id),region,direction))return;
    [unroll]for(uint j=0;j<8;j++) {
        uint slot=rcIndex(region.cell+rcCorner(j),region.level);
        InterlockedOr(rcDemand()[slot],1u);
    }
}

[shader("compute")]
[numthreads(128,1,1)]
void cs_rank(uint3 id:SV_DispatchThreadID) {
    uint slot=id.x;
    if(slot>=RC_COUNT)return;
    uint* control=rcControl();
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
    // Last use and last trace are different clocks. The absolute cap also
    // bounds the pool under an adversarial stream of disjoint requests.
    bool retire=demand==0 && (any(cell.cell!=coord) || frame-cell.lastUse>RC_UNUSED_FRAMES);
    if(cell.page!=0 && (retire || !rcCurrent(frame,cell.frame))) {
        uint free;
        InterlockedAdd(*rcFreeCount(pc.data),1u,free);
        rcFree(pc.data)[free]=cell.page;
        cell=(RcCell)0;
        rcCells(pc.data)[slot]=cell;
    }
    if(cell.page!=0)incrementCounter(pc.feedback,FB_RC_OCCUPIED);
    if(demand==0)return;
    float3 origin=rcLocation(cam,coord,level);
    uint key=incidentKey(cam,origin);
    bool valid=cell.page!=0 && cell.updates!=0 && all(cell.cell==coord) && cell.lights==key;
    incrementCounter(pc.feedback,FB_RC_MARKED);
    if(valid) {
        rcReady(pc.data)[slot]=cell.page;
        incrementCounter(pc.feedback,FB_RC_READY);
    } else {
        cell.updates=0;
        cell.cell=coord;
        cell.lights=key;
        InterlockedAdd(control[25],1u);
    }
    cell.lastUse=frame;
    rcCells(pc.data)[slot]=cell;
    uint cost=rcTraceCost(origin);
    uint rank=rcRank(valid,level,frame-cell.frame);
    rcDemand()[slot]=(rank<<8)|cost;
    InterlockedAdd(control[8+rank],cost);
}
[shader("compute")]
[numthreads(1,1,1)]
void cs_budget() {
    uint* control=rcControl();
    SampleBudget budget=allocateBudget(control+8,16,RC_MAX_UPDATES);
    control[24]=*rcFreeCount(pc.data);
    control[4]=budget.cutoff;
    control[5]=budget.remaining;
}

[shader("compute")]
[numthreads(128,1,1)]
void cs_compact(uint3 id:SV_DispatchThreadID) {
    uint slot=id.x;
    if(slot>=RC_COUNT)return;
    uint* control=rcControl();
    uint request=rcDemand()[slot];
    if(request==0)return;
    rcDemand()[slot]=0;
    uint rank=request>>8;
    uint cost=request&255u;
    bool full=cost==4u;
    if(rank==0) {
        // Reserve one coarse sphere per cold request before upgrading
        // nearby ones. Bound even a complete camera cut by the ray budget.
        uint ticket;
        InterlockedAdd(control[26],1u,ticket);
        if(ticket>=RC_MAX_UPDATES)return;
        if(full) {
            uint extra;
            InterlockedAdd(control[27],3u,extra);
            full=control[25]+extra+3u<=RC_MAX_UPDATES;
        }
    } else {
        SampleBudget budget={control[4],control[5]};
        uint order=0;
        if(rank==budget.cutoff)InterlockedAdd(control[6],cost,order);
        if(!budget.admitsCost(rank,order,cost))return;
    }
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
    uint job=WaveReadLaneFirst(base)+prefix;
    rcDemand()[slot]=job+1u;
    rcQueue()[job]=slot|(full?RC_FULL_RATE:0);
    incrementCounter(pc.feedback,FB_RC_TRACED);
    if(rank==0)incrementCounter(pc.feedback,FB_RC_NEW);
}

// Scatter normalized three-band transfer into the eight **scheduled**
// neighbors. Fixed-point sums are invariant to append order. The scale
// includes a worst case in which every seed maps to the same world cell.
[shader("compute")]
[numthreads(64,1,1)]
void cs_scatter(uint3 id:SV_DispatchThreadID) {
    uint index=linearThread64(id);
    GpuCamera cam=*(GpuCamera*)pc.camera;
    RcRegion region;
    float3 n;
    if(!rcReceiver(cam,index,region,n))return;
    DiffuseSH sh=projectDiffuse(n,1.0);
    if(pc.brdf!=0)sh=probeDistributions(pc.brdf)[index];
    if(sh.first.w<=0)return;
    float scale=float(min(32768u,0x3fffffffu/max(pc.probeCount,1u)));
    float norm=scale/sh.first.w;
    int3 a=int3(round(sh.first.xyz*norm));
    int3 b=int3(round(sh.diagonal*norm));
    int3 c=int3(round(sh.mixed*norm));
    [loop]for(uint k=0;k<8;k++) {
        uint slot=rcIndex(region.cell+rcCorner(k),region.level);
        uint ref=rcDemand()[slot];
        if(ref==0 || (rcQueue()[ref-1u]&RC_FULL_RATE)==0)continue;
        uint* dst=rcBrdf(ref-1u);
        [unroll]for(uint j=0;j<3;j++) {
            InterlockedAdd(dst[j],asuint(a[j]));
            InterlockedAdd(dst[j+3],asuint(b[j]));
            InterlockedAdd(dst[j+6],asuint(c[j]));
        }
        InterlockedAdd(dst[9],uint(scale));
    }
}
DiffuseSH rcDistribution(uint job) {
    uint* a=rcBrdf(job);
    DiffuseSH sh;
    sh.first=float4(float3(asint(uint3(a[0],a[1],a[2]))),float(a[9]));
    sh.diagonal=float3(asint(uint3(a[3],a[4],a[5])));
    sh.mixed=float3(asint(uint3(a[6],a[7],a[8])));
    return sh;
}
// Each hemisphere tile is either one 8x8 job or four 8x8 children.
// No direction is measured twice, even when the cost cutoff changes.
[shader("compute")]
[numthreads(64,1,1)]
void cs_tiles(uint3 id:SV_DispatchThreadID) {
    uint job=id.x;
    if(job>=rcControl()[0])return;
    uint request=rcQueue()[job];
    uint mask=0;
    if((request&RC_FULL_RATE)!=0) {
        DiffuseSH sh=rcDistribution(job);
        [unroll]for(uint parent=0;parent<RC_TILE_COUNT;parent++) {
            float3 d=equalAreaCenter(parent,RC_TILE_SIDE);
            if(sh.first.w>0 && diffuseDensity(sh,d)>0)mask|=1u<<parent;
        }
    }
    rcQueue()[job]=(request&RC_JOB_MASK)|(mask<<24);
    uint dst;
    InterlockedAdd(rcTiles()[0],RC_TILE_COUNT+3u*countbits(mask),dst);
    [unroll]for(uint parent=0;parent<RC_TILE_COUNT;parent++) {
        if((mask&(1u<<parent))!=0) {
            [unroll]for(uint child=0;child<4;child++)
                rcTiles()[4+dst++]=(job<<8)|(parent<<2)|child|128u;
        } else rcTiles()[4+dst++]=(job<<8)|(parent<<2);
    }
}
