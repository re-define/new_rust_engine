// Composite children in stable texel order. Their area is measured in
// parent solid angles. Cosine belongs to the later irradiance convolution.
groupshared uint2 directionSamples[PROBE_RAYS*4];
groupshared uint movingQuarters;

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
    if(lane==0)movingQuarters=0;
    [unroll]for(uint j=0;j<4;j++)directionSamples[lane+j*PROBE_RAYS]=0;
    GroupMemoryBarrierWithGroupSync();
    uint slot=p.firstRay+lane;
    uint3 job=decodeJob(((uint*)pc.work)[4+slot]);
    uint child=job.z==0?0:job.z-1;
    uint2 hit=((uint2*)pc.rayLights)[slot];
    directionSamples[job.y+PROBE_RAYS*child]=hit;
    float2 ray=unpackPair(hit.y);
    if(ray.y<0)InterlockedAdd(movingQuarters,uint(ray.x*4));
    GroupMemoryBarrierWithGroupSync();

    uint64_t fb=viewFeedback(cam);
    if(lane==0) {
        bool young=(p.flagsAndSpeed&PROBE_YOUNG)!=0;
        bool moving=movingQuarters>0.01*(4*PROBE_RAYS);
        uint flags=1u|(moving?PROBE_MOVING:0u)|(young?PROBE_DISOCCLUDED:0u);
        dst[index].guide=uint4(flags,asuint(p.position));
        accumulateCounter(fb,FB_GI_DISOCCLUDED,uint(young));
    }

    float3 sum=0;
    float area=0,closest=RC_EXTENT,moving=0;
    float cap=10./lightingExposure(cam,pc.scratch,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    [unroll]for(uint j=0;j<4;j++) {
        uint2 sample=directionSamples[lane+j*PROBE_RAYS];
        float2 info=unpackPair(sample.y);
        if(info.x<=0)continue;
        float3 rgb=unpackRadiance(sample.x)*info.x;
        float peak=max(rgb.x,max(rgb.y,rgb.z));
        sum+=rgb*(cap/max(peak,cap));
        area+=info.x;
        closest=min(closest,abs(info.y));
        if(info.y<0)moving+=info.x;
    }
    bool active=area>0;
    accumulateCounter(fb,FB_GI_BIN_ACTIVE,uint(active));
    accumulateCounter(fb,FB_GI_BIN_MOVING,uint(moving>0));
    accumulateCounter(fb,FB_GI_BIN_STILL,uint(active && moving==0));
    dst[index].bins[lane]=encodeBin(sum/max(area,0.25),closest,area,moving);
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
    int2 offset=int2(seedPixel(center,cam.screen_and_counts.x))-int2(probeJitter(cam.screen_and_counts.w));
    int2 coord=(offset+int(PROBE_SPACING/2))/int(PROBE_SPACING);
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
    if(pc.phase==3 && index==0 && lane==0)
        stampSignal(cam,(uint*)pc.historyDst,traceMode(cam));
    if(p.depth<=0) {
        if(lane==0)dst[index].guide=0;
        return;
    }
    uint4 guide=src[index].guide;
    if(lane==0)dst[index].guide=guide;
    bool dynamic=(guide.x&PROBE_MOVING)!=0;
    bool relaxed=dynamic || (guide.x&PROBE_DISOCCLUDED)!=0;
    uint count=dynamic?12u:4u;
    if(lane<count)neighbors[lane]=matchProbe(cam,lane,p,grid);
    GroupMemoryBarrierWithGroupSync();

    DirectionBin center=src[index].bins[lane];
    float3 axis=probeRay(lane,0,probePhase(cam,p,index,grid,pc.noise));
    float depth=hitDistance(center);
    float total=binArea(center)>0?1:0;
    float3 sum=binValue(center)*total;
    [loop]for(uint j=0;j<count;j++) {
        ProbeTap neighbor=neighbors[j];
        if(neighbor.weight<=0)continue;
        DirectionBin tap=src[neighbor.index].bins[lane];
        if(binArea(tap)<=0)continue;
        float w=neighbor.weight*probeHitAgreement(axis,neighbor.delta,depth,hitDistance(tap),relaxed);
        sum+=w*binValue(tap);
        total+=w;
    }

    // The measured distances remain fixed through the three passes.
    // Only the filtered radiance feeds the next importance distribution.
    uint2 coord=uint2(index%grid.x,index/grid.x)*8+uint2(lane&7u,lane>>3);
    float noise=blueScalar(pc.noise,coord,(cam.screen_and_counts.w&7u)+pc.phase+10u);
    center.color=packRadiance(sum/max(total,1.e-6),noise);
    dst[index].bins[lane]=center;
}
