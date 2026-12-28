#ifndef SAMPLING_RESAMPLING_INCLUDED
#define SAMPLING_RESAMPLING_INCLUDED
#include "sampling/reservoir.slang"

// Limit represented samples before multiplying W. Clamping just the
// count after the merge would artificially amplify the reused path.
struct ReuseBudget {
    float temporal,spatial;
};
bool resample<T>(inout Reservoir<T> dst,T sample,ResamplingWeight src,
                 float importance,float jacobian,float cap,float u) {
    if(src.normalization<=0 || src.count<=0 || jacobian<=0 || cap<=0 ||
        !isfinite(src.count) || !isfinite(cap))return false;
    float count=min(src.count,cap);
    float w=importance*jacobian*src.normalization*count;
    return dst.offer(sample,importance,w,count,u);
}
bool temporalResampling<T>(inout Reservoir<T> dst,T sample,ResamplingWeight src,
                           float importance,float jacobian,ReuseBudget budget,float u) {
    return resample(dst,sample,src,importance,jacobian,budget.temporal,u);
}
bool spatialResampling<T>(inout Reservoir<T> dst,T sample,ResamplingWeight src,
                          float importance,float jacobian,ReuseBudget budget,float u) {
    return resample(dst,sample,src,importance,jacobian,budget.spatial,u);
}
#endif
