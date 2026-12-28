#include "lighting/radiance/field_sampling.slang"
#include "raytracing/surface_trace.slang"
bool fieldReceiver(GpuCamera cam,uint2 px,out float3 p,out float3 normal) {
    p=0; normal=0;
    float rough,alpha;
    bool foliage;
    return reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,p) &&
        unpackGbufNormal(gTextures[pc.gbuf>>16].Load(int3(px,0)),normal,rough,foliage,alpha);
}
bool fieldMark(GpuCamera cam,uint index,out RcRegion region) {
    region=(RcRegion)0;
    if(index>=pc.probeCount)return false;
    uint2 size=cam.screen_and_counts.xy;
    uint columns=(size.x+FIELD_MARK_STRIDE-1u)/FIELD_MARK_STRIDE;
    uint2 block=uint2(index%columns,index/columns);
    uint frame=cam.screen_and_counts.w;
    uint lane=(frame+mixBits(index))&3u;
    uint2 px=fieldPixel(block*2+(uint2(lane,lane>>1)&1u),size,frame);
    float3 p,n,biased;
    if(!fieldReceiver(cam,px,p,n))return false;
    return fieldRegion(cam,px,p,n,region,biased);
}

// GBuffer-based relocation. Reject surfaces outside the cell's central
// half, and average a fixed 16-pixel Hammersley footprint in integer units.
groupshared int4 relocationSum;
[shader("compute")]
[numthreads(64,1,1)]
void cs_relocate(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint job=group.x;
    uint slot=rcJobSlot(job);
    uint level=slot/RC_CELLS;
    RcCell cell=rcCells(pc.data)[slot];
    RcPage* page=rcPage(pc.data,cell.page);
    GpuCamera cam=*(GpuCamera*)pc.camera;
    float step=rcStep(level);
    float3 origin=rcLocation(cam,cell.cell,level);
    float4 old=0;
    if(cell.updates!=0)old=page->relocation;
    // Keep converged valid probes stationary across camera motion; relocate only cold/invalid probes.
    if(cell.updates!=0 && old.w>=0.5)return;
    if(lane==0)relocationSum=0;
    GroupMemoryBarrierWithGroupSync();
    uint2 center;
    if(projectPixel(cam,origin+old.xyz,center)) {
        float2 uv=hammersley16(lane,64,uint2(0));
        int2 q=int2(center)+(lane==0?int2(0):int2(floor((uv-0.5)*16.0)));
        float3 p,n;
        if(all(q>=0) && all(q<int2(cam.screen_and_counts.xy)) && fieldReceiver(cam,uint2(q),p,n)
            && length(origin+old.xyz)>length(p)-0.05*step) {
            // View-independent surface-normal offset avoids moving world probes when the camera orbits.
            float3 ideal=p+n*(0.20*step)-origin;
            if(all(abs(ideal)<0.25*step)) {
                int3 quantized=int3(round(ideal*(64.0/step)));
                InterlockedAdd(relocationSum.x,quantized.x);
                InterlockedAdd(relocationSum.y,quantized.y);
                InterlockedAdd(relocationSum.z,quantized.z);
                InterlockedAdd(relocationSum.w,1);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane!=0)return;
    float4 result=old;
    if(relocationSum.w>0) {
        float3 delta=float3(relocationSum.xyz)*(step/(64.0*relocationSum.w));
        if(distance(delta,old.xyz)>step/32.0) {
            result=float4(delta,0);
            rcCells(pc.data)[slot].updates=0;
            incrementCounter(pc.feedback,FB_FIELD_RELOCATED);
        }
    }
    page->relocation=result;
}
