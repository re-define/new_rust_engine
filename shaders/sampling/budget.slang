#ifndef SAMPLING_BUDGET_INCLUDED
#define SAMPLING_BUDGET_INCLUDED
bool canDonate(float cosine,float relativeDensity) {
    // On the 8x8 equal-area chart all points in a cell lie within 30
    // degrees of its center. Retain horizon cells even with a low PDF.
    return cosine < -0.5 && relativeDensity<0.1;
}
// Choose each member of a small stratum once per cycle. A partial
// stratum at the end must keep a period equal to its true population.
uint rotatingMember(uint group,uint width,uint count,uint frame) {
    uint first=group*width;
    uint span=min(width,count-first);
    return first+(frame+mixBits(group))%span;
}

// Admit complete priority classes followed by a prefix of the last
// class. The indices inside that prefix can be assigned in parallel.
struct SampleBudget {
    uint cutoff,remaining;
    bool admitsCost(uint rank,uint ticket,uint cost) {
        return rank<cutoff || (rank==cutoff && ticket<remaining && cost<=remaining-ticket);
    }
    bool admits(uint rank,uint ticket) {return admitsCost(rank,ticket,1u);}
};
SampleBudget allocateBudget(uint* histogram,uint bins,uint total) {
    SampleBudget result={0,total};
    [loop]while(result.cutoff<bins) {
        uint n=histogram[result.cutoff];
        if(n>result.remaining)break;
        result.remaining-=n;
        result.cutoff++;
    }
    return result;
}

// Stable rank of 64 distinct keys. Key producers resolve ties with a
// lane number. All lanes participate, independent of subgroup width.
groupshared uint sampleKeys[64];
uint rank64(uint key,uint lane) {
    sampleKeys[lane]=key;
    GroupMemoryBarrierWithGroupSync();
    uint rank=0;
    [unroll]for(uint i=0;i<64;i++)rank+=uint(sampleKeys[i]>key);
    return rank;
}
#endif
