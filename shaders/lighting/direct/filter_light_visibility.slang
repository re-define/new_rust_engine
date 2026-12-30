import core.common;
#include "lighting/direct/light_screen_guide.slang"
struct FilterPush {
    uint64_t camera, votes, history;
};
[[vk::push_constant]] ConstantBuffer<FilterPush> pc;

// Dilation fills unknown bits in sparse screen tiles. If two observations
// conflict, allow the light into the proposal. All selected rays are retested.
[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    if(pc.votes==0) {
        if(all(tid==0))*((uint4*)pc.history)=uint4(0);
        return;
    }
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 extent=(cam.screen_and_counts.xy+7u)/8u;
    if(any(tid.xy>=extent))return;
    uint index=tid.x+tid.y*extent.x;
    if(index==0)*((uint4*)pc.history)=guideStamp(cam);
    VisibilityGuide* raw=(VisibilityGuide*)pc.votes;
    VisibilityGuide combined=raw[index];
    const int2 cross[4]={int2(0,1),int2(-1,0),int2(1,0),int2(0,-1)};
    [unroll]for(int k=0;k<4;k++){
        int2 tap=int2(tid.xy)+cross[k];
        if(any(tap<0)||any(tap>=int2(extent)))continue;
        VisibilityGuide other=raw[uint(tap.x)+uint(tap.y)*extent.x];
        combined.hidden|=other.hidden;
        combined.visible|=other.visible;
    }
    ((VisibilityGuide*)(pc.history+16))[index]=combined;
}
