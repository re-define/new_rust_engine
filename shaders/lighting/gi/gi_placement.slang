Probe makeSeed(GpuCamera cam,uint2 pixel) {
    Surface s;
    Probe p=(Probe)0;
    if(!loadSurface(cam,pixel,s) || !any(s.diffuse>0))return p;
    p.position=s.p;
    p.depth=abs(mul(cam.view,float4(s.p,1)).z);
    p.normal=s.n;
    p.pixel=pixel.y*cam.screen_and_counts.x+pixel.x;
    p.flagsAndSpeed=s.shading==SHADING_FOLIAGE?PROBE_FOLIAGE:0u;
    return p;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_place(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    if(any(id.xy>=grid))return;
    uint index=id.y*grid.x+id.x;
    if(index==0) {
        *(uint4*)pc.work=uint4(0,1,1,0);
        *(uint4*)pc.scratch=uint4(0,1,1,0);
        *adaptiveHead(pc.probes,grid)=uniformCount(grid);
    }
    Probe* probes=(Probe*)pc.probes;
    uint2 px=min(size-1,id.xy*PROBE_SPACING+probeJitter(cam.screen_and_counts.w));
    probes[index]=makeSeed(cam,px);
    // A previous allocation may have been larger. All downstream passes
    // skip seeds with zero depth, including consumers outside the gather.
    uint extra=uniformCount(grid)+index;
    if(extra<probeCapacity(grid))probes[extra]=(Probe)0;
}

struct ProbeCandidates {
    uint mask;
    Probe trials[ADAPTIVE_TRIALS];
};
groupshared uint masks[8];

float uniformCoverage(Probe p,uint2 pixel,uint2 grid,uint frame) {
    ProbeFootprint q=probeFootprint(float2(pixel),grid,frame);
    float support=0;
    [unroll]for(uint k=0;k<4;k++) {
        Probe other=((Probe*)pc.probes)[q.tile(k,grid)];
        support+=q.weight(k)*probeSupportWeights(p.position,p.normal,p.depth,foliageProbe(p),other).x;
    }
    return support;
}

// One scrambled 4x2 set per jittered uniform seed. Retain only receivers
// with insufficient primary support, even if fallback lighting is possible.
[shader("compute")]
[numthreads(64,1,1)]
void cs_mark(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    static_assert(sizeof(ProbeCandidates)<=STRIDE_DIRECTION_TILE,"Candidate mask exceeds scratch capacity");
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    uint frame=cam.screen_and_counts.w;
    uint local=lane/ADAPTIVE_TRIALS;
    uint trial=lane%ADAPTIVE_TRIALS;
    uint tile=linearGroup(group)*8u+local;
    if(trial==0)masks[local]=0;
    GroupMemoryBarrierWithGroupSync();
    ProbeCandidates* candidates=(ProbeCandidates*)pc.scratch;
    if(tile<uniformCount(grid)) {
        uint2 xy=uint2(tile%grid.x,tile/grid.x);
        uint2 scramble=uint2(pcg16(uint3(xy,frame&7u)).xy*65536.);
        float2 u=hammersley16(trial,ADAPTIVE_TRIALS,scramble);
        int2 px=int2(xy*PROBE_SPACING+probeJitter(frame)+uint2(u*PROBE_SPACING))-int(PROBE_SPACING/2);
        if(all(px>=0) && all(px<int2(size))) {
            Probe p=makeSeed(cam,uint2(px));
            if(p.depth>0 && uniformCoverage(p,uint2(px),grid,frame)<MIN_PROBE_WEIGHT) {
                candidates[tile].trials[trial]=p;
                InterlockedOr(masks[local],1u<<trial);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if(trial==0 && tile<uniformCount(grid)) {
        candidates[tile].mask=masks[local];
        accumulateCounter(viewFeedback(cam),FB_GI_DEMAND,countbits(masks[local]));
    }
}

bool alreadyCovered(ProbeCandidates* candidates,Probe p,uint trial,uint2 grid,GpuCamera cam) {
    uint width=cam.screen_and_counts.x;
    float2 pixel=float2(seedPixel(p,width));
    ProbeFootprint q=probeFootprint(pixel,grid,cam.screen_and_counts.w);
    float support=0;
    [loop]for(uint k=0;k<4;k++) {
        uint tile=q.tile(k,grid);
        // Read immutable mark masks, never a neighbor's live allocation.
        uint earlier=candidates[tile].mask&((1u<<trial)-1u);
        float best=0;
        [loop]while(earlier!=0) {
            Probe other=candidates[tile].trials[firstbitlow(earlier)];
            earlier&=earlier-1u;
            float tent=adaptiveTent(pixel,other,width);
            float w=probeSupportWeights(p.position,p.normal,p.depth,foliageProbe(p),other).x;
            best=max(best,tent*w);
            if(support+best>=MIN_PROBE_WEIGHT)return true;
        }
        support+=best;
    }
    return false;
}

// The half-atlas budget belongs to the whole view. A complex silhouette
// may claim more than two probes without reserving capacity in flat tiles.
groupshared uint starts[8];
[shader("compute")]
[numthreads(64,1,1)]
void cs_spawn(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint local=lane/ADAPTIVE_TRIALS;
    uint trial=lane%ADAPTIVE_TRIALS;
    uint tile=linearGroup(group)*8u+local;
    ProbeCandidates* candidates=(ProbeCandidates*)pc.scratch;
    if(trial==0)masks[local]=0;
    GroupMemoryBarrierWithGroupSync();
    Probe p=(Probe)0;
    uint marked=0;
    if(tile<uniformCount(grid))marked=candidates[tile].mask;
    if((marked&(1u<<trial))!=0) {
        p=candidates[tile].trials[trial];
        if(trial==0 || !alreadyCovered(candidates,p,trial,grid,cam))InterlockedOr(masks[local],1u<<trial);
        else incrementCounter(viewFeedback(cam),FB_GI_REDUNDANT);
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        uint count=0;
        [unroll]for(uint i=0;i<8;i++){starts[i]=count;count+=countbits(masks[i]);}
        uint first=0;
        if(count>0)InterlockedAdd(*adaptiveHead(pc.probes,grid),count,first);
        [unroll]for(uint j=0;j<8;j++)starts[j]+=first;
    }
    GroupMemoryBarrierWithGroupSync();
    if(tile>=uniformCount(grid))return;
    uint mask=masks[local];
    uint begin=min(starts[local],probeCapacity(grid));
    if(trial==0) {
        uint count=min(countbits(mask),probeCapacity(grid)-begin);
        adaptiveMap(pc.probes,grid)[tile]=uint2(begin,count);
        if(count>=2)incrementCounter(viewFeedback(cam),FB_GI_DUAL_TILE);
    }
    if((mask&(1u<<trial))==0)return;
    uint slot=begin+countbits(mask&((1u<<trial)-1u));
    if(slot<probeCapacity(grid))((Probe*)pc.probes)[slot]=p;
    else incrementCounter(viewFeedback(cam),FB_GI_NO_SLOT);
}
