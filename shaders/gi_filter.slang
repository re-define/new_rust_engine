// Each lane owns one leaf. Sorting the samples by parent in shared
// memory lets the gather shader reduce entire cones without float atomics.
groupshared uint2 directionSamples[PROBE_RAYS*4];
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
    [unroll]for(uint j=0;j<4;j++)directionSamples[lane+j*PROBE_RAYS]=0;
    GroupMemoryBarrierWithGroupSync();
    if(lane<asuint(p.radiance.z)) {
        uint slot=(asuint(p.radiance.y)&0x7fffffffu)+lane;
        uint3 job=decodeJob(((uint*)pc.work)[4+slot]);
        uint child=job.z==0?0:job.z-1;
        directionSamples[job.y+PROBE_RAYS*child]=((uint2*)pc.rayLights)[slot];
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        uint lights=((ProbeHistory*)pc.scratch)[index].lights;
        dst[index].guide=uint4(packGuide(p.normal.w,p.position.w,1),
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

// One group per probe. The same eight surface matches feed all directions.
struct ProbeTap {
    uint index;
    float weight;
    float3 delta;
};
groupshared ProbeTap neighbors[8];

ProbeTap matchProbe(GpuCamera cam,uint lane,Probe center,uint2 grid) {
    int2 coord=int2(seedPixel(center,cam.screen_and_counts.x)/PROBE_SPACING);
    uint k=lane+uint(lane>=4);
    int2 step=int2(k%3,k/3)-1;
    int2 xy=coord+step*int(pc.step_size);
    ProbeTap result=(ProbeTap)0;
    if(any(xy<0) || any(xy>=int2(grid)))return result;
    Probe* probes=(Probe*)pc.probes;
    float width=probeWidth(cam,center.normal.w)*pc.step_size;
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
    result.weight=w*((step.x==0 || step.y==0)?0.5:0.25);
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
    if(lane<8)neighbors[lane]=matchProbe(cam,lane,p,grid);
    GroupMemoryBarrierWithGroupSync();
    DirectionTile* src=directionTiles(pc.historySrc);
    DirectionTile* dst=directionTiles(pc.historyDst);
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
    [loop]for(uint j=0;j<8;j++) {
        ProbeTap neighbor=neighbors[j];
        if(neighbor.weight<=0)continue;
        DirectionBin tap=src[neighbor.index].bins[lane];
        float coverage=binArea(tap);
        if(coverage<=0)continue;
        float w=neighbor.weight*probeHitAgreement(axis,neighbor.delta,distance,hitDistance(tap));
        if(w<=0)continue;
        w*=saturate(coverage/max(area*0.5,0.001));
        float4 v=binValue(tap);
        if(pc.step_size>1) {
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
