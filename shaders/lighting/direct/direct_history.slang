#ifndef DIRECT_HISTORY_INCLUDED
#define DIRECT_HISTORY_INCLUDED
#include "sampling/validation.slang"
#include "lighting/direct/direct_signal.slang"

// The record is stored before spatial filtering, in scene-linear units.
// The frame carries one age, two lobe confidences and proposal confidence.
struct DirectRecord {
    uint2 color, moments;
    uint2 receiver;
    uint confidence, support;
};
uint* directStamp(GpuCamera cam,uint64_t address) {
    static_assert(sizeof(DirectRecord)==STRIDE_DIRECT_RECORD,"MegaLights history layout");
    return (uint*)((DirectRecord*)address+cam.screen_and_counts.x*cam.screen_and_counts.y);
}
uint directRevision(GpuCamera cam,float3 p) {
    // Moving shadows are remeasured; a single animation on a nearby
    // actor must not discard the histories of every receiver in its cell.
    return mixBits(revisionsAt(cam,p).structural^cam.surfaceEpoch^(cam.camera_flags&CAMERA_FLAG_LOCAL_SHADOW))>>18;
}
bool directTapTol(uint2 sample,float4 motion,float depthTol,uint lights,float3 n=float3(0.0)) {
    if((sample.x>>27)==0 || ((sample.x>>16)&2047u)+1u!=uint(motion.w) || (sample.y>>18)!=lights)return false;
    if(abs(unpackPair(sample.x).x-motion.z)>=depthTol)return false;
    if(any(n!=0.0) && dot(previousNormal(sample.y),n)<0.75)return false;
    return true;
}
bool directTap(uint2 sample,float4 motion,float noV,uint lights,float3 n=float3(0.0)) {
    return directTapTol(sample,motion,motion.z*(0.03/lerp(0.1,1.,saturate(noV))),lights,n);
}
bool anyDirectHistory(GpuCamera cam,uint64_t address,uint stride,float2 previous,
                      float4 motion,float noV,float3 p,float3 n=float3(0.0)) {
    uint2 size=cam.screen_and_counts.xy;
    if(motion.z<=0 || any(previous<0) || any(previous>=size))return false;
    // A joint ray reconstruction provider owns color history. In this
    // case valid motion is the only screen-space aid for the visible hash.
    if(address==0)return true;
    if(!validSignal(cam,directStamp(cam,address),stride))return false;
    uint lights=directRevision(cam,p);
    float depthTol=motion.z*(0.03/lerp(0.1,1.,saturate(noV)));
    [unroll]for(uint i=0;i<4;i++) {
        uint2 q=uint2(previous)+uint2(i&1,i>>1);
        if(all(q<size)) {
            DirectRecord r=((DirectRecord*)address)[q.x+size.x*q.y];
            if(directTapTol(r.receiver,motion,depthTol,lights,n))return true;
        }
    }
    return false;
}

struct Modulation { float3 diffuse, specular; };
Modulation directFactors(float3 albedo,float metallic,float3 environmentBrdf) {
    Modulation m;
    m.diffuse=lerp(0.04,1.0,saturate(albedo*(1-metallic)));
    m.specular=lerp(0.02,1.0,saturate(environmentBrdf));
    return m;
}
#endif
