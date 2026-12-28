import core.common;
#define IRRADIANCE_FIELD 1
#include "core/weather.slang"
#include "core/bsdf.slang"
#include "lighting/world_cache/world_cache.slang"
#include "sampling/validation.slang"
#include "sampling/metrics.slang"
#include "lighting/radiance/field_interpolation.slang"

struct FieldPush {
    uint64_t camera,vis,data,samples,cache,historySrc,historyDst,guide;
    uint gbuf,motion,indirect,noise;
};
[[vk::push_constant]] ConstantBuffer<FieldPush> pc;
#include "lighting/gi/gi_receiver.slang"

uint fieldMode(GpuCamera cam) {
    return 0x4649454cu^uint(pc.cache!=0)^mixBits(cam.surfaceEpoch);
}
bool historyValid(GpuCamera cam) {
    return pc.historySrc!=0 && validPixels(cam,pc.historySrc,fieldMode(cam));
}
#include "lighting/gi/gi_control.slang"
#include "lighting/gi/gi_temporal.slang"

struct FieldSample {
    float3 p;
    uint color,normalTag,aux;
};
FieldSample* fieldSamples() {
    static_assert(sizeof(FieldSample)==STRIDE_FIELD_SAMPLE,"field sample stride differs from host");
    return (FieldSample*)pc.samples;
}
uint2 fieldSize(uint2 size) {
    return (size+FIELD_GATHER_STRIDE-1u)/FIELD_GATHER_STRIDE;
}
[shader("compute")]
[numthreads(8,8,1)]
void cs_interpolate(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=fieldSize(size);
    if(any(id.xy>=grid))return;
    uint2 px=fieldPixel(id.xy,size,cam.screen_and_counts.w);
    Surface s;
    FieldEstimate e;
    FieldSample outSample=(FieldSample)0;
    if(loadSurface(cam,px,s) && any(s.diffuse>0) && interpolateField(cam,pc.data,px,s.p,s.n,e)) {
        float tag=gTextures[pc.motion].Load(int3(px,0)).w;
        outSample.p=s.p;
        outSample.normalTag=historyNormal(s.n,uint(tag));
        outSample.color=packRadiance(e.radiance.rgb);
        outSample.aux=packPair(float2(e.inverseHit,min(65504.0,e.radiance.w)));
    }
    fieldSamples()[id.y*grid.x+id.x]=outSample;
}

// A bilateral upsample must not move light between faces of a thin
// railing. Evaluate the world field directly at unsupported silhouettes.
bool upsampleField(GpuCamera cam,uint2 px,Surface s,float4 motion,float depth,out FieldEstimate e) {
    e=(FieldEstimate)0;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=fieldSize(size);
    float footprint=max(0.003,2.0*depth/(abs(cam.proj[1][1])*size.y));
    int2 first=int2(floor((float2(px)+0.5)/float(FIELD_GATHER_STRIDE)-0.5));
    float total=0;
    [unroll]for(int j=0;j<4;j++) {
        int2 tile=first+(int2(j,j>>1)&1);
        if(any(tile<0) || any(tile>=int2(grid)))continue;
        FieldSample q=fieldSamples()[tile.y*grid.x+tile.x];
        if(q.normalTag==0 || (q.normalTag>>18)!=uint(motion.w))continue;
        float3 normal=previousNormal(q.normalTag);
        float3 diff=s.p-q.p;
        float plane=max(abs(dot(s.n,diff)),abs(dot(normal,diff)));
        float w=saturate((dot(s.n,normal)-0.8)*5.0)*saturate(1.0-plane/footprint);
        float2 offset=float2(fieldPixel(tile,size,cam.screen_and_counts.w))-float2(px);
        w*=saturate(1-dot(offset,offset)*0.125);
        float2 aux=unpackPair(q.aux);
        e.radiance+=w*float4(unpackRadiance(q.color),aux.y);
        e.inverseHit+=w*aux.x;
        total+=w;
    }
    if(total<0.05)return interpolateField(cam,pc.data,px,s.p,s.n,e);
    e.radiance/=total;
    e.inverseHit/=total;
    return true;
}
[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    if(any(id.xy>=size))return;
    if(all(id.xy==0))stampPixels(cam,pc.historyDst,fieldMode(cam));
    uint idx=id.y*size.x+id.x;
    Surface s;
    if(!loadSurface(cam,id.xy,s) || !any(s.diffuse>0)) {
        ((uint4*)pc.historyDst)[idx]=0;
        if(pc.guide!=0)((uint*)pc.guide)[idx]=packPair(float2(65504,0));
        return;
    }
    float4 motion=gTextures[pc.motion].Load(int3(id.xy,0));
    float depth=abs(mul(cam.view,float4(s.p,1)).z);
    FieldEstimate e;
    bool covered=upsampleField(cam,id.xy,s,motion,depth,e);
    uint64_t feedback=viewFeedback(cam);
    incrementCounter(feedback,FB_FIELD_PIXELS);
    accumulateCounter(feedback,FB_FIELD_MISSING,covered?0u:1u);
    if(!covered) {
        e=(FieldEstimate)0;
        RadianceRecord receiver;
        if(pc.cache!=0 && !movingReceiver(cam,s.p,id.xy,motion) &&
            readCache(cam,pc.cache,describe(cam,s),receiver) && receiver.samples>=2 &&
            cam.screen_and_counts.w-receiver.frame<=5) {
            covered=true;
            // `WorldCache` incoming includes primary sky; subtract primary sky SH so rescuing into
            // `raw_indirect` (which already holds direct sky SH) adds bounce-only irradiance.
            float3 bounceOnly=max(float3(0.0),unpackRadiance(receiver.incoming)-evalSkyLightSH(cam.skySh,s.n));
            e.radiance=float4(bounceOnly,0.0);
        }
    }
    bool rescued;
    float3 value=accumulateGather(cam,id.xy,s,depth,motion,e.radiance.rgb,covered,0,rescued);
    if(rescued)incrementCounter(feedback,FB_GI_HISTORY_RESCUE);
    if(pc.guide!=0) {
        float distance=e.inverseHit>1.e-5?min(1.0/e.inverseHit,65504.0):65504.0;
        float change=saturate(lightLuma(abs(e.radiance.rgb-value))*2.0);
        ((uint*)pc.guide)[idx]=packPair(float2(distance,change));
    }
    float4 indirect=gStorageImages[pc.indirect][id.xy];
    indirect.rgb+=s.diffuseScale*value;
    gStorageImages[pc.indirect][id.xy]=indirect;
}
