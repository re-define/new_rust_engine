#include "sampling/distribution.slang"

struct LightProposal {
    StratifiedCdf4 tail;
    uint4 exact;
    uint count, strongest;
    float peak,peakMass,energy;
};
LightProposal initProposal(float phase) {
    LightProposal p=(LightProposal)0;
    p.tail=stratifiedCdf4(phase);
    return p;
}

void offerLight(inout LightProposal p,uint id,float strength,float guide) {
    if(strength<=0)return;
    if(p.count<4)p.exact[p.count]=id;
    ++p.count;
    float mass=strength*guide;
    p.energy+=strength;
    // Defer the largest unoccluded candidate. A newly revealed key
    // light cannot be starved by visibility observed before the move.
    if(strength>p.peak) {
        p.peak=strength;
        appendMass(p.tail,p.strongest,p.peakMass);
        p.strongest=id;
        p.peakMass=mass;
    }else appendMass(p.tail,id,mass);
}
struct SelectedLights {
    uint4 id;
    float4 weight;
};
// Zero denotes a full stochastic tail. Other values are a one-based
// deterministic slot so that optional resampling preserves its energy.
uint anchorSlot(LightProposal p,float phase) {
    return p.count>4 && 4*p.peak>p.energy?1+min(3u,uint(phase*4.0)):0;
}
SelectedLights finishLights(LightProposal p,float discardPhase) {
    SelectedLights result;
    uint anchor=anchorSlot(p,discardPhase);
    if(p.count<=4) {
        result.id=p.exact;
        result.weight=select(uint4(0,1,2,3)<p.count,1.0,0.0);
    } else if(anchor!=0) {
        // The removed stratum must be uniform and independent of its CDF
        // coordinate. The other three each have inclusion probability 3/4.
        uint slot=anchor-1;
        result.id=p.tail.id;
        result.weight=p.tail.total/(3.0*p.tail.mass);
        result.id[slot]=p.strongest;
        result.weight[slot]=1;
    } else {
        appendMass(p.tail,p.strongest,p.peakMass);
        result.id=p.tail.id;
        result.weight=p.tail.total/(4.0*p.tail.mass);
    }
    return result;
}
