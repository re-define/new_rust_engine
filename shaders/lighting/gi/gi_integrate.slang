#include "lighting/radiance/screen_irradiance.slang"

// 64 lanes on Wave8/16/32/64 hardware span at most 8 subgroups.
groupshared DirectionMoments momentTile[8];
groupshared float3 totals[8];
groupshared uint waveCount;

DirectionMoments waveMoments(DirectionMoments s) {
    s.dc=WaveActiveSum(s.dc);
    s.x=WaveActiveSum(s.x);
    s.y=WaveActiveSum(s.y);
    s.z=WaveActiveSum(s.z);
    s.xx=WaveActiveSum(s.xx);
    s.yy=WaveActiveSum(s.yy);
    s.xy=WaveActiveSum(s.xy);
    s.yz=WaveActiveSum(s.yz);
    s.zx=WaveActiveSum(s.zx);
    return s;
}

void integrateProbeBin(uint index, uint lane, DirectionBin bin) {
    static_assert(GI_EDGE*GI_EDGE==PROBE_RAYS && sizeof(IrradianceTile)<=STRIDE_DIRECTION_TILE,
                  "The convolution must fit the retired probe allocation");
    float area=binArea(bin);
    float d=hitDistance(bin);
    float3 axis=screenLayout.baseDirection(lane);
    if(lane==0)waveCount=0;
    DirectionMoments local=waveMoments(projectDirections(binValue(bin)*(1./PROBE_RAYS),axis));
    float3 stats=WaveActiveSum(float3(area,d<RC_EXTENT?area/max(0.02,d):0,movingArea(bin)));
    GroupMemoryBarrierWithGroupSync();
    if(WaveIsFirstLane()) {
        uint slot;
        InterlockedAdd(waveCount,1u,slot);
        momentTile[slot]=local;
        totals[slot]=stats;
    }
    GroupMemoryBarrierWithGroupSync();
    DirectionMoments m=momentTile[0];
    [loop]for(uint j=1;j<waveCount;j++)m=addMoments(m,momentTile[j]);
    if(lane==0) {
        float3 a=totals[0];
        [loop]for(uint k=1;k<waveCount;k++)a+=totals[k];
        ((Probe*)pc.probes)[index].phaseOrGuide=float2(a.y/max(a.x,1.),a.z/PROBE_RAYS);
    }
    float3 irradiance=m.diffuse(irradianceAxis(lane));
    ((IrradianceTile*)pc.scratch)[index].texel[lane]=packRadiance(irradiance);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_filter_integrate(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe p=((Probe*)pc.probes)[index];
    DirectionTile* src=directionTiles(pc.historySrc);
    DirectionTile* dst=directionTiles(pc.historyDst);
    if(index==0 && lane==0)
        stampSignal(cam,(uint*)pc.historyDst,traceMode(cam));
    if(p.depth<=0) {
        if(lane==0)dst[index].guide=0;
        return;
    }
    DirectionBin center=filterProbeBin(cam,grid,index,lane,3u,p,src,dst);
    // Fuse `GiIntegrate` directly in registers (zero 6 MB `directions` round-trip!).
    integrateProbeBin(index,lane,center);
}
