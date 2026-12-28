#ifndef LIGHT_PROPOSAL_INCLUDED
#define LIGHT_PROPOSAL_INCLUDED
#include "lighting/direct/mega_quality.slang"
static const uint LIGHT_INDEX_MASK=0xfffu;
static const uint LIGHT_SUPPRESSED=1u<<12;
static const uint LIGHT_INDEPENDENT=1u<<13;

struct SelectedLights {
    uint4 sample;
    float4 weight;
};
SelectedLights finishLights(StratifiedCdf4 stream,uint budget) {
    SelectedLights result;
    bool4 live=and(uint4(0,1,2,3)<budget,stream.mass>0);
    result.sample=select(live,stream.id,0u);
    result.weight=select(live,stream.total/max(stream.mass,1.e-20),0.);
    return result;
}

// Only merge adjacent draws of a light. Each skipped entry keeps its ID
// and zero weight. A negative weight is a traced, blocked sample.
bool canMerge(uint current,uint next) {
    return (current&LIGHT_INDEPENDENT)==0 && (current&LIGHT_INDEX_MASK)==(next&LIGHT_INDEX_MASK);
}
#endif
