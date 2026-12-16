import common;
#include "sampling/sequence.slang"
#include "world_guide.slang"

struct GuidePush {uint64_t table,frame;};
[[vk::push_constant]] ConstantBuffer<GuidePush> pc;

// One writer per slot. Untouched entries expire on lookup. A four-frame
// window carries only unknown bits so old shadow tests cannot persist
// indefinitely on cells that have new observations of a different lamp.
[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    uint slot=tid.x;
    if(slot>=GUIDE_CELLS)return;
    uint key=pendingKeys(pc.table)[slot];
    if(key==0)return;
    uint frame=uint(pc.frame);
    uint2 stamp=((uint2*)pc.table)[slot];
    VisibilityGuide votes=pendingVotes(pc.table)[slot];
    if(stamp.x==key && (stamp.y>>2)==(frame>>2))
        votes=supplementGuide(votes,knownVotes(pc.table)[slot]);
    ((uint2*)pc.table)[slot]=uint2(key,frame);
    knownVotes(pc.table)[slot]=votes;
    pendingVotes(pc.table)[slot]=(VisibilityGuide)0;
    pendingKeys(pc.table)[slot]=0;
}
