// Re-bin each traced ray at its actual direction. A single blue-noise
// pair shifts the footprint coherently within the probe. Integer atomic
// sums are order independent even when opposite sides of a fold collide.
groupshared uint energyR[PROBE_RAYS],energyG[PROBE_RAYS],energyB[PROBE_RAYS];
groupshared uint areas[PROBE_RAYS],motionArea[PROBE_RAYS],nearest[PROBE_RAYS];
groupshared uint movingQuarters;
groupshared float2 sScatterPhase, sScatterDither;
groupshared float sScatterCap;

[shader("compute")]
[numthreads(64,1,1)]
void cs_scatter(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe p=((Probe*)pc.probes)[index];
    if(p.depth<=0)return;
    DirectionTile* dst=directionTiles(pc.historyDst);
    if(lane==0) {
        movingQuarters=0;
        uint frame=cam.screen_and_counts.w&7u;
        uint2 tile=probeTile(cam,p,grid);
        sScatterPhase=blueSample(pc.noise,tile,frame);
        uint halfPeriod=(NOISE_FRAMES_PER_ROW*NOISE_FRAMES_PER_ROW-1u)/2u;
        sScatterDither=blueSample(pc.noise,tile,frame+halfPeriod);
        sScatterCap=10./lightingExposure(cam,pc.scratch,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    }
    energyR[lane]=0; energyG[lane]=0; energyB[lane]=0;
    areas[lane]=0; motionArea[lane]=0; nearest[lane]=asuint(RC_EXTENT);
    GroupMemoryBarrierWithGroupSync();

    uint slot=p.firstRay+lane;
    uint3 job=decodeJob(((uint*)pc.work)[4+slot]);
    uint2 hit=((uint2*)pc.rayLights)[slot];
    float2 info=unpackPair(hit.y);
    uint dstBin=scatterBin(job.y,job.z,sScatterPhase,sScatterDither);

    float cap=sScatterCap;
    float3 raw=unpackRadiance(hit.x);
    float peak=max(raw.x,max(raw.y,raw.z));
    float3 clamped=peak>cap?raw*(cap/peak):raw;
    float3 rgb=clamped*info.x;
    // Allow for all 64 lanes contributing to a single bin. Use the
    // largest float below 2^26 to avoid overflowing the uint accumulator.
    const float maxContribution=67108860.;
    uint3 energy=uint3(min(rgb*(maxContribution/cap),maxContribution));
    InterlockedAdd(energyR[dstBin],energy.r);
    InterlockedAdd(energyG[dstBin],energy.g);
    InterlockedAdd(energyB[dstBin],energy.b);
    uint quarters=uint(4.*info.x);
    InterlockedAdd(areas[dstBin],quarters);
    InterlockedMin(nearest[dstBin],asuint(abs(info.y)));
    if(info.y<0) {
        InterlockedAdd(motionArea[dstBin],quarters);
        InterlockedAdd(movingQuarters,quarters);
    }
    GroupMemoryBarrierWithGroupSync();

    uint64_t fb=viewFeedback(cam);
    if(lane==0) {
        bool young=(p.flagsAndSpeed&PROBE_YOUNG)!=0;
        bool moving=movingQuarters>0.01*(4*PROBE_RAYS);
        uint flags=1u|(moving?PROBE_MOVING:0u)|(young?PROBE_DISOCCLUDED:0u);
        dst[index].guide=uint4(flags,asuint(p.position));
        accumulateCounter(fb,FB_GI_DISOCCLUDED,uint(young));
    }
    float area=areas[lane]*0.25;
    float moving=motionArea[lane]*0.25;
    float3 sum=float3(energyR[lane],energyG[lane],energyB[lane])*(cap/maxContribution);
    bool active=area>0;
    accumulateCounter(fb,FB_GI_BIN_ACTIVE,uint(active));
    accumulateCounter(fb,FB_GI_BIN_MOVING,uint(moving>0));
    DirectionBin bin=encodeBin(sum/max(area,0.25),asfloat(nearest[lane]),area,moving);
    accumulateCounter(fb,FB_GI_BIN_QUARTERS,uint(4.*binArea(bin)));
    dst[index].bins[lane]=bin;
}

// Stationary probes use a cross. Only a probe with moving hits gathers
// the outer cross and diagonals. All 64 directions share the receiver tests.
static const int2 filterOffsets[12]={
    int2(-1,0),int2(1,0),int2(0,-1),int2(0,1),
    int2(-2,0),int2(2,0),int2(0,-2),int2(0,2),
    int2(-1,-1),int2(-1,1),int2(1,-1),int2(1,1)
};
struct ProbeTap {
    uint index;
    float weight;
    float3 delta;
};
groupshared ProbeTap neighbors[12];

ProbeTap matchProbe(GpuCamera cam,uint lane,Probe center,uint2 grid) {
    int2 coord=int2(probeTile(cam,center,grid));
    int2 xy=coord+filterOffsets[lane];
    ProbeTap result=(ProbeTap)0;
    if(any(xy<0) || any(xy>=int2(grid)))return result;
    uint q=xy.x+xy.y*grid.x;
    Probe other=((Probe*)pc.probes)[q];
    if(other.depth<=0)return result;
    result.index=q;
    float relative=(center.depth-other.depth)/center.depth;
    result.weight=exp2(-1000*relative*relative);
    result.delta=other.position-center.position;
    return result;
}

DirectionBin filterProbeBin(
    GpuCamera cam, uint2 grid, uint index, uint lane, uint phase,
    Probe p, DirectionTile* src, DirectionTile* dst
) {
    uint4 guide=src[index].guide;
    if(lane==0)dst[index].guide=guide;
    bool dynamic=(guide.x&PROBE_MOVING)!=0;
    bool relaxed=dynamic || (guide.x&PROBE_DISOCCLUDED)!=0;
    uint count=dynamic?12u:4u;
    if(lane<count)neighbors[lane]=matchProbe(cam,lane,p,grid);
    GroupMemoryBarrierWithGroupSync();

    DirectionBin center=src[index].bins[lane];
    float3 axis=screenLayout.baseDirection(lane);
    float depth=binArea(center)>0?hitDistance(center):-1;
    float total=depth>=0?1:0;
    float3 sum=binValue(center)*total;
    float distSum=0;
    [loop]for(uint j=0;j<count;j++) {
        ProbeTap neighbor=neighbors[j];
        if(neighbor.weight<=0)continue;
        DirectionBin tap=src[neighbor.index].bins[lane];
        if(binArea(tap)<=0)continue;
        float tapDist=hitDistance(tap);
        float w=neighbor.weight*probeHitAgreement(axis,neighbor.delta,depth,tapDist,relaxed);
        sum+=w*binValue(tap);
        distSum+=w*tapDist;
        total+=w;
    }

    // Preserve donor-filled bins across subsequent filter passes with valid
    // filtered distance and minimum quarter-cell area; keep measured rays intact.
    uint2 coord=uint2(index%grid.x,index/grid.x)*8+uint2(lane&7u,lane>>3);
    float noise=blueScalar(pc.noise,coord,(cam.screen_and_counts.w&7u)+phase+10u);
    if(depth<0 && total>0) {
        center=encodeBin(0,distSum/total,0.25,0);
    }
    center.color=packRadiance(sum/max(total,1.e-6),noise);
    dst[index].bins[lane]=center;
    return center;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_filter(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe p=((Probe*)pc.probes)[index];
    DirectionTile* src=directionTiles(pc.historySrc);
    DirectionTile* dst=directionTiles(pc.historyDst);
    if(p.depth<=0) {
        if(lane==0)dst[index].guide=0;
        return;
    }
    filterProbeBin(cam,grid,index,lane,pc.phase,p,src,dst);
}
