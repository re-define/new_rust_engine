#include "screen_irradiance.slang"

// The final spatial pass publishes the directional atlas for the next PDF.
// Reuse its dead scratch space for the current frame's irradiance charts.
groupshared DirectionMoments momentTile[PROBE_RAYS];
groupshared float3 totals[PROBE_RAYS];

// Reduce the nine RGB moments and hit statistics in registers first.
// Wave lanes need not be consecutive workgroup indices. Allocate a shared
// slot per participating subgroup only, including partial subgroups.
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

[shader("compute")]
[numthreads(64,1,1)]
void cs_integrate(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    static_assert(GI_EDGE*GI_EDGE==PROBE_RAYS && sizeof(IrradianceTile)<=STRIDE_DIRECTION_TILE,
                  "The convolution must fit the retired probe allocation");
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe* probes=(Probe*)pc.probes;
    if(probes[index].depth<=0)return;
    DirectionBin bin=directionTiles(pc.historySrc)[index].bins[lane];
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
        probes[index].guide=float2(a.y/max(a.x,1.),a.z/PROBE_RAYS);
    }
    float3 irradiance=m.diffuse(irradianceAxis(lane));
    ((IrradianceTile*)pc.scratch)[index].texel[lane]=packRadiance(irradiance);
}
