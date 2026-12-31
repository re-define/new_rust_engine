#if defined(USE_RAY_QUERY) && defined(MEGA_SCREEN_FIRST)
#include "raytracing/screen_depth_trace.slang"
#endif

// Finish a shadow ray in screen space only for a confirmed blocker or a
// completely covered short segment. Any other result continues in hardware.
bool sampleVisibleQuery(GpuCamera cam,GpuVisFrameDesc vf,float3 p,VisibilityQuery q) {
    uint64_t feedback=viewFeedback(cam);
#ifdef USE_RAY_QUERY
    float start=0.01;
#ifdef MEGA_SCREEN_FIRST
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
#endif
    incrementCounter(feedback,FB_MEGA_HW);
    return q.distance<=start || !shadowRay(cam,pc.tlas,pc.cutouts,q.origin,q.direction,q.distance,start);
#else
    incrementCounter(feedback,FB_MEGA_CONTACT);
    return queryVisibility(cam,0,0,vf.vis64_bda,q)>0;
#endif
}

// Compacted 1-thread-per-active-shadow-ray visibility pass:
// Queue items pack `(packetIndex << 2) | slotJ` for shadowing rays ONLY (non-shadowing votes
// are already published in `cs_generate`), giving 100% active RT warp occupancy and race-free
// scalar `weight[j]` updates only on occluded hits.
[shader("compute")]
[numthreads(64,1,1)]
void cs_visibility(uint3 tid:SV_DispatchThreadID) {
    uint slot=linearThread64(tid);
    uint* queue=(uint*)pc.work;
    if(slot>=queue[3])return;
    uint packed=queue[4+slot];
    uint index=packed>>2u;
    uint j=packed&3u;
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy,extent=cellExtent(size);
    uint2 cell=uint2(index%extent.x,index/extent.x);
    uint2 px=samplePixel(cell,size,cam.screen_and_counts.w);
    GpuVisFrameDesc vf=*(GpuVisFrameDesc*)cam.vis_frame_bda;
    LightPacket* packets=(LightPacket*)pc.packets;
    // Other entries may update adjacent weights of this packet in parallel.
    // Only its header is shared. Each (index,j) owns a single scalar weight.
    float3 position=packets[index].p;
    uint2 ids=packets[index].ids;
    uint id=packetLanes(ids)[j]&LIGHT_INDEX_MASK;
    GpuLight light=((GpuLight*)cam.primaryLights)[id];
    float3 normal=unpackDirection16(packets[index].normal);
    float2 uv=emitterUV(cell,j,cam.screen_and_counts.w);

    bool visible=true;
    uint queries=0u;
    if(isTubeLight(light)) {
        float packetRough;
        bool packetClip;
        decodePacketMeta(ids,packetRough,packetClip);
        TubeDistribution dist=makeTubeDistribution(light,position,normal,packetRough,packetClip);
        if(!dist.valid) {
            visible=false;
        } else {
            TubeSample ts=sampleTube(dist,uv);
            VisibilityQuery q=tubeVisibilityQuery(ts,dist.radius,position,normal);
            visible=sampleVisibleQuery(cam,vf,position,q);
            queries=1u;
        }
    } else {
        visible=sampleVisibleQuery(cam,vf,position,lightQueryNonTube(light,position,normal,uv));
        queries=1u;
    }
    if(!visible) {
        packets[index].weight[j]=-packets[index].weight[j];
    }
    VisibilityGuide votes=(VisibilityGuide)0;
    observeLight(votes,id,visible);
    publishGuide(pc.visibilityHash,guideTile(size,px),votes);
    if(queries!=0u)incrementCounter(viewFeedback(cam),FB_MEGA_QUERIES);
}
