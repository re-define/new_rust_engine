// Each lane owns one leaf. Sorting the samples by parent in shared
// memory lets the gather shader reduce entire cones without float atomics.
groupshared uint2 directionSamples[PROBE_RAYS*4];
[shader("compute")]
[numthreads(64,1,1)]
void cs_scatter(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=grid.x*grid.y*2)return;
    DirectionTile* dst=directionTiles(pc.historyDst);
    if(index==0 && lane==0)stampSignal(cam,(uint*)pc.historyDst,traceMode(cam));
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
    if(lane>=PROBE_BINS)return;
    if(lane==0) {
        uint lights=((ProbeHistory*)pc.scratch)[index].lights;
        dst[index].guide=uint4(packGuide(p.normal.w,p.position.w,1),
            historyNormal(p.normal.xyz,lights),asuint(p.radiance.xw));
    }
    float4 sum=0;
    float area=0;
    float closest=RC_EXTENT;
    float moving=0;
    [unroll]for(uint k=0;k<4;k++) {
        uint cell=screenLayout.child(lane,k);
        [unroll]for(uint j=0;j<4;j++) {
            uint2 sample=directionSamples[cell+j*PROBE_RAYS];
            float2 info=unpackPair(sample.y);
            if(info.x<=0)continue;
            float3 rgb=unpackRadiance(sample.x);
            float y=lightLuma(rgb);
            sum+=float4(rgb,y*y)*info.x;
            area+=info.x;
            closest=min(closest,abs(info.y));
            if(info.y<0)moving+=info.x;
        }
    }
    float distance=moving>0?-closest:closest;
    DirectionBin bin=(DirectionBin)0;
    if(area>0.00001) {
        incrementCounter(viewFeedback(cam),FB_GI_BIN_ACTIVE);
        bin=temporalBin(cam,lane,((ProbeHistory*)pc.scratch)[index],sum/area,distance,area);
    }
    dst[index].bins[lane]=bin;
}

// Filter matched world directions before integrating. Positions are
// camera-relative, and both seeds must support the same surface plane.
[shader("compute")]
[numthreads(64,1,1)]
void cs_filter(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint thread=linearThread64(id);
    uint index=thread/PROBE_BINS;
    uint bin=thread%PROBE_BINS;
    if(index>=grid.x*grid.y*2)return;
    Probe* probes=(Probe*)pc.probes;
    Probe c=probes[index];
    if(c.normal.w<=0)return;
    DirectionTile* src=directionTiles(pc.historySrc);
    DirectionTile* dst=directionTiles(pc.historyDst);
    DirectionBin center=src[index].bins[bin];
    float area=binArea(center);
    if(area<=0) {
        dst[index].bins[bin]=(DirectionBin)0;
        return;
    }
    uint tile=index/2;
    int2 coord=int2(tile%grid.x,tile/grid.x);
    float width=probeWidth(cam,c.normal.w)*pc.step_size;
    float4 current=binValue(center);
    float4 sum=current;
    float total=1;
    [loop]for(int j=0;j<9;j++) {
        if(j==4)continue;
        int2 delta=int2(j%3,j/3)-1;
        int2 xy=coord+delta*int(pc.step_size);
        if(any(xy<0) || any(xy>=int2(grid)))continue;
        uint q=(xy.x+xy.y*grid.x)*2;
        float w=seedSupport(c,probes[q],width);
        float other=seedSupport(c,probes[q+1],width);
        if(other>w) {w=other;q++;}
        if(w<0.02)continue;
        DirectionBin tap=src[q].bins[bin];
        float coverage=binArea(tap);
        if(coverage<=0)continue;
        w*=(delta.x==0 || delta.y==0)?0.5:0.25;
        w*=saturate(coverage/max(area*0.5,0.001));
        float4 v=binValue(tap);
        if(pc.step_size>1) {
            float sigma=sqrt(varianceGI(current)+varianceGI(v));
            w*=exp2(-abs(lightLuma(v.rgb-current.rgb))/(0.04+2*sigma));
        }
        sum+=w*v;
        total+=w;
    }
    dst[index].bins[bin]=encodeBin(sum/total,hitDistance(center),area,unpackPair(center.support).y);
}

// Normalized irradiance (E / pi). Dividing by the sampled projected
// solid angle preserves a constant field even for grazing split strata.
[shader("compute")]
[numthreads(64,1,1)]
void cs_integrate(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearThread64(id);
    if(index>=grid.x*grid.y*2)return;
    Probe* probes=(Probe*)pc.probes;
    if(probes[index].normal.w<=0)return;
    DirectionTile* src=directionTiles(pc.historySrc);
    float4 sum=0;
    float weight=0;
    float inverseDistance=0,changed=0;
    [unroll]for(uint i=0;i<PROBE_BINS;i++) {
        DirectionBin bin=src[index].bins[i];
        float area=binArea(bin);
        sum+=binValue(bin)*area;
        weight+=area;
        float d=hitDistance(bin);
        if(abs(d)<RC_EXTENT)inverseDistance+=area/max(0.02,abs(d));
        float frames=unpackPair(bin.support).y;
        changed+=area*float(frames<0);
    }
    float inv=1/max(weight,0.00001);
    probes[index].radiance=sum*inv;
    // Use inverse distance so that sky directions have finite influence
    // and an unoccluded cone contributes zero instead of a large sentinel.
    ((float2*)pc.scratch)[index]=float2(inverseDistance,changed)*inv;
}
