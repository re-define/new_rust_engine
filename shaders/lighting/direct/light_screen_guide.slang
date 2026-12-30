#ifndef LIGHT_SCREEN_GUIDE_INCLUDED
#define LIGHT_SCREEN_GUIDE_INCLUDED
#include "sampling/hash.slang"

// A tile may have both observations of the same emitter. This is what
// distinguishes a penumbra from steady occlusion when merging area rays.
struct VisibilityGuide {
    uint4 visible;
    uint2 hidden;
};

uint2 visibleBits(uint hash) {
    return (uint2(hash, hash>>2)&3u)*32 + (uint2(hash>>4, hash>>9)&31u);
}
uint2 hiddenBits(uint hash) {
    return (uint2(hash, hash>>1)&1u)*32 + (uint2(hash>>2, hash>>7)&31u);
}
bool wasVisible(VisibilityGuide h,uint key) {
    uint2 bits=visibleBits(scalarHash32(key));
    return ((h.visible[bits.x>>5]>>(bits.x&31u)) & (h.visible[bits.y>>5]>>(bits.y&31u)) & 1u)!=0;
}
bool wasHidden(VisibilityGuide h,uint key) {
    uint2 bits=hiddenBits(scalarHash32(key));
    return ((h.hidden[bits.x>>5]>>(bits.x&31u)) & (h.hidden[bits.y>>5]>>(bits.y&31u)) & 1u)!=0;
}
void observeLight(inout VisibilityGuide tile,uint key,bool visible) {
    uint hash=scalarHash32(key);
    uint2 b=visible?visibleBits(hash):hiddenBits(hash);
    [unroll]for(uint i=0;i<2;i++) {
        uint bit=1u<<(b[i]&31u);
        if(visible)tile.visible[b[i]>>5]|=bit;
        else tile.hidden[b[i]>>5]|=bit;
    }
}
uint4 guideStamp(GpuCamera cam) {
    return uint4(cam.screen_and_counts.xy,cam.surfaceEpoch,cam.screen_and_counts.w);
}
uint guideTile(uint2 size,uint2 px) {
    return px.x/8+(px.y/8)*((size.x+7)/8);
}
bool readGuide(GpuCamera cam,uint64_t address,float2 previous,float2 jitter,out VisibilityGuide prior) {
    static_assert(sizeof(VisibilityGuide)==STRIDE_VISIBILITY_TILE,"MegaLights visibility hash layout");
    prior=(VisibilityGuide)0;
    if(address==0 || (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0)return false;
    uint4 stamp=*((uint4*)address);
    stamp.w++;
    if(any(stamp!=guideStamp(cam)))return false;
    uint2 size=cam.screen_and_counts.xy;
    int2 px=int2(floor(previous))+int2((jitter-0.5)*8);
    uint tile=guideTile(size,uint2(clamp(px,0,int2(size)-1)));
    prior=((VisibilityGuide*)(address+16))[tile];
    return true;
}
void publishGuide(uint64_t address,uint tile,VisibilityGuide votes) {
    if(!any(votes.visible!=0u) && !any(votes.hidden!=0u))return;
    // Subgroup tile-deduplication loop: merges all lanes sharing the same 8x8 tile
    // into one set of global InterlockedOr operations (8x-16x fewer global atomics!).
    bool done=false;
    [loop]while(!done) {
        uint firstTile=WaveReadLaneFirst(tile);
        if(tile==firstTile) {
            uint4 v=WaveActiveBitOr(votes.visible);
            uint2 h=WaveActiveBitOr(votes.hidden);
            if(WaveIsFirstLane()) {
                uint* data=(uint*)(((VisibilityGuide*)address)+firstTile);
                [unroll]for(uint i=0;i<4;i++)if(v[i]!=0u)InterlockedOr(data[i],v[i]);
                [unroll]for(uint i=0;i<2;i++)if(h[i]!=0u)InterlockedOr(data[4+i],h[i]);
            }
            done=true;
        }
    }
}
#endif
