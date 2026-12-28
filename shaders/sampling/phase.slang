#ifndef SAMPLING_PHASE_INCLUDED
#define SAMPLING_PHASE_INCLUDED
#include "sampling/resampling.slang"

struct PhaseSampler {
    Reservoir<uint> state;
    uint4 counters;
    [mutating]
    void initial(uint phase,float target,float u) {
        state.initialRIS(phase,target,1,u);
        counters.x++;
    }
    [mutating]
    void reuse(PhaseHistory h,float target,ReuseBudget budget,bool temporal,float u) {
        if(temporal) {
            counters.y++;
            counters.w=uint(temporalResampling(state,h.phase,h.weight,target,1,budget,u))|counters.w;
        } else {
            counters.z++;
            counters.w=uint(spatialResampling(state,h.phase,h.weight,target,1,budget,u))|counters.w;
        }
    }
    PhaseHistory history(uint frame) {
        static_assert(sizeof(PhaseHistory)==STRIDE_PHASE_HISTORY, "PhaseHistory stride differs from host allocation");
        PhaseHistory result={state.selected,frame,exportWeight(state)};
        return result;
    }
};
#endif
