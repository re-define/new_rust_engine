#ifndef VISIBILITY_MASK_INCLUDED
#define VISIBILITY_MASK_INCLUDED
struct VisibilityGuide {
    uint4 tested, visible;
};

// A recent measurement overrides older evidence in either direction.
VisibilityGuide supplementGuide(VisibilityGuide recent,VisibilityGuide prior) {
    recent.visible|=prior.visible&~recent.tested;
    recent.tested|=prior.tested;
    return recent;
}
void mergeVotes(uint* data,VisibilityGuide votes) {
    [unroll]for(uint i=0;i<4;i++) {
        if(votes.tested[i]!=0) InterlockedOr(data[i],votes.tested[i]);
        if(votes.visible[i]!=0) InterlockedOr(data[4+i],votes.visible[i]);
    }
}
#endif
