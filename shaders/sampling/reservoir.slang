#ifndef SAMPLING_RESERVOIR_INCLUDED
#define SAMPLING_RESERVOIR_INCLUDED
#include "sampling/storage.slang"

// All weights use a single measure per stream (discrete IDs or solid
// angle). No visibility or color can be recovered from the payload alone.
struct Reservoir<T> {
    T selected;
    float target;       // unnormalized importance at the selected sample
    float sum;          // sum(target * inverse source density * multiplicity)
    float count;        // represented candidates, including zero contributions

    bool valid() {
        return target>0 && sum>0 && count>0 && isfinite(sum) && isfinite(count);
    }
    float normalization() {
        return valid() ? (sum/count)/target : 0;
    }
    // A discrete set of candidates, each visited once if included.
    // The selection weight already includes inverse inclusion probability.
    float enumeratedWeight() {
        return valid() ? sum/target : 0;
    }
    [mutating]
    bool offer(T candidate,float importance,float weight,float multiplicity,float u) {
        if(multiplicity<=0 || !isfinite(multiplicity) || !isfinite(weight) ||
           weight<0 || !isfinite(importance) || importance<0)return false;
        float total=sum+weight;
        float samples=count+multiplicity;
        if(!isfinite(total) || !isfinite(samples) || !(u>=0 && u<1) ||
           (importance==0 && weight>0))return false;
        count=samples;
        sum=total;
        if(weight<=0 || u*total>=weight)return false;
        selected=candidate;
        target=importance;
        return true;
    }
    [mutating]
    bool includeCandidate(T candidate,float importance,float inverseInclusion,float u) {
        if(inverseInclusion<1 || !isfinite(inverseInclusion))return false;
        return offer(candidate,importance,importance*inverseInclusion,1,u);
    }
    // A stream of enumerated lights needs one random variate. Remap the
    // selected interval to [0,1) after every comparison. For independent
    // samples at multiple strata, each stream retains its own variate.
    [mutating]
    bool includeRemapped(T candidate,float importance,float inverseInclusion,inout float u) {
        float prior=sum;
        bool kept=includeCandidate(candidate,importance,inverseInclusion,u);
        float added=sum-prior;
        if(added>0 && prior>0) {
            float reweighted=u*sum;
            u=min(0.99999994,max(0.0,kept?reweighted/added:(reweighted-added)/prior));
        }
        return kept;
    }
    [mutating]
    bool initialRIS(T candidate,float importance,float pdf,float u) {
        if(pdf<=0 || !isfinite(pdf))return false;
        return offer(candidate,importance,importance/pdf,1,u);
    }
};

ResamplingWeight exportWeight<T>(Reservoir<T> r) {
    ResamplingWeight w={r.normalization(),r.count};
    return w;
}
#endif
