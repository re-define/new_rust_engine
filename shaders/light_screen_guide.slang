// A tile remembers which shadowed emitters were tested and which were visible.
// These masks can only affect the next proposal. Even a false positive from a
// hash collision still gets its own current-frame visibility and PDF.
#include "visibility_mask.slang"
// Two independently indexed membership bits per receiver. Collisions
// may change proposal probabilities but can never skip visibility rays.
struct VisibilityTile {
    VisibilityGuide votes;
    uint2 receivers;
};
uint2 receiverBits(uint key) {
    return 1u << (uint2(key,key>>16)&31u);
}
bool acceptsReceiver(uint2 bits,uint key) {
    return all((bits&receiverBits(key))!=0);
}
uint4 guideStamp(GpuCamera cam) {
    return uint4(cam.screen_and_counts.xy, cam.surfaceEpoch, cam.screen_and_counts.w);
}
VisibilityGuide readGuide(GpuCamera cam, uint64_t address, float2 uv, float4 motion, uint receiver=0) {
    static_assert(sizeof(VisibilityTile)==STRIDE_VISIBILITY_TILE, "VisibilityTile stride differs from host allocation");
    VisibilityGuide empty = (VisibilityGuide)0;
    if (address == 0 || motion.z <= 0 || (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) != 0)
        return empty;
    uint4 stamp = *((uint4*)address);
    stamp.w++;
    if (any(stamp != guideStamp(cam))) return empty;
    float2 prev = uv - motion.xy + 0.5 * (cam.jitter_and_flags.xy - cam.previousJitter);
    if (any(prev < 0) || any(prev >= 1)) return empty;
    uint2 size = cam.screen_and_counts.xy;
    uint2 tile = uint2(prev * size) / 8;
    VisibilityTile prior=((VisibilityTile*)(address+16))[tile.y*((size.x+7)/8)+tile.x];
    if(receiver!=0 && !acceptsReceiver(prior.receivers,receiver))return empty;
    return prior.votes;
}
float guideWeight(VisibilityGuide guide, uint key, float previousLuminance=1.0) {
    uint word = (key >> 5) & 3u;
    uint bit = 1u << (key & 31u);
    if ((guide.visible[word] & bit) != 0) return 1.0;
    float weight=(guide.tested[word] & bit)!=0?0.1:0.4;
    // An emitter which used to contribute almost nothing may simply have
    // gone unsampled. Fade the penalty, never cull a nonzero target.
    return lerp(1.0,weight,smoothstep(5.e-5,2.e-4,previousLuminance));
}
void observeLight(inout VisibilityGuide tile, uint key, bool visible) {
    uint4 flag = select(uint4(0,1,2,3) == ((key >> 5) & 3u), 1u << (key & 31u), 0u);
    tile.tested |= flag;
    if (visible) tile.visible |= flag;
}
// Compaction can put different visibility tiles in a single wave.
void publishGuide(uint64_t address,uint tile,VisibilityGuide votes,uint receiver) {
    uint2 bits=receiver!=0?receiverBits(receiver):uint2(0);
    if(WaveActiveAllEqual(tile)) {
        votes.tested=WaveActiveBitOr(votes.tested);
        votes.visible=WaveActiveBitOr(votes.visible);
        bits=WaveActiveBitOr(bits);
        if(!WaveIsFirstLane())return;
    }
    uint* data=(uint*)(((VisibilityTile*)(address+16))+tile);
    mergeVotes(data,votes);
    if(bits.x!=0) {
        InterlockedOr(data[8],bits.x);
        InterlockedOr(data[9],bits.y);
    }
}

// Compare only emitters observed on both frames. Skipping a lamp or
// changing the sample pattern alone says nothing about its visibility.
uint votesIn(uint4 mask) {
    uint4 v = countbits(mask);
    return v.x + v.y + v.z + v.w;
}
bool visibilityChanged(VisibilityGuide now, VisibilityGuide last) {
    uint4 common = now.tested & last.tested;
    uint4 blocked = common & ~last.visible;
    uint4 lit = common & last.visible;
    uint open = votesIn(blocked & now.visible);
    uint close = votesIn(lit & ~now.visible);
    // A formerly hidden bank is intentionally sampled less. Compare
    // support within each population, or its many visible neighbors can
    // hide a real disocclusion. A single soft edge is never a quorum.
    return (open >= 3 && open * 2 >= votesIn(blocked) && open > 2*close) ||
           (close >= 3 && close * 5 >= votesIn(lit) && close > 2*open);
}
