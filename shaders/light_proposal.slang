#include "sampling/distribution.slang"

struct LightProposal {
    StratifiedCdf4 tail;
    uint4 exact;
    uint count, strongest, budget;
    float peak,peakMass,energy;
};
LightProposal initProposal(float phase,uint budget=4) {
    LightProposal p=(LightProposal)0;
    p.budget=budget;
    p.tail=stratifiedCdf4(phase,budget);
    return p;
}

void offerLight(inout LightProposal p,uint id,float strength,float guide) {
    if(strength<=0)return;
    if(p.count<p.budget)p.exact[p.count]=id;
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
    if(p.budget==1 || p.count<=p.budget || p.budget*p.peak<=p.energy)return 0;
    return 1+min(p.budget-1u,uint(phase*p.budget));
}
SelectedLights finishLights(LightProposal p,float discardPhase) {
    SelectedLights result;
    uint anchor=anchorSlot(p,discardPhase);
    if(p.count<=p.budget) {
        result.id=p.exact;
        result.weight=1;
    } else if(anchor!=0) {
        // The removed stratum must be uniform and independent of its CDF
        // coordinate. Each other stratum has inclusion probability (N-1)/N.
        uint slot=anchor-1;
        result.id=p.tail.id;
        result.weight=p.tail.total/(float(p.budget-1u)*p.tail.mass);
        result.id[slot]=p.strongest;
        result.weight[slot]=1;
    } else {
        appendMass(p.tail,p.strongest,p.peakMass);
        result.id=p.tail.id;
        result.weight=p.tail.total/(float(p.budget)*p.tail.mass);
    }
    bool4 live=uint4(0,1,2,3)<min(p.count,p.budget);
    result.id=select(live,result.id,0u);
    result.weight=select(live,result.weight,0.0);
    return result;
}
