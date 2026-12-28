#ifndef FIELD_SAMPLING_INCLUDED
#define FIELD_SAMPLING_INCLUDED
#include "lighting/radiance/probe_volume.slang"

// Jitter one representative of each gather footprint. Marking a 4x4
// footprint chooses one of its actual 2x2 gather representatives.
uint2 fieldPixel(uint2 tile,uint2 size,uint frame) {
    uint lane=(frame+mixBits(tile.x+tile.y*65537u))&3u;
    return min(size-1,tile*FIELD_GATHER_STRIDE+(uint2(lane,lane>>1)&1u));
}
float fieldDither(uint2 px,uint frame) {
    float2 q=float2(px)+5.588238*float(frame&7u);
    return frac(52.9829189*frac(dot(q,float2(0.06711056,0.00583715))));
}
float3 fieldBias(float3 p,float3 n,float step,float bias) {
    // The view term smoothly goes to zero when a camera is very close.
    return (0.2*n-0.8*p/max(length(p),step))*(0.75*step*bias);
}
bool fieldRegion(GpuCamera cam,uint2 px,float3 p,float3 n,out RcRegion region,out float3 sample) {
    sample=p;
    if(!probeRegion(rcVolume,cam,p,fieldDither(px,cam.screen_and_counts.w),region))return false;
    uint level=region.level;
    float step=rcStep(level);
    float3 offset=fieldBias(p,n,step,0.8);
    sample=p+offset;
    float3 fraction=region.fraction+offset/step;
    int3 cell=region.cell+int3(floor(fraction));
    int3 first=rcOrigin(cam,level);
    region.cell=clamp(cell,first,first+int(rcVolume.side)-2);
    region.fraction=saturate(frac(fraction)+float3(cell-region.cell));
    return true;
}
#endif
