#ifdef USE_RAY_QUERY
#include "raytracing/screen_depth_trace.slang"
#endif

// Finish a shadow ray in screen space only for a confirmed blocker or a
// completely covered short segment. Any other result continues in hardware.
bool sampleVisible(GpuCamera cam,GpuVisFrameDesc vf,GpuLight light,float3 p,float3 normal,float2 uv) {
    uint64_t feedback=viewFeedback(cam);
#ifdef USE_RAY_QUERY
    VisibilityQuery q=lightQuery(light,p,normal,uv);
    float start=0.01;
    if((pc.flags&4u)!=0 && q.distance>start) {
        float3 origin=lerp(p,q.origin,0.5);
        ScreenSegment trace=traceVisibleDepth<true,0>(cam,vf.vis64_bda,origin,q.direction,min(1.,q.distance),0.005);
        if(trace.hit && shadowCaster(shadingAt(vf.shading_mask_bda,cam.screen_and_counts.xy,trace.pixel))) {
            incrementCounter(feedback,FB_MEGA_SCREEN_BLOCKED);
            return false;
        }
        if(trace.complete && q.distance<=1.) {
            incrementCounter(feedback,FB_MEGA_SCREEN_CLEAR);
            return true;
        }
        start=max(start,min(trace.freeDistance-0.01,q.distance-0.01));
    }
    incrementCounter(feedback,FB_MEGA_HW);
    return q.distance<=start || !shadowRay(cam,pc.tlas,pc.cutouts,q.origin,q.direction,q.distance,start);
#else
    incrementCounter(feedback,FB_MEGA_CONTACT);
    return localVisibility(cam,0,0,vf.vis64_bda,true,light,p,normal,uv)>0;
#endif
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_visibility(uint3 tid:SV_DispatchThreadID) {
    uint slot=linearThread64(tid);
    uint* queue=(uint*)pc.work;
    if(slot>=queue[3])return;
    uint index=queue[4+slot];
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy,extent=cellExtent(size);
    uint2 cell=uint2(index%extent.x,index/extent.x);
    uint2 px=samplePixel(cell,size,cam.screen_and_counts.w);
    GpuVisFrameDesc vf=*(GpuVisFrameDesc*)cam.vis_frame_bda;
    LightPacket* packets=(LightPacket*)pc.packets;
    LightPacket p=packets[index];
    SelectedLights selected=decodePacket(p);
    float3 normal=unpackDirection16(p.normal);
    VisibilityGuide votes=(VisibilityGuide)0;
    uint queries=0;
    [loop]for(uint j=0;j<lightBudget();j++) {
        if(selected.weight[j]==0)continue;
        uint id=selected.sample[j]&LIGHT_INDEX_MASK;
        GpuLight light=((GpuLight*)cam.primaryLights)[id];
        bool visible=true;
        if(castsLocalShadow(light)) {
            float2 uv=emitterUV(cell,j,cam.screen_and_counts.w);
            visible=sampleVisible(cam,vf,light,p.p,normal,uv);
            queries++;
        }
        if(!visible)selected.weight[j]=-selected.weight[j];
        observeLight(votes,id,visible);
    }
    packets[index].weight=selected.weight;
    publishGuide(pc.visibilityHash,guideTile(size,px),votes);
    accumulateCounter(viewFeedback(cam),FB_MEGA_QUERIES,queries);
}
