import common;
#include "light_screen_guide.slang"
struct FilterPush {
    uint64_t camera, votes, history;
};
[[vk::push_constant]] ConstantBuffer<FilterPush> pc;

// Dilation fills unknown bits in sparse screen tiles. If two observations
// conflict, allow the light into the proposal. All selected rays are retested.
[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 extent=(cam.screen_and_counts.xy+7u)/8u;
    if(any(tid.xy>=extent))return;
    uint index=tid.x+tid.y*extent.x;
    if(index==0)*((uint4*)pc.history)=guideStamp(cam);
    VisibilityTile* raw=(VisibilityTile*)(pc.votes+16);
    VisibilityGuide combined=raw[index].votes;
    const int2 cross[4]={int2(0,1),int2(-1,0),int2(1,0),int2(0,-1)};
    [unroll]for(int k=0;k<4;k++){
        int2 tap=int2(tid.xy)+cross[k];
        if(any(tap<0)||any(tap>=int2(extent)))continue;
        VisibilityGuide other=raw[uint(tap.x)+uint(tap.y)*extent.x].votes;
        combined.tested|=other.tested;
        combined.visible|=other.visible;
    }
    // Only the central tile can vouch for a reprojected receiver.
    VisibilityTile result={combined,raw[index].receivers};
    ((VisibilityTile*)(pc.history+16))[index]=result;
}
