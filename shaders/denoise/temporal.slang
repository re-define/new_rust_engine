// Histories are pre-exposure HDR. Every dispatch writes all pixels, including
// invalid or bypassed samples. A hole can never revive an old contribution.
import core.common;
#include "sampling/sequence.slang"
#include "lighting/world_cache/world_lights.slang"
#include "sampling/validation.slang"

struct TemporalPush {
    uint64_t camera,vis,previous,current,source,oldPaths,paths;
    uint motion,normal,image,padding;
};
[[vk::push_constant]] ConstantBuffer<TemporalPush> pc;

struct Receiver {
    float3 p,n;
    float depth,roughness;
    float4 motion;
    uint lighting;
};
bool receiverShadow(GpuCamera cam,uint2 px,out Receiver s) {
    s=(Receiver)0;
    uint64_t v64=((uint64_t*)pc.vis)[px.y*cam.screen_and_counts.x+px.x];
    if(v64==0ull)return false;
    float a;
    bool sggx;
    if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),s.n,s.roughness,sggx,a)) return false;
    float rev_z=asfloat(uint(v64>>32ull));
    s.depth=cam.cull_limits.w/max(rev_z,1e-7);
    s.motion=gTextures[pc.motion].Load(int3(px,0));
    return s.motion.w>0;
}
bool receiver(GpuCamera cam,uint2 px,out Receiver s) {
    s=(Receiver)0;
    float a;
    bool sggx;
    if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),s.n,s.roughness,sggx,a) ||
       !reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p)) return false;
    s.depth=abs(mul(cam.view,float4(s.p,1)).z);
    s.motion=gTextures[pc.motion].Load(int3(px,0));
    return s.motion.w>0;
}
uint2 guide(Receiver s,uint age) {
    return uint2(packGuide(s.depth,s.motion.w,age),historyNormal(s.n,s.lighting));
}
uint indexOf(GpuCamera cam,uint2 px) {
    return px.x+px.y*cam.screen_and_counts.x;
}
bool previousSample(GpuCamera cam,uint2 px,Receiver s,uint signal,out uint4 record) {
    record=0;
    if(s.motion.z<=0 || !validPixels(cam,pc.previous,signal)) return false;
    HistoryPlane plane=previousPlane(cam,s.motion,float2(px),s.n,s.lighting);
    int2 tap=int2(round(plane.pixel));
    if(any(tap<0)||any(tap>=int2(cam.screen_and_counts.xy)))return false;
    record=((uint4*)pc.previous)[indexOf(cam,uint2(tap))];
    return compatible(plane,record.zw,tap)>0.6;
}
static const int2 plusKernel[4]={int2(-1,0),int2(1,0),int2(0,1),int2(0,-1)};

[shader("compute")]
[numthreads(8,8,1)]
void cs_shadow(uint3 id:SV_DispatchThreadID){
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0) stampPixels(cam,pc.current,1);
    Receiver s;
    uint4 outValue=uint4(asuint(1.0),0,0,0);
    if(receiverShadow(cam,px,s)) {
        // Local emitters cannot invalidate primary shadow visibility.
        s.lighting=mixBits(cam.skyRevision^cam.surfaceEpoch)>>18;
        float v=saturate(gTextures[pc.image].Load(int3(px,0)).r);
        float m2=v*v;
        uint age=1;
        uint4 old;
        if(previousSample(cam,px,s,1,old)) {
            float lo=v,hi=v;
            [unroll]for(int k=0;k<4;k++){
                int2 p=clamp(int2(px)+plusKernel[k],0,int2(cam.screen_and_counts.xy)-1);
                float w=gTextures[pc.image].Load(int3(p,0)).r;
                lo=min(lo,w); hi=max(hi,w);
            }
            float mean=asfloat(old.x);
            float variance=max(0.0,asfloat(old.y)-mean*mean);
            // Follow newly exposed umbrae immediately. Accumulate stochastic
            // visibility only within the current penumbra support.
            float radius=0.025+0.11*sqrt(variance);
            mean=clamp(mean,lo-radius,hi+radius);
            bool moving=length(s.motion.xy*cam.screen_and_counts.xy)>2.0;
            age=min((old.z>>27)+1,moving?4u:10u);
            v=saturate(lerp(mean,v,1.0/age));
            m2=lerp(asfloat(old.y),m2,1.0/age);
        }
        outValue=uint4(asuint(v),asuint(m2),guide(s,age));
    }
    ((uint4*)pc.current)[i]=outValue;
}

#include "effects/reflection_denoise.slang"
