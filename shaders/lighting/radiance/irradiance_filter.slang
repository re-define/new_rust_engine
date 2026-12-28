#define IRRADIANCE_FIELD 1
#include "lighting/radiance/radiance_filter.slang"
#include "sampling/storage.slang"
#include "sampling/metrics.slang"
#include "sampling/irradiance.slang"

// Low frequency convolution only. Keep depth at full angular resolution.
// Averaging each 2x2 parent reduces the convolution to 64 taps and
// matches the half-rate trace exactly.
groupshared float4 incident[64];
groupshared float4 axisValid[64]; // xyz = direction, w = valid ray fraction in [0, 1]
[shader("compute")]
[numthreads(64,1,1)]
void cs_integrate(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    RcCell cell=rcCells(pc.data)[rcJobSlot(group.x)];
    RcPage* page=rcPage(pc.data,cell.page);
    float4 value=0;
    uint validCount=0u;
    [unroll]for(uint k=0;k<4;k++) {
        RcRay ray=page->rays[rcLayout.child(lane,k)];
        // Moving/invalid (`65535`) and backface rays are excluded from the hemisphere denominator;
        // sky misses (`depthKey == 0`) are valid 0-bounce samples (primary sky is in Indirect).
        if(ray.depthKey==65535u || rcBack(ray)) continue;
        validCount++;
        if(ray.depthKey!=0)
            value+=float4(unpackRadiance(ray.bounce)+unpackRadiance(ray.sky),1.0/max(rcDepth(ray),0.01));
    }
    float invValid = (validCount > 0u) ? (1.0 / float(validCount)) : 0.0;
    incident[lane]=value*invValid;
    axisValid[lane]=float4(rcLayout.baseDirection(lane), float(validCount)*0.25);
    GroupMemoryBarrierWithGroupSync();
    if(lane>=FIELD_IRR_RES*FIELD_IRR_RES)return;
    float3 n=equalAreaCenter(lane,FIELD_IRR_RES);
    float4 sum=0;
    float weight=0;
    [loop]for(uint i=0;i<64;i++) {
        float w=saturate(dot(axisValid[i].xyz,n))*axisValid[i].w;
        sum+=incident[i]*w;
        weight+=w;
    }
    sum/=max(weight,1.e-6);
    page->irradiance[lane]=uint2(packRadiance(sum.rgb),packPair(float2(sum.w,0.0)));
}

groupshared float depths[RC_RAYS];
groupshared uint backCount,nearestFront;

[shader("compute")]
[numthreads(16,16,1)]
void cs_occlusion(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint slot=rcJobSlot(group.x);
    RcCell cell=rcCells(pc.data)[slot];
    RcPage* page=rcPage(pc.data,cell.page);
    float step=rcStep(slot/RC_CELLS);
    float4 offset=page->relocation;
    float maximum=1.732050808+length(offset.xyz)/step;
    RcRay ray=page->rays[lane];
    bool hit=ray.depthKey!=0 && ray.depthKey!=65535u;
    bool back=hit && rcBack(ray);
    float scale=(ray.depthKey&FIELD_THIN)!=0?4.0:1.0;
    float d=hit?min(maximum,scale*rcDepth(ray)/step):maximum;
    depths[lane]=d;
    if(lane==0) {backCount=0;nearestFront=asuint(maximum);}
    GroupMemoryBarrierWithGroupSync();
    uint waveBack=WaveActiveCountBits(back);
    float waveMin=WaveActiveMin(back ? maximum : d);
    if(WaveIsFirstLane()) {
        if(waveBack>0u) InterlockedAdd(backCount,waveBack);
        InterlockedMin(nearestFront,asuint(waveMin));
    }

    // Compute E[d] and E[d*d] separately. Filtering squared means would
    // erase the variance cue at the silhouette of a nearby occluder.
    int2 center=int2(lane%FIELD_RES,lane/FIELD_RES);
    float2 sum=0;
    float total=0;
    [unroll]for(int y=-1;y<=1;y++) {
        [unroll]for(int x=-1;x<=1;x++) {
            float w=fieldKernel(float(x*x+y*y));
            float t=depths[equalAreaNeighbor(center+int2(x,y),FIELD_RES)];
            sum+=w*float2(t,t*t);
            total+=w;
        }
    }
    float2 current=sum/total;
    if(cell.updates>1)current=lerp(unpackPair(page->moments[lane]),current,0.25);
    page->moments[lane]=packPair(current);
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        float valid=fieldValid(backCount,RC_RAYS,asfloat(nearestFront))?1.0:0.0;
        if(valid==0)incrementCounter(pc.feedback,FB_FIELD_INVALID);
        if(cell.updates>1) {
            float change=max(abs(valid-offset.w)*0.25,1.0/255.0);
            valid=saturate(offset.w+(valid>0?change:-change));
        }
        page->relocation.w=valid;
    }
}
