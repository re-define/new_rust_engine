// Each lane owns one leaf. Sorting the samples by parent in shared
// memory lets the gather shader reduce entire cones without float atomics.
groupshared uint2 directionSamples[PROBE_RAYS*4];
groupshared uint movingHits;
[shader("compute")]
[numthreads(64,1,1)]
void cs_scatter(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    DirectionTile* dst=directionTiles(pc.historyDst);
    if(index==0 && lane==0)stampSignal(cam,(uint*)pc.historyDst,traceMode(cam));
    if(lane==0 && index<uniformCount(grid))
        historyMap(pc.historyDst,grid)[index]=adaptiveMap(pc.probes,grid)[index];
    Probe p=((Probe*)pc.probes)[index];
    if(p.normal.w<=0) {
        if(lane==0)dst[index].guide=0;
        return;
    }
    if(lane==0)movingHits=0;
    [unroll]for(uint j=0;j<4;j++)directionSamples[lane+j*PROBE_RAYS]=0;
    GroupMemoryBarrierWithGroupSync();
    if(lane<asuint(p.radiance.z)) {
        uint slot=(asuint(p.radiance.y)&0x7fffffffu)+lane;
        uint3 job=decodeJob(((uint*)pc.work)[4+slot]);
        uint child=job.z==0?0:job.z-1;
        uint2 hit=((uint2*)pc.rayLights)[slot];
        directionSamples[job.y+PROBE_RAYS*child]=hit;
        if(unpackPair(hit.y).y<0)InterlockedOr(movingHits,PROBE_MOVING);
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        uint lights=((ProbeHistory*)pc.scratch)[index].lights;
        uint receiver=packGuide(p.normal.w,p.position.w,1);
        dst[index].guide=uint4(receiver!=0?receiver|movingHits:0,
            historyNormal(p.normal.xyz,lights),asuint(p.radiance.xw));
    }
    float4 sum=0;
    float area=0;
    float closest=RC_EXTENT;
    float moving=0;
    [unroll]for(uint j=0;j<4;j++) {
        uint2 sample=directionSamples[lane+j*PROBE_RAYS];
        float2 info=unpackPair(sample.y);
        if(info.x<=0)continue;
        float3 rgb=unpackRadiance(sample.x);
        float y=lightLuma(rgb);
        sum+=float4(rgb,y*y)*info.x;
        area+=info.x;
        closest=min(closest,abs(info.y));
        if(info.y<0)moving+=info.x;
    }
    float distance=moving>0?-closest:closest;
    DirectionBin bin=(DirectionBin)0;
    if(area>0.00001) {
        incrementCounter(viewFeedback(cam),FB_GI_BIN_ACTIVE);
        bin=temporalBin(cam,lane,((ProbeHistory*)pc.scratch)[index],sum/area,distance,area);
    }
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
    int2 coord=int2(seedPixel(center,cam.screen_and_counts.x)/PROBE_SPACING);
    int2 xy=coord+filterOffsets[lane];
    ProbeTap result=(ProbeTap)0;
    if(any(xy<0) || any(xy>=int2(grid)))return result;
    Probe* probes=(Probe*)pc.probes;
    float width=probeWidth(cam,center.normal.w);
    uint q=xy.x+xy.y*grid.x;
    uint2 extra=adaptiveMap(pc.probes,grid)[q];
    float w=seedSupport(center,probes[q],width);
    [unroll]for(uint j=0;j<2;j++) {
        if(extra[j]==INVALID_PROBE)continue;
        float other=seedSupport(center,probes[extra[j]],width);
        if(other>w) {w=other;q=extra[j];}
    }
    if(w<0.02)return result;
    result.index=q;
    float relative=(center.normal.w-probes[q].normal.w)/center.normal.w;
    result.weight=w*exp2(-1000*relative*relative);
    result.delta=probes[q].position.xyz-center.position.xyz;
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
    if(p.normal.w<=0)return;
    DirectionTile* src=directionTiles(pc.historySrc);
    DirectionTile* dst=directionTiles(pc.historyDst);
    uint4 guide=src[index].guide;
    if(lane==0)dst[index].guide=guide;
    bool dynamic=(guide.x&PROBE_MOVING)!=0;
    uint count=dynamic?12u:4u;
    if(lane<count)neighbors[lane]=matchProbe(cam,lane,p,grid);
    GroupMemoryBarrierWithGroupSync();
    DirectionBin center=src[index].bins[lane];
    float area=binArea(center);
    if(area<=0) {
        dst[index].bins[lane]=(DirectionBin)0;
        return;
    }
    float3 axis=screenLayout.baseDirection(lane);
    float distance=hitDistance(center);
    float4 current=binValue(center);
    float4 sum=current;
    float total=1;
    bool revealed=unpackPair(center.support).y<0;
    [loop]for(uint j=0;j<count;j++) {
        ProbeTap neighbor=neighbors[j];
        if(neighbor.weight<=0)continue;
        DirectionBin tap=src[neighbor.index].bins[lane];
        float coverage=binArea(tap);
        if(coverage<=0)continue;
        float other=hitDistance(tap);
        // A moving or newly revealed direction has no reliable endpoint
        // history. Preserve the surface and sign tests in either case.
        float w=neighbor.weight*probeHitAgreement(axis,neighbor.delta,distance,other,dynamic||revealed);
        if(w<=0)continue;
        w*=saturate(coverage/max(area*0.5,0.001));
        float4 v=binValue(tap);
        if(pc.phase>1) {
            float sigma=sqrt(varianceGI(current)+varianceGI(v));
            w*=exp2(-abs(lightLuma(v.rgb-current.rgb))/(0.04+2*sigma));
        }
        sum+=w*v;
        total+=w;
    }
    dst[index].bins[lane]=encodeBin(sum/total,distance,area,unpackPair(center.support).y);
}

// Sum the projected solid angles in a fixed order on every subgroup width.
// A constant field has the same normalized irradiance (E / pi) after splits.
groupshared float4 incident[PROBE_RAYS];
groupshared float3 support[PROBE_RAYS];
[shader("compute")]
[numthreads(64,1,1)]
void cs_integrate(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe* probes=(Probe*)pc.probes;
    if(probes[index].normal.w<=0)return;
    DirectionBin bin=directionTiles(pc.historySrc)[index].bins[lane];
    float area=binArea(bin);
    float d=abs(hitDistance(bin));
    float frames=unpackPair(bin.support).y;
    incident[lane]=binValue(bin)*area;
    support[lane]=float3(area,d<RC_EXTENT?area/max(0.02,d):0,frames<0?area:0);
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint step=PROBE_RAYS/2;step>0;step>>=1) {
        if(lane<step) {
            incident[lane]+=incident[lane+step];
            support[lane]+=support[lane+step];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if(lane==0) {
        float inv=1/max(support[0].x,0.00001);
        probes[index].radiance=incident[0]*inv;
        ((float2*)pc.scratch)[index]=support[0].yz*inv;
    }
}
