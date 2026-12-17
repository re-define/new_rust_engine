// 16 bytes per pixel. RGB16F, the eight-bit gather state, linear depth,
// surface signature, backface class and structural lighting revision.
// The surface signature disambiguates overlapping geometry at similar Z.
uint4 encodePixel(float3 rgb,float depth,float tag,GatherState state,bool foliage,uint lights) {
    uint surface=packGuide(depth,tag,1);
    if(surface==0 || any(!isfinite(rgb)))return 0;
    float3 safe=clamp(rgb,0,65504);
    uint blue=packPair(float2(safe.z,0));
    return uint4(packPair(safe.xy),blue|(packGatherState(state)<<16),
                 surface|(uint(foliage)<<28),lights);
}
struct GatherHistory {
    float3 color;
    GatherState state;
    bool valid;
};
bool gatherSurfaceTap(uint4 tap,uint tag,bool foliage,float z,float threshold,uint lights) {
    return (tap.z>>27)==(1u+2u*uint(foliage)) && (((tap.z>>16)&2047u)+1u)==tag &&
        tap.w==lights && abs(unpackPair(tap.z).x-z)<threshold;
}
// All four taps are validated independently, then surviving bilinear
// weights are renormalized. A zero-weight tap never revives a disocclusion.
GatherHistory reprojectGather(GpuCamera cam,uint2 px,Surface s,float4 motion,uint lights) {
    GatherHistory old=(GatherHistory)0;
    if(motion.z<=0 || motion.w<=0 || !historyValid(cam))return old;
    float2 previous=previousPixel(cam,float2(px),motion);
    uint2 extent=cam.screen_and_counts.xy;
    if(!all(previous>=0) || !all(previous<extent))return old;
    int2 base=int2(floor(previous));
    float2 f=frac(previous);
    float jitter=blueScalar(pc.noise,px,cam.screen_and_counts.w);
    bool foliage=s.shading==SHADING_FOLIAGE;
    float limit=gatherDepthTolerance(motion.z,dot(s.n,normalize(-s.p)),foliage,jitter);
    float total=0;
    [unroll]for(uint i=0;i<4;i++) {
        int2 offset=int2(i&1,i>>1);
        int2 q=base+offset;
        float2 tent=1-abs(f-float2(offset));
        float w=tent.x*tent.y;
        if(w<=0 || any(q>=int2(extent)))continue;
        uint4 tap=((uint4*)pc.historySrc)[q.x+q.y*extent.x];
        if(!gatherSurfaceTap(tap,uint(motion.w),foliage,motion.z,limit,lights))continue;
        GatherState state=unpackGatherState(tap.y>>16);
        old.color+=float3(unpackPair(tap.x),unpackPair(tap.y).x)*w;
        old.state.frames+=state.frames*w;
        old.state.fast+=state.fast*w;
        total+=w;
    }
    old.valid=total>1.e-4;
    float inv=rcp(max(1.e-4,total));
    old.color*=inv;
    old.state.frames*=inv;
    old.state.fast*=inv;
    return old;
}

// The screen gather and field gather share the Lumen final pixel stage.
// Motion is a fraction of changed illumination paths, never camera speed.
float3 accumulateGather(GpuCamera cam,uint2 px,Surface s,float depth,float4 motion,
                        float3 current,bool measured,float moving,out bool rescued) {
    uint64_t fb=viewFeedback(cam);
    uint lights=historyLighting(cam,s.p);
    GatherHistory old=reprojectGather(cam,px,s,motion,lights);
    GatherState state=(GatherState)0;
    float3 value=current;
    if(old.valid) {
        state=advanceGather(old.state,moving);
        value=lerp(old.color,current,gatherAlpha(state.frames,measured));
    }
    rescued=!measured && old.valid;
    uint idx=px.x+px.y*cam.screen_and_counts.x;
    ((uint4*)pc.historyDst)[idx]=measured || rescued?
        encodePixel(value,depth,motion.w,state,s.shading==SHADING_FOLIAGE,lights):uint4(0);
    accumulateCounter(fb,FB_GI_PIXEL_VALID,uint(measured));
    accumulateCounter(fb,FB_GI_PIXEL_REUSE,uint(old.valid));
    accumulateCounter(fb,FB_GI_PIXEL_MOVING,uint(state.fast>0));
    accumulateCounter(fb,FB_GI_PIXEL_LIMITED,uint(old.valid && state.frames+1.e-4<min(old.state.frames+1,GATHER_HISTORY_LIMIT)));
    return value;
}
