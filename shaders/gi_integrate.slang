#include "screen_irradiance.slang"

// The final spatial pass publishes the directional atlas for the next PDF.
// Reuse its dead scratch space for the current frame's irradiance charts.
groupshared DirectionMoments momentTile[PROBE_RAYS];
groupshared float3 totals[PROBE_RAYS];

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
    if(probes[index].normal.w<=0)return;
    DirectionBin bin=directionTiles(pc.historySrc)[index].bins[lane];
    float area=binArea(bin);
    float d=hitDistance(bin);
    float3 axis=screenLayout.baseDirection(lane);
    momentTile[lane]=projectDirections(binValue(bin)*(1./PROBE_RAYS),axis);
    totals[lane]=float3(area,d<RC_EXTENT?area/max(0.02,d):0,movingArea(bin));
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint step=PROBE_RAYS/2;step>0;step>>=1) {
        if(lane<step) {
            momentTile[lane]=addMoments(momentTile[lane],momentTile[lane+step]);
            totals[lane]+=totals[lane+step];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if(lane==0) {
        float3 a=totals[0];
        probes[index].radiance.yz=float2(a.y/max(a.x,1.),a.z/PROBE_RAYS);
    }
    DirectionMoments m=momentTile[0];
    float3 irradiance=m.diffuse(irradianceAxis(lane));
    ((IrradianceTile*)pc.scratch)[index].texel[lane]=packRadiance(irradiance);
}
